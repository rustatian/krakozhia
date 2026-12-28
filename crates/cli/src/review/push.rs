//! Implementation of `krakozhia review push` and its Markdown/model/cleanup helpers.

use std::fs;
use std::io::Write;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use krakozhia_artifacts::{ArtifactKey, ArtifactStore, pack_repo_snapshot_tar_zst_async};
use krakozhia_protocol::audit::ReviewModelConfig;
use krakozhia_protocol::review::{Review, ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::{PushRevisionInput, ReviewPhase, ReviewWorkflowInput};
use krakozhia_protocol::temporal_client::{ReviewTemporalClient, TemporalClientError};
use uuid::Uuid;

use super::duration::parse_duration;
use super::watch::{poll_until, write_timeout_json};
use super::{PushArgs, parse_review_id, read_bounded_utf8, write_state_output};
use crate::gitdiff::{ReviewOptions, collect_review_snapshot, evaluate_diff_gate};
use crate::non_empty;

pub(super) const MAX_MARKDOWN_FLAG_BYTES: usize = 256 * 1024;

struct PushTarget {
    review_id: String,
    revision: i32,
    prior_base_sha: Option<String>,
    prior_head_sha: Option<String>,
    existing_models: Option<ReviewModelConfig>,
}

async fn resolve_push_target(
    existing_id: Option<&str>,
    force_full: bool,
    temporal: &ReviewTemporalClient,
) -> Result<PushTarget> {
    let Some(id) = existing_id else {
        let short = &Uuid::new_v4().simple().to_string()[..12];
        return Ok(PushTarget {
            review_id: format!("rev-{short}"),
            revision: 1,
            prior_base_sha: None,
            prior_head_sha: None,
            existing_models: None,
        });
    };

    let current = temporal
        .get_state(id)
        .await
        .with_context(|| format!("load existing review {id}"))?;
    if current.detail.review.status.is_closed() {
        bail!("cannot push a revision to closed review {id}");
    }
    if current.phase == ReviewPhase::Reviewing {
        bail!("cannot push a revision while review {id} has an active audit");
    }
    let prior_base_sha = (!force_full)
        .then(|| current.detail.revision.base_sha.trim().to_string())
        .filter(|sha| !sha.is_empty());
    let prior_head_sha = (!force_full)
        .then(|| current.detail.revision.head_sha.trim().to_string())
        .filter(|sha| !sha.is_empty());
    Ok(PushTarget {
        review_id: id.to_string(),
        revision: current.detail.review.current_revision + 1,
        prior_base_sha,
        prior_head_sha,
        existing_models: Some(current.models),
    })
}

pub(super) async fn run_push(
    args: PushArgs,
    temporal: &ReviewTemporalClient,
    temporal_task_queue: &str,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let fixed_finding_ids = parse_id_list(&args.fixed)?;
    let timeout = parse_duration(&args.timeout)?;
    let existing_id = non_empty(args.review.as_deref())
        .map(parse_review_id)
        .transpose()?;
    let step_summary_md = args
        .step_summary
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if existing_id.is_none() {
        if !fixed_finding_ids.is_empty() {
            bail!("--fixed requires --review");
        }
        if !step_summary_md.is_empty() {
            bail!("--step-summary requires --review");
        }
        if args.full {
            bail!("--full requires --review");
        }
    }

    let target = resolve_push_target(existing_id.as_deref(), args.full, temporal).await?;
    let model_override = resolve_model_config(
        target.existing_models.as_ref(),
        args.model.as_deref(),
        args.deduplicator_model.as_deref(),
        args.verifier_model.as_deref(),
    );

    let summary_md = match non_empty(args.summary_file.as_deref()) {
        Some(path) => {
            let path = path.to_string();
            tokio::task::spawn_blocking(move || read_markdown_file(&path, "--summary-file"))
                .await
                .context("join markdown flag reader")??
        }
        None => args
            .summary
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
    };

    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: args.project,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: args.title.clone(),
        prior_base_sha: target.prior_base_sha,
        prior_head_sha: target.prior_head_sha,
    })
    .await?;

    let gate = evaluate_diff_gate(
        &snap.snapshot_input.meta.changed_files,
        &snap.snapshot_input.meta.delta_changed_files,
    );

    let attempt = &Uuid::new_v4().simple().to_string()[..12];
    let snapshot_key =
        ArtifactKey::revision_snapshot_attempt(&target.review_id, target.revision, attempt)?;
    let archive_bytes = pack_repo_snapshot_tar_zst_async(snap.snapshot_input)
        .await
        .context("pack full-repo snapshot")?;
    artifacts
        .put_bytes_create(&snapshot_key, archive_bytes)
        .await
        .with_context(|| format!("upload snapshot {snapshot_key}"))?;

    let mut state = match existing_id {
        Some(id) => {
            let input = PushRevisionInput {
                expected_revision: Some(target.revision),
                title: args.title.unwrap_or_default(),
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                snapshot_origin: snap.snapshot_origin,
                summary_md,
                step_summary_md,
                snapshot_key: snapshot_key.to_string(),
                gate,
                depth: args.depth,
                force_full: args.full,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                models: model_override,
                fixed_finding_ids,
            };
            match temporal.push_revision(&id, &input).await {
                Ok(state) => state,
                Err(err) => {
                    if should_delete_snapshot_on_error(&err) {
                        let _ = artifacts.delete_key(&snapshot_key).await;
                    }
                    return Err(err).with_context(|| format!("push revision to {id}"));
                }
            }
        }
        None => {
            let now = Utc::now();
            let depth = args.depth.unwrap_or_default();
            let input = ReviewWorkflowInput {
                review_id: target.review_id.clone(),
                project: snap.project.clone(),
                repo_full_name: snap.repo_full_name.clone(),
                title: snap.title.clone(),
                branch: snap.branch.clone(),
                base_ref: snap.base_ref.clone(),
                base_sha: snap.base_sha.clone(),
                head_sha: snap.head_sha.clone(),
                snapshot_origin: snap.snapshot_origin,
                summary_md,
                snapshot_key: snapshot_key.to_string(),
                gate,
                depth,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                models: model_override.unwrap_or_default(),
            };
            let initial_memo = ReviewSummary {
                review: Review {
                    id: target.review_id.clone(),
                    project: snap.project,
                    repo_full_name: snap.repo_full_name,
                    title: snap.title,
                    branch: snap.branch,
                    base_ref: snap.base_ref,
                    base_sha: snap.base_sha,
                    status: ReviewStatus::Open,
                    depth,
                    current_revision: 1,
                    created_at: now,
                    updated_at: now,
                },
                file_count: snap.file_count,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                audit_summary: None,
                has_warnings: false,
            };
            if let Err(err) = temporal
                .start_review(temporal_task_queue, &input, &initial_memo)
                .await
            {
                if should_delete_snapshot_on_error(&err) {
                    let _ = artifacts.delete_key(&snapshot_key).await;
                }
                return Err(err)
                    .with_context(|| format!("start ReviewWorkflow for {}", target.review_id));
            }
            temporal
                .get_state(&target.review_id)
                .await
                .with_context(|| format!("query initial state for {}", target.review_id))?
        }
    };

    if !args.no_wait {
        let Some(waited) = poll_until(&target.review_id, temporal, timeout, |s| {
            s.phase != ReviewPhase::Reviewing
        })
        .await?
        else {
            return write_timeout_json(stdout, &target.review_id);
        };
        state = waited;
    }

    write_state_output(stdout, &state, args.json)
}

