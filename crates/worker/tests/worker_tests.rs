//! Integration tests for worker CacheLease, oversized stdout killing, and typed activities.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, pack_revision_files_tar_zst, pack_skill_tar_zst,
};
use krakozhia_protocol::audit::{ReviewAuditMode, ReviewStep};
use krakozhia_protocol::review::{FileChangeType, ReviewFileInput};
use krakozhia_protocol::skill::{
    ReviewSkillFileDigest, ReviewSkillFilePayload, compute_skill_content_hash,
};
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestGate, AuditManifestSkill, PlanReviewInput, PromptArchive,
    StepFindingsOutput, StepOutcome, StepOutputRef, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_worker::activities::WorkerState;
use krakozhia_worker::activities::codex::run_codex_review;
use krakozhia_worker::activities::planner::run_plan_review;
use krakozhia_worker::activities::synthesizer::run_synthesize_findings;
use krakozhia_worker::cli::{MAX_REVIEWER_JSONL_LINE_BYTES, ReviewerRunOptions, run_reviewer_cli};
use krakozhia_worker::config::{ReviewerKind, WorkerConfig};
use krakozhia_worker::progress::{ActivityRuntime, ReviewerHeartbeat};
use krakozhia_worker::runner::has_fresh_fallback_headroom;
use krakozhia_worker::workspace::LocalCache;
use sha2::{Digest, Sha256};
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

async fn seed_manifest(
    artifacts: &ArtifactStore,
    include_missing_skill: bool,
) -> (AuditManifest, ArtifactKey) {
    let snap_key = ArtifactKey::revision_snapshot("rev_1", 1).unwrap();
    let snap_bytes = pack_revision_files_tar_zst(
        &[ReviewFileInput {
            path: "src/lib.rs".to_string(),
            change_type: FileChangeType::Modified,
            after_content: "pub fn ok() {}\n".to_string(),
            ..Default::default()
        }],
        "",
        "## Impact\nCaller line\n",
    )
    .unwrap();
    artifacts.put_bytes(&snap_key, snap_bytes).await.unwrap();

    let skill_md = b"---\nname: sample\ndescription: sample skill\n---\nBody\n";
    let sha = hex::encode(Sha256::digest(skill_md));
    let skill_hash = compute_skill_content_hash(
        "Overlay note",
        &[ReviewSkillFileDigest {
            rel_path: "SKILL.md".to_string(),
            executable: false,
            sha256: sha.clone(),
        }],
    );
    let skill_key = ArtifactKey::skill_bundle("sample", &skill_hash).unwrap();
    if !include_missing_skill {
        let tar = pack_skill_tar_zst(&[ReviewSkillFilePayload {
            rel_path: "SKILL.md".to_string(),
            content: skill_md.to_vec(),
            executable: false,
            sha256: sha,
        }])
        .unwrap();
        artifacts.put_bytes(&skill_key, tar).await.unwrap();
    }

    let manifest = AuditManifest {
        review_id: "rev_1".to_string(),
        audit_id: "aud_1".to_string(),
        title: "Worker test".to_string(),
        project: "krakozhia".to_string(),
        revision: 1,
        mode: ReviewAuditMode::Full,
        snapshot_key: snap_key.to_string(),
        has_impact_md: true,
        design_doc_md: "# Design Doc\nSpec text\n".to_string(),
        gate: AuditManifestGate {
            non_doc_files: 1,
            changed_lines: 10,
            touched_paths: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
            ..Default::default()
        },
        skills: vec![AuditManifestSkill {
            name: "sample".to_string(),
            description: "sample skill".to_string(),
            content_hash: skill_hash,
            artifact_key: skill_key.to_string(),
            overlay_md: "Overlay note".to_string(),
            path_patterns: Vec::new(),
            lenses: Vec::new(),
        }],
        ..AuditManifest::default()
    };
    let manifest_key = ArtifactKey::audit_manifest("aud_1").unwrap();
    artifacts.put_json(&manifest_key, &manifest).await.unwrap();
    (manifest, manifest_key)
}

#[tokio::test]
async fn cache_lease_protects_active_dirs_from_eviction_and_skips_missing_skill() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let (manifest, _) = seed_manifest(&artifacts, true).await;
    let cache = LocalCache::new(tmp.path());

    let (l1, l2) = tokio::join!(
        cache.lease_snapshot(&artifacts, &manifest.snapshot_key),
        cache.lease_snapshot(&artifacts, &manifest.snapshot_key),
    );
    let l1 = l1.unwrap();
    let l2 = l2.unwrap();
    assert_eq!(l1.path(), l2.path());
    assert!(cache.is_leased(l1.path()));
    assert_eq!(cache.evict_unused_under("snapshots").await.unwrap(), 0);
    assert!(l1.path().exists());

    assert!(
        cache
            .lease_skill(&artifacts, &manifest.skills[0])
            .await
            .unwrap()
            .is_none()
    );

    drop(l1);
    let path = l2.path().to_path_buf();
    drop(l2);
    assert_eq!(cache.evict_unused_under("snapshots").await.unwrap(), 1);
    assert!(!path.exists());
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
        reviewer: "agy".to_string(),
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
async fn typed_worker_activities_archive_real_context_and_fallback_cleanly() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let (_manifest, manifest_key) = seed_manifest(&artifacts, false).await;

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
        server_url: String::new(),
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
        cache: LocalCache::new(tmp.path()),
        progress_client: None,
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
        krakozhia_protocol::temporal::CodexReviewInput {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            manifest_key: manifest_key.to_string(),
            prior_session_id: String::new(),
        },
    )
    .await
    .unwrap();
    let StepOutcome::Succeeded {
        step,
        output_key,
        finding_count,
        prompt_key,
        session_id,
        ..
    } = codex_out
    else {
        panic!("expected codex Succeeded");
    };
    assert_eq!(step, ReviewStep::Codex);
    assert_eq!(finding_count, 1);
    assert_eq!(session_id, "codex-s1");

    let saved: StepFindingsOutput = artifacts
        .get_json(&ArtifactKey::parse(&output_key).unwrap())
        .await
        .unwrap();
    assert!(saved.findings[0].anchor_verified);

    let archive: PromptArchive = artifacts
        .get_json_zst(&ArtifactKey::parse(&prompt_key).unwrap())
        .await
        .unwrap();
    assert!(
        archive
            .injected_context
            .iter()
            .any(|i| i.name == "DESIGN_DOC.md" && i.content_md.contains("Spec text"))
    );
    assert!(
        archive
            .injected_context
            .iter()
            .any(|i| i.name == "IMPACT.md" && i.content_md.contains("Caller line"))
    );
    assert!(
        archive
            .injected_context
            .iter()
            .any(|i| i.kind == "skill_overlay" && i.content_md == "Overlay note")
    );

    let plan_out = run_plan_review(
        &state,
        rt.clone(),
        PlanReviewInput {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            manifest_key: manifest_key.to_string(),
        },
    )
    .await
    .unwrap();
    assert!(plan_out.used_fallback);
    assert!(!plan_out.steps.is_empty());

    // Zero findings skips synthesizer without calling agy.
    let skipped = run_synthesize_findings(
        &state,
        rt,
        SynthesizeInput {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            manifest_key: manifest_key.to_string(),
            step_outputs: Vec::<StepOutputRef>::new(),
            existing_findings_key: None,
            next_local_id: 1,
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
