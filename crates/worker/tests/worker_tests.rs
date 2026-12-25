//! Integration tests for skills ETag caching, full-repo job materialization, and inline activities.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, RepoSnapshotInput, SkillBundleInput, SnapshotFileEntry,
    pack_repo_snapshot_tar_zst, pack_skills_bundle_tar_zst,
};
use krakozhia_protocol::audit::{ReviewAuditMode, ReviewStep};
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{RevisionChangedFile, RevisionSnapshotMeta};
use krakozhia_protocol::skill::{ReviewSkillFilePayload, SkillsBundleEntry};
use krakozhia_protocol::temporal::{
    AuditManifestGate, CodexReviewInput, PlanReviewInput, ReviewActivityContext, StepOutcome,
    SynthesisOutcome, SynthesizeInput,
};
use krakozhia_worker::activities::WorkerState;
use krakozhia_worker::activities::codex::run_codex_review;
use krakozhia_worker::activities::planner::run_plan_review;
use krakozhia_worker::activities::synthesizer::run_synthesize_findings;
use krakozhia_worker::cli::{MAX_REVIEWER_JSONL_LINE_BYTES, ReviewerRunOptions, run_reviewer_cli};
use krakozhia_worker::config::{ReviewerKind, WorkerConfig};
use krakozhia_worker::progress::{ActivityRuntime, ReviewerHeartbeat};
use krakozhia_worker::runner::has_fresh_fallback_headroom;
use krakozhia_worker::workspace::{SkillsBundleCache, materialize_repo_job};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct TestActivityRuntime {
    attempt: u32,
    max_attempts: u32,
    deadline: Option<SystemTime>,
    cancel: CancellationToken,
}

impl ActivityRuntime for TestActivityRuntime {
    fn attempt(&self) -> u32 {
        self.attempt
    }

    fn max_attempts(&self, _default_max: u32) -> u32 {
        self.max_attempts
    }

    fn deadline(&self) -> Option<SystemTime> {
        self.deadline
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    async fn record_heartbeat(&self, _hb: ReviewerHeartbeat) {}

    fn last_heartbeat_session_id(&self) -> String {
        String::new()
    }
}

fn write_exec_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

async fn seed_context_and_bundle(artifacts: &ArtifactStore) -> ReviewActivityContext {
    let snap_key = ArtifactKey::revision_snapshot("rev_1", 1).unwrap();
    let snap_bytes = pack_repo_snapshot_tar_zst(&RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            changed_files: vec![RevisionChangedFile {
                path: "src/lib.rs".to_string(),
                change_type: krakozhia_protocol::review::FileChangeType::Modified,
                added_lines: 1,
                deleted_lines: 1,
                omitted_reason: String::new(),
                ..Default::default()
            }],
            tracked_file_count: 1,
            ..Default::default()
        },
        diff_patch:
            "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn old() {}\n+pub fn ok() {}\n"
                .to_string(),
        repo_files: vec![SnapshotFileEntry {
            rel_path: "src/lib.rs".to_string(),
            content: b"pub fn ok() {}\n".to_vec(),
        }],
        before_files: vec![SnapshotFileEntry {
            rel_path: "src/lib.rs".to_string(),
            content: b"pub fn old() {}\n".to_vec(),
        }],
    })
    .unwrap();
    artifacts.put_bytes(&snap_key, snap_bytes).await.unwrap();

    let bundle_bytes = pack_skills_bundle_tar_zst(&[SkillBundleInput {
        meta: SkillsBundleEntry {
            name: "sample".to_string(),
            description: "sample skill".to_string(),
            languages: vec!["rust".to_string()],
            overlay_md: "Overlay note".to_string(),
            content_hash: "a".repeat(64),
            ..Default::default()
        },
        files: vec![ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: b"---\nname: sample\ndescription: sample skill\n---\nBody\n".to_vec(),
            executable: false,
            sha256: String::new(),
        }],
    }])
    .unwrap();
    artifacts
        .put_bytes(&ArtifactKey::skills_bundle(), bundle_bytes)
        .await
        .unwrap();

    ReviewActivityContext {
        review_id: "rev_1".to_string(),
        audit_id: "aud_1".to_string(),
        title: "Worker test".to_string(),
        project: "krakozhia".to_string(),
        revision: 1,
        mode: ReviewAuditMode::Full,
        snapshot_key: snap_key.to_string(),
        design_doc_md: "# Design Doc\nSpec text\n".to_string(),
        gate: AuditManifestGate {
            non_doc_files: 1,
            changed_lines: 10,
            touched_paths: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn skills_cache_refreshes_by_etag_and_materializes_full_repo() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let ctx = seed_context_and_bundle(&artifacts).await;
    let cache = SkillsBundleCache::new(tmp.path());

    let (dir1, manifest1) = cache.refresh(&artifacts).await.unwrap();
    assert_eq!(manifest1.skills.len(), 1);
    let skill_md = fs::read_to_string(dir1.join("sample/SKILL.md")).unwrap();
    assert!(skill_md.contains("Overlay note"));

    let (dir2, _) = cache.refresh(&artifacts).await.unwrap();
    assert_eq!(dir1, dir2);

    // Replace bundle in store to verify ETag refresh loads updated skills.
    let updated = pack_skills_bundle_tar_zst(&[SkillBundleInput {
        meta: SkillsBundleEntry {
            name: "updated".to_string(),
            description: "new skill".to_string(),
            content_hash: "b".repeat(64),
            ..Default::default()
        },
        files: vec![ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: b"---\nname: updated\n---\nNew body\n".to_vec(),
            executable: false,
            sha256: String::new(),
        }],
    }])
    .unwrap();
    artifacts
        .put_bytes(&ArtifactKey::skills_bundle(), updated)
        .await
        .unwrap();
    let (dir3, manifest3) = cache.refresh(&artifacts).await.unwrap();
    assert_ne!(dir1, dir3);
    assert_eq!(manifest3.skills[0].name, "updated");

    let ws = materialize_repo_job(
        tmp.path(),
        &artifacts,
        &dir1,
        &ctx,
        "codex",
        &manifest1.skills,
    )
    .await
    .unwrap();
    assert!(ws.repo_dir.join("src/lib.rs").exists());
    assert!(ws.job_dir.join("before/src/lib.rs").exists());
    assert!(ws.job_dir.join("diff.patch").exists());
    let job_dir = ws.job_dir.clone();
    ws.cleanup().await;
    assert!(!job_dir.exists());
}

