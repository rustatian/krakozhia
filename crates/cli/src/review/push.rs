//! Implementation of `krakozhia push` with branch auto-detection and continuous waiting.

use std::io::Write;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use krakozhia_artifacts::{ArtifactKey, ArtifactStore, pack_repo_snapshot_tar_zst_async};
use krakozhia_protocol::review::{Review, ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::{PushRevisionInput, ReviewPhase, ReviewWorkflowInput};
use krakozhia_protocol::temporal_client::{
    ReviewListScope, ReviewTemporalClient, TemporalClientError,
};
use uuid::Uuid;

use super::watch::poll_until_actionable;
use super::{PushArgs, parse_review_id};
use crate::gitdiff::{
    RepoContext, ReviewOptions, collect_review_snapshot_with_context, evaluate_diff_gate,
    resolve_repo_context,
};
use crate::non_empty;

struct PushTarget {
    review_id: String,
    revision: i32,
    is_new: bool,
    prior_base_sha: Option<String>,
    prior_head_sha: Option<String>,
}

fn select_branch_review<'a>(
    repo_ctx: &RepoContext,
    running: &'a [ReviewSummary],
) -> Result<Option<&'a ReviewSummary>> {
    if repo_ctx.branch.is_empty() || repo_ctx.branch == "HEAD" {
        return Ok(None);
    }
    let matches: Vec<&ReviewSummary> = running
        .iter()
        .filter(|summary| {
            if summary.review.status.is_closed() || summary.review.branch != repo_ctx.branch {
                return false;
            }
            if !repo_ctx.repo_full_name.is_empty() {
                summary
                    .review
                    .repo_full_name
                    .eq_ignore_ascii_case(&repo_ctx.repo_full_name)
            } else {
                summary.review.repo_full_name.is_empty()
                    && summary.review.project == repo_ctx.project
            }
        })
        .collect();
    match matches.as_slice() {
        [] => Ok(None),
        [single] => Ok(Some(*single)),
        many => {
            let ids: Vec<&str> = many.iter().map(|s| s.review.id.as_str()).collect();
            bail!(
                "multiple active reviews match branch {:?} ({}); pass review_id explicitly",
                repo_ctx.branch,
                ids.join(", ")
            );
        }
    }
}

async fn load_existing_target(id: &str, temporal: &ReviewTemporalClient) -> Result<PushTarget> {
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
    let prior_base_sha =
        Some(current.detail.revision.base_sha.trim().to_string()).filter(|sha| !sha.is_empty());
    let prior_head_sha =
        Some(current.detail.revision.head_sha.trim().to_string()).filter(|sha| !sha.is_empty());
    Ok(PushTarget {
        review_id: id.to_string(),
        revision: current.detail.review.current_revision + 1,
        is_new: false,
        prior_base_sha,
        prior_head_sha,
    })
}

async fn resolve_push_target(
    explicit_id: Option<&str>,
    repo_ctx: &RepoContext,
    temporal: &ReviewTemporalClient,
) -> Result<PushTarget> {
    if let Some(id) = explicit_id {
        return load_existing_target(id, temporal).await;
    }

    if !repo_ctx.branch.is_empty() && repo_ctx.branch != "HEAD" {
        let running = temporal
            .list_reviews_with_scope(0, ReviewListScope::RunningOnly)
            .await
            .context("list active reviews for branch")?;
        if let Some(matched) = select_branch_review(repo_ctx, &running)? {
            return load_existing_target(&matched.review.id, temporal).await;
        }
    }

    let short = &Uuid::new_v4().simple().to_string()[..12];
    Ok(PushTarget {
        review_id: format!("rev-{short}"),
        revision: 1,
        is_new: true,
        prior_base_sha: None,
        prior_head_sha: None,
    })
}

