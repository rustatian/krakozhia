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
use super::{PushArgs, parse_review_id, print_state_summary, read_bounded_utf8};
use crate::gitdiff::{ReviewOptions, collect_review_snapshot, evaluate_diff_gate};

pub(super) const MAX_MARKDOWN_FLAG_BYTES: usize = 256 * 1024;

pub(super) async fn run_push(
    args: PushArgs,
    temporal: &ReviewTemporalClient,
    temporal_task_queue: &str,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
) -> Result<()> {
    let model_override = args
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| resolve_model_config(Some(m)));
    let fixed_finding_ids = parse_id_list(&args.fixed)?;
    let timeout = parse_duration(&args.timeout)?;
    let existing_id = args
        .review
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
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
    }

    let (review_id, revision) = match &existing_id {
        Some(id) => {
            let current = temporal
                .get_state(id)
                .await
                .with_context(|| format!("load existing review {id}"))?;
            if matches!(
                current.detail.review.status,
                ReviewStatus::Approved | ReviewStatus::Archived
            ) {
                bail!("cannot push a revision to closed review {id}");
            }
            if current.phase == ReviewPhase::Reviewing {
                bail!("cannot push a revision while review {id} has an active audit");
            }
            (id.clone(), current.detail.review.current_revision + 1)
        }
        None => {
            let short = &Uuid::new_v4().simple().to_string()[..12];
            (format!("rev-{short}"), 1)
        }
    };

    let summary_md = if let Some(path) = args.summary_file.clone() {
        read_optional_file_async(Some(path), "--summary-file").await?
    } else {
        args.summary
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };

    let snap = collect_review_snapshot(&ReviewOptions {
        work_dir: None,
        project: args.project,
        base: args.base,
        range: args.range,
        working_tree: args.working_tree,
        title: args.title.clone(),
    })
    .await?;

    let gate = evaluate_diff_gate(&snap.snapshot_input.meta.changed_files);

    let attempt = &Uuid::new_v4().simple().to_string()[..12];
    let snapshot_key = ArtifactKey::revision_snapshot_attempt(&review_id, revision, attempt)?;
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
                expected_revision: Some(revision),
                title: args.title.unwrap_or_default(),
                base_sha: snap.base_sha,
                head_sha: snap.head_sha,
                snapshot_origin: snap.snapshot_origin,
                summary_md,
                step_summary_md,
                snapshot_key: snapshot_key.to_string(),
                gate,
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
            let input = ReviewWorkflowInput {
                review_id: review_id.clone(),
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
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                file_count: snap.file_count,
                models: model_override.unwrap_or_default(),
            };
            let initial_memo = ReviewSummary {
                review: Review {
                    id: review_id.clone(),
                    project: snap.project,
                    repo_full_name: snap.repo_full_name,
                    title: snap.title,
                    branch: snap.branch,
                    base_ref: snap.base_ref,
                    base_sha: snap.base_sha,
                    status: ReviewStatus::Open,
                    current_revision: 1,
                    created_at: now,
                    updated_at: now,
                },
                file_count: snap.file_count,
                added_lines: snap.added_lines,
                deleted_lines: snap.deleted_lines,
                audit_summary: None,
            };
            if let Err(err) = temporal
                .start_review(temporal_task_queue, &input, &initial_memo)
                .await
            {
                if should_delete_snapshot_on_error(&err) {
                    let _ = artifacts.delete_key(&snapshot_key).await;
                }
                return Err(err).with_context(|| format!("start ReviewWorkflow for {review_id}"));
            }
            temporal
                .get_state(&review_id)
                .await
                .with_context(|| format!("query initial state for {review_id}"))?
        }
    };

    if !args.no_wait {
        if let Some(waited) = poll_until(&review_id, temporal, timeout, |s| {
            s.phase != ReviewPhase::Reviewing
        })
        .await?
        {
            state = waited;
        } else {
            return write_timeout_json(stdout, &review_id);
        }
    }

    if args.json {
        writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
        return Ok(());
    }
    print_state_summary(stdout, &state)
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

pub(super) fn resolve_model_config(override_model: Option<&str>) -> ReviewModelConfig {
    let Some(model) = override_model.map(str::trim).filter(|v| !v.is_empty()) else {
        return ReviewModelConfig::default();
    };
    ReviewModelConfig {
        planner_model: model.to_string(),
        reviewer_model: model.to_string(),
        synthesizer_model: model.to_string(),
    }
}

async fn read_optional_file_async(path: Option<String>, flag_name: &'static str) -> Result<String> {
    let Some(raw_path) = path.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) else {
        return Ok(String::new());
    };
    tokio::task::spawn_blocking(move || read_markdown_file(&raw_path, flag_name))
        .await
        .context("join markdown flag reader")?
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