#[tokio::test]
async fn oversized_stdout_line_terminates_child_without_hanging() {
    let tmp = TempDir::new().unwrap();
    let script = write_exec_script(
        tmp.path(),
        "fake-agy",
        &format!(
            "#!/bin/sh\nhead -c {} /dev/zero | tr '\\0' 'a'\necho ''\nsleep 30\n",
            MAX_REVIEWER_JSONL_LINE_BYTES + 1024
        ),
    );
    let opts = ReviewerRunOptions {
        reviewer: ReviewerKind::Agy,
        binary: script,
        prompt: "hi".to_string(),
        work_dir: tmp.path().to_path_buf(),
        ref_dir: tmp.path().to_path_buf(),
        ..Default::default()
    };
    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        run_reviewer_cli(&opts, &cancel, |_, _| {}),
    )
    .await
    .expect("must not hang on oversized line")
    .unwrap_err();
    assert!(err.to_string().contains("exceeded"), "got {err}");
}

#[tokio::test]
async fn typed_worker_activities_return_findings_and_synthesis_inline() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let ctx = seed_context_and_bundle(&artifacts).await;

    let codex_bin = write_exec_script(
        tmp.path(),
        "codex-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"codex-s1\"}'\nprintf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"{\\\"summary_md\\\":\\\"checked\\\",\\\"findings\\\":[{\\\"title\\\":\\\"Bug\\\",\\\"severity\\\":\\\"high\\\",\\\"file_path\\\":\\\"src/lib.rs\\\",\\\"side\\\":\\\"after\\\",\\\"start_line\\\":1,\\\"end_line\\\":1,\\\"body_md\\\":\\\"bad\\\"}]}\"}}'\n",
    );
    let agy_plan_bad = write_exec_script(
        tmp.path(),
        "agy-bad-plan",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"plan-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"response\":\"not json\"}}'\n",
    );
    let base_config = WorkerConfig {
        temporal_address: "127.0.0.1:7233".to_string(),
        temporal_namespace: "default".to_string(),
        reviewer_queue_prefix: "krakozhia-review".to_string(),
        reviewers: vec![ReviewerKind::Agy, ReviewerKind::Codex],
        work_root: tmp.path().to_path_buf(),
        agy_cmd: "agy".to_string(),
        agy_mode: "plan".to_string(),
        codex_cmd: "codex".to_string(),
        agy_concurrency: 1,
        codex_concurrency: 1,
        agy_allow_auto_agent_mode_without_sandbox: None,
    };
    let state = WorkerState {
        artifacts: artifacts.clone(),
        skills_cache: SkillsBundleCache::new(tmp.path()),
        config: base_config,
        resolved_bins: Arc::new(HashMap::from([
            (ReviewerKind::Codex, codex_bin),
            (ReviewerKind::Agy, agy_plan_bad),
        ])),
    };

    let rt = TestActivityRuntime {
        attempt: 1,
        max_attempts: 2,
        deadline: Some(SystemTime::now() + Duration::from_secs(300)),
        cancel: CancellationToken::new(),
    };
    let codex_out = run_codex_review(
        &state,
        rt.clone(),
        CodexReviewInput {
            ctx: ctx.clone(),
            prior_session_id: String::new(),
        },
    )
    .await
    .unwrap();
    let StepOutcome::Succeeded {
        step,
        findings,
        session_id,
        ..
    } = codex_out
    else {
        panic!("expected codex Succeeded");
    };
    assert_eq!(step, ReviewStep::Codex);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].anchor_verified);
    assert_eq!(session_id, "codex-s1");

    let plan_out = run_plan_review(&state, rt.clone(), PlanReviewInput { ctx: ctx.clone() })
        .await
        .unwrap();
    assert!(plan_out.used_fallback);
    assert!(!plan_out.steps.is_empty());

    // Zero findings skips synthesizer without calling agy.
    let skipped = run_synthesize_findings(
        &state,
        rt,
        SynthesizeInput {
            ctx,
            findings: Vec::<ReviewFinding>::new(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(skipped, SynthesisOutcome::Skipped { .. }));

    assert!(!has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(60)
    )));
    assert!(has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(180)
    )));
}