pub(super) const fn should_delete_snapshot_on_error(err: &TemporalClientError) -> bool {
    match err {
        TemporalClientError::InvalidUrl(_)
        | TemporalClientError::InvalidInput(_)
        | TemporalClientError::Payload(_)
        | TemporalClientError::AlreadyExists(_)
        | TemporalClientError::NotFound(_)
        | TemporalClientError::AlreadyCompleted(_)
        | TemporalClientError::Rejected(_) => true,
        TemporalClientError::Rpc(_) => false,
    }
}

pub(super) fn resolve_model_config(
    existing_models: Option<&ReviewModelConfig>,
    override_model: Option<&str>,
    deduplicator_model: Option<&str>,
    verifier_model: Option<&str>,
) -> Option<ReviewModelConfig> {
    let base_override = non_empty(override_model);
    let dedup_override = non_empty(deduplicator_model);
    let verifier_override = non_empty(verifier_model);
    if base_override.is_none() && dedup_override.is_none() && verifier_override.is_none() {
        return None;
    }
    let mut cfg = match base_override {
        Some(model) => ReviewModelConfig::all(model),
        None => existing_models.cloned().unwrap_or_default(),
    };
    if let Some(model) = dedup_override {
        cfg.deduplicator_model = model.to_string();
    }
    if let Some(model) = verifier_override {
        cfg.verifier_model = model.to_string();
    }
    Some(cfg)
}

pub(super) fn read_markdown_file(raw_path: &str, flag_name: &str) -> Result<String> {
    let file = fs::File::open(raw_path).with_context(|| format!("open {flag_name} {raw_path}"))?;
    let content = read_bounded_utf8(
        file,
        MAX_MARKDOWN_FLAG_BYTES,
        &format!("{flag_name} {raw_path}"),
    )?;
    Ok(content.trim().to_string())
}

pub(super) fn parse_id_list(values: &[String]) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    for entry in values {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let id: i64 = trimmed
                .parse()
                .with_context(|| format!("invalid finding ID {trimmed:?} in --fixed"))?;
            out.push(id);
        }
    }
    Ok(out)
}