pub(crate) async fn run_push(
    args: PushArgs,
    temporal: &ReviewTemporalClient,
    temporal_task_queue: &str,
    artifacts: &ArtifactStore,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()> {
    let explicit_id = non_empty(args.review_id.as_deref())
        .map(parse_review_id)
        .transpose()?;
    let summary_text = args
        .summary
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();

    let repo_ctx = resolve_repo_context(None).await?;
    let target = resolve_push_target(explicit_id.as_deref(), &repo_ctx, temporal).await?;

    let snap = collect_review_snapshot_with_context(
        repo_ctx,
        &ReviewOptions {
            work_dir: None,
            base: args.base,
            prior_base_sha: target.prior_base_sha,
            prior_head_sha: target.prior_head_sha,
        },
    )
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

    if target.is_new {
        let now = Utc::now();
        let input = ReviewWorkflowInput {
            review_id: target.review_id.clone(),
            project: snap.project.clone(),
            repo_full_name: snap.repo_full_name.clone(),
            title: snap.title.clone(),
            branch: snap.branch.clone(),
            base_ref: snap.base_ref.clone(),
            base_sha: snap.base_sha.clone(),
            head_sha: snap.head_sha.clone(),
            summary_md: summary_text,
            snapshot_key: snapshot_key.to_string(),
            gate,
            added_lines: snap.added_lines,
            deleted_lines: snap.deleted_lines,
            file_count: snap.file_count,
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
    } else {
        let input = PushRevisionInput {
            expected_revision: Some(target.revision),
            base_sha: snap.base_sha,
            head_sha: snap.head_sha,
            step_summary_md: summary_text,
            snapshot_key: snapshot_key.to_string(),
            gate,
            added_lines: snap.added_lines,
            deleted_lines: snap.deleted_lines,
            file_count: snap.file_count,
        };
        if let Err(err) = temporal.push_revision(&target.review_id, &input).await {
            if should_delete_snapshot_on_error(&err) {
                let _ = artifacts.delete_key(&snapshot_key).await;
            }
            return Err(err).with_context(|| format!("push revision to {}", target.review_id));
        }
    }

    writeln!(
        stderr,
        "review_id={} revision={}",
        target.review_id, target.revision
    )?;
    stderr.flush()?;

    let state = poll_until_actionable(&target.review_id, temporal, stderr).await?;
    writeln!(stdout, "{}", serde_json::to_string_pretty(&state)?)?;
    Ok(())
}

const fn should_delete_snapshot_on_error(err: &TemporalClientError) -> bool {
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn summary(
        id: &str,
        project: &str,
        repo_full_name: &str,
        branch: &str,
        status: ReviewStatus,
    ) -> ReviewSummary {
        ReviewSummary {
            review: Review {
                id: id.to_string(),
                project: project.to_string(),
                repo_full_name: repo_full_name.to_string(),
                branch: branch.to_string(),
                status,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn select_branch_review_matches_repo_and_branch_and_rejects_ambiguity() {
        let gh_ctx = RepoContext {
            repo_root: PathBuf::from("/tmp/repo"),
            branch: "feat/cli".to_string(),
            project: "krakozhia".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
        };
        let local_ctx = RepoContext {
            repo_root: PathBuf::from("/tmp/local"),
            branch: "feat/cli".to_string(),
            project: "local-tool".to_string(),
            repo_full_name: String::new(),
        };
        let detached_ctx = RepoContext {
            branch: "HEAD".to_string(),
            ..gh_ctx.clone()
        };

        let cases = [
            ("empty list", &gh_ctx, vec![], Ok(None)),
            (
                "case-insensitive repo match",
                &gh_ctx,
                vec![
                    summary(
                        "rev-other",
                        "krakozhia",
                        "rustatian/krakozhia",
                        "other",
                        ReviewStatus::Open,
                    ),
                    summary(
                        "rev-closed",
                        "krakozhia",
                        "rustatian/krakozhia",
                        "feat/cli",
                        ReviewStatus::Approved,
                    ),
                    summary(
                        "rev-hit",
                        "krakozhia",
                        "Rustatian/Krakozhia",
                        "feat/cli",
                        ReviewStatus::Open,
                    ),
                ],
                Ok(Some("rev-hit")),
            ),
            (
                "local project fallback when repo_full_name is empty",
                &local_ctx,
                vec![
                    summary(
                        "rev-gh",
                        "local-tool",
                        "org/local-tool",
                        "feat/cli",
                        ReviewStatus::Open,
                    ),
                    summary(
                        "rev-local",
                        "local-tool",
                        "",
                        "feat/cli",
                        ReviewStatus::Open,
                    ),
                ],
                Ok(Some("rev-local")),
            ),
            (
                "detached HEAD never auto-matches",
                &detached_ctx,
                vec![summary(
                    "rev-hit",
                    "krakozhia",
                    "rustatian/krakozhia",
                    "HEAD",
                    ReviewStatus::Open,
                )],
                Ok(None),
            ),
            (
                "multiple open reviews return error with ids",
                &gh_ctx,
                vec![
                    summary(
                        "rev-1",
                        "krakozhia",
                        "rustatian/krakozhia",
                        "feat/cli",
                        ReviewStatus::Open,
                    ),
                    summary(
                        "rev-2",
                        "krakozhia",
                        "rustatian/krakozhia",
                        "feat/cli",
                        ReviewStatus::Open,
                    ),
                ],
                Err(&["rev-1", "rev-2"][..]),
            ),
        ];

        for (name, ctx, running, expected) in cases {
            let actual = select_branch_review(ctx, &running);
            match expected {
                Ok(want_id) => {
                    let got = actual.unwrap_or_else(|e| panic!("{name}: unexpected err: {e}"));
                    assert_eq!(got.map(|s| s.review.id.as_str()), want_id, "{name}");
                }
                Err(want_ids) => {
                    let msg = actual
                        .expect_err(&format!("{name}: expected error"))
                        .to_string();
                    for id in want_ids {
                        assert!(msg.contains(id), "{name}: missing {id} in {msg}");
                    }
                }
            }
        }
    }

    #[test]
    fn should_delete_snapshot_on_error_retains_rpc_failures() {
        assert!(!should_delete_snapshot_on_error(&TemporalClientError::Rpc(
            "timeout".to_string()
        )));
        assert!(should_delete_snapshot_on_error(
            &TemporalClientError::Rejected("stale revision".to_string())
        ));
        assert!(should_delete_snapshot_on_error(
            &TemporalClientError::AlreadyExists("dup".to_string())
        ));
    }
}
