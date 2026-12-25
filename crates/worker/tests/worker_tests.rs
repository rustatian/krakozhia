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
use krakozhia_protocol::audit::{ReviewAuditMode, ReviewStep, SpecialistLens};
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{RevisionChangedFile, RevisionSnapshotMeta};
use krakozhia_protocol::skill::{ReviewSkillFilePayload, SkillsBundleEntry};
use krakozhia_protocol::temporal::{
    AuditManifestGate, CodexReviewInput, GeneralReviewInput, PlanReviewInput,
    ReviewActivityContext, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_worker::activities::WorkerState;
use krakozhia_worker::activities::codex::run_codex_review;
use krakozhia_worker::activities::planner::run_plan_review;
use krakozhia_worker::activities::specialist::{run_general_review, run_specialist_review};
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
    let base_key = ArtifactKey::revision_snapshot("rev_1", 1).unwrap();
    let base_bytes = pack_repo_snapshot_tar_zst(&RepoSnapshotInput {
        meta: RevisionSnapshotMeta::default(),
        diff_patch: String::new(),
        design_doc_md: String::new(),
        repo_files: vec![SnapshotFileEntry {
            rel_path: "src/lib.rs".to_string(),
            content: b"pub fn rev1() {}\n".to_vec(),
        }],
        before_files: Vec::new(),
    })
    .unwrap();
    artifacts.put_bytes(&base_key, base_bytes).await.unwrap();

    let snap_key = ArtifactKey::revision_snapshot("rev_1", 2).unwrap();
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
        design_doc_md: "# Design Doc\nSpec text\n".to_string(),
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
        revision: 2,
        base_revision: 1,
        mode: ReviewAuditMode::Delta,
        snapshot_key: snap_key.to_string(),
        base_snapshot_key: Some(base_key.to_string()),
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
async fn skills_cache_handles_missing_etag_cold_start_corrupt_and_delta_workspace() {
    let tmp = TempDir::new().unwrap();
    let empty_artifacts = ArtifactStore::in_memory();
    let empty_cache = SkillsBundleCache::new(tmp.path());
    let missing = empty_cache.refresh(&empty_artifacts).await.unwrap();
    assert!(missing.manifest.skills.is_empty());

    let artifacts = ArtifactStore::in_memory();
    let ctx = seed_context_and_bundle(&artifacts).await;
    let cache = SkillsBundleCache::new(tmp.path());

    let b1 = cache.refresh(&artifacts).await.unwrap();
    assert_eq!(b1.manifest.skills.len(), 1);
    let skill_md = fs::read_to_string(b1.dir.join("sample/SKILL.md")).unwrap();
    assert!(skill_md.contains("Overlay note"));

    let b2 = cache.refresh(&artifacts).await.unwrap();
    assert_eq!(b1.dir, b2.dir);

    // Cold-start cache instance reuses existing on-disk ETag directory without re-extracting.
    let cold_cache = SkillsBundleCache::new(tmp.path());
    let b_cold = cold_cache.refresh(&artifacts).await.unwrap();
    assert_eq!(b1.dir, b_cold.dir);
    assert_eq!(b_cold.manifest.skills[0].name, "sample");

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
    let b3 = cache.refresh(&artifacts).await.unwrap();
    assert_ne!(b1.dir, b3.dir);
    assert_eq!(b3.manifest.skills[0].name, "updated");

    // Corrupt bundle returns error and cleans up its temporary extraction directory.
    artifacts
        .put_bytes(&ArtifactKey::skills_bundle(), b"not-zstd".as_slice().into())
        .await
        .unwrap();
    assert!(cache.refresh(&artifacts).await.is_err());
    let leftover_tmps: Vec<_> = fs::read_dir(tmp.path().join("_skills_bundle"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftover_tmps.is_empty(), "corrupt extract left temp dir");

    let ws = materialize_repo_job(
        tmp.path(),
        &artifacts,
        &b1.dir,
        &ctx,
        "codex",
        &b1.manifest.skills,
    )
    .await
    .unwrap();
    assert!(ws.repo_dir.join("src/lib.rs").exists());
    assert!(ws.job_dir.join("before/src/lib.rs").exists());
    assert!(ws.job_dir.join("diff.patch").exists());
    assert!(ws.design_doc_path.as_ref().is_some_and(|p| p.is_file()));
    let base_repo = ws
        .base_repo_dir
        .as_ref()
        .expect("delta workspace must materialize base repo");
    assert_eq!(
        fs::read_to_string(base_repo.join("src/lib.rs")).unwrap(),
        "pub fn rev1() {}\n"
    );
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
async fn typed_worker_activities_cover_fallback_general_specialist_and_synthesis() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let ctx = seed_context_and_bundle(&artifacts).await;

    // Fails when invoked with `resume`, succeeds on fresh-session fallback.
    let codex_bin = write_exec_script(
        tmp.path(),
        "codex-fallback",
        "#!/bin/sh\nif [ \"$2\" = \"resume\" ]; then echo 'session not found' >&2; exit 1; fi\nprintf '%s\\n' '{\"type\":\"thread.started\",\"thread_id\":\"codex-fresh\"}'\nprintf '%s\\n' '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"{\\\"summary_md\\\":\\\"checked\\\",\\\"findings\\\":[{\\\"title\\\":\\\"Bug\\\",\\\"severity\\\":\\\"high\\\",\\\"file_path\\\":\\\"src/lib.rs\\\",\\\"side\\\":\\\"after\\\",\\\"start_line\\\":1,\\\"end_line\\\":1,\\\"body_md\\\":\\\"bad\\\"}]}\"}}'\n",
    );
    let agy_plan_bad = write_exec_script(
        tmp.path(),
        "agy-bad-plan",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"plan-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"response\":\"not json\"}}'\n",
    );
    let agy_review_ok = write_exec_script(
        tmp.path(),
        "agy-review-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"agy-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"clean\",\"findings\":[{\"title\":\"Check\",\"severity\":\"medium\",\"file_path\":\"src/lib.rs\",\"side\":\"after\",\"start_line\":1,\"end_line\":1,\"body_md\":\"note\"}]}}}'\n",
    );
    let agy_synth_ok = write_exec_script(
        tmp.path(),
        "agy-synth-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"syn-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"merged\",\"clusters\":[{\"canonical_finding_id\":10,\"duplicate_ids\":[11],\"found_by_nodes\":[\"codex:full\",\"agy:general\"]}],\"dismissals\":[]}}}'\n",
    );
    let agy_synth_bad_id = write_exec_script(
        tmp.path(),
        "agy-synth-bad-id",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"syn-bad\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"bad\",\"clusters\":[{\"canonical_finding_id\":999,\"duplicate_ids\":[],\"found_by_nodes\":[]}],\"dismissals\":[]}}}'\n",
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
    let make_state = |agy_bin: std::path::PathBuf| WorkerState {
        artifacts: artifacts.clone(),
        skills_cache: SkillsBundleCache::new(tmp.path()),
        config: base_config.clone(),
        resolved_bins: Arc::new(HashMap::from([
            (ReviewerKind::Codex, codex_bin.clone()),
            (ReviewerKind::Agy, agy_bin),
        ])),
    };

    let rt = TestActivityRuntime {
        attempt: 1,
        max_attempts: 2,
        deadline: Some(SystemTime::now() + Duration::from_secs(300)),
        cancel: CancellationToken::new(),
    };

    // Codex resumes stale session, fails transiently, and falls back to fresh session.
    let state = make_state(agy_plan_bad);
    let codex_out = run_codex_review(
        &state,
        rt.clone(),
        CodexReviewInput {
            ctx: ctx.clone(),
            prior_session_id: "stale-session".to_string(),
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
        panic!("expected codex Succeeded after fallback");
    };
    assert_eq!(step, ReviewStep::Codex);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].anchor_verified);
    assert_eq!(session_id, "codex-fresh");

    let plan_out = run_plan_review(&state, rt.clone(), PlanReviewInput { ctx: ctx.clone() })
        .await
        .unwrap();
    assert!(plan_out.used_fallback);
    assert!(!plan_out.steps.is_empty());

    // General and specialist agy reviews succeed with verified anchors.
    let review_state = make_state(agy_review_ok);
    let gen_out = run_general_review(
        &review_state,
        rt.clone(),
        GeneralReviewInput {
            ctx: ctx.clone(),
            prior_session_id: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        gen_out,
        StepOutcome::Succeeded {
            step: ReviewStep::General,
            ..
        }
    ));

    let spec_out = run_specialist_review(
        &review_state,
        rt.clone(),
        SpecialistLens::CorrectnessSecurity,
        SpecialistReviewInput {
            ctx: ctx.clone(),
            focus_bullets: vec!["Check errors".to_string()],
            assigned_skills: vec!["sample".to_string()],
            prior_session_id: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        spec_out,
        StepOutcome::Succeeded {
            step: ReviewStep::CorrectnessSecurity,
            ..
        }
    ));

    // Zero findings skips synthesizer without calling agy.
    let skipped = run_synthesize_findings(
        &review_state,
        rt.clone(),
        SynthesizeInput {
            ctx: ctx.clone(),
            findings: Vec::<ReviewFinding>::new(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(skipped, SynthesisOutcome::Skipped { .. }));

    // Non-empty synthesis merges valid IDs.
    let now = chrono::Utc::now();
    let make_finding = |id: i64, title: &str| ReviewFinding {
        id,
        audit_id: "aud_1".to_string(),
        review_id: "rev_1".to_string(),
        revision: 2,
        reviewer: "codex".to_string(),
        node_key: "codex:full".to_string(),
        found_by_nodes: Vec::new(),
        anchor_verified: Some(true),
        duplicate_of_id: None,
        severity: krakozhia_protocol::finding::ReviewFindingSeverity::High,
        likelihood: krakozhia_protocol::finding::ReviewFindingLikelihood::High,
        category: krakozhia_protocol::finding::ReviewFindingCategory::Bug,
        file_path: "src/lib.rs".to_string(),
        side: krakozhia_protocol::finding::ReviewFindingSide::After,
        start_line: 1,
        end_line: 1,
        code_snippet: String::new(),
        title: title.to_string(),
        body_md: "body".to_string(),
        trigger_md: String::new(),
        suggested_fix_md: String::new(),
        references: Vec::new(),
        triage_status: krakozhia_protocol::finding::ReviewFindingTriageStatus::Pending,
        main_agent_note: String::new(),
        human_decision: krakozhia_protocol::finding::ReviewFindingHumanDecision::Pending,
        fixed_in_revision: 0,
        created_at: now,
        updated_at: now,
    };
    let input_findings = vec![make_finding(10, "A"), make_finding(11, "B")];
    let synth_state = make_state(agy_synth_ok);
    let synth_out = run_synthesize_findings(
        &synth_state,
        rt.clone(),
        SynthesizeInput {
            ctx: ctx.clone(),
            findings: input_findings.clone(),
        },
    )
    .await
    .unwrap();
    let SynthesisOutcome::Succeeded {
        output, session_id, ..
    } = synth_out
    else {
        panic!("expected synthesis Succeeded");
    };
    assert_eq!(session_id, "syn-s1");
    assert_eq!(output.clusters.len(), 1);
    assert_eq!(output.clusters[0].duplicate_ids, vec![11]);

    // Unknown finding ID in synthesizer output fails cleanly on final attempt.
    let bad_synth_state = make_state(agy_synth_bad_id);
    let terminal_rt = TestActivityRuntime {
        attempt: 2,
        max_attempts: 2,
        deadline: Some(SystemTime::now() + Duration::from_secs(300)),
        cancel: CancellationToken::new(),
    };
    let bad_out = run_synthesize_findings(
        &bad_synth_state,
        terminal_rt,
        SynthesizeInput {
            ctx,
            findings: input_findings,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        bad_out,
        SynthesisOutcome::Failed { error, .. } if error.contains("unknown canonical_finding_id 999")
    ));

    assert!(!has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(60)
    )));
    assert!(has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(180)
    )));
}
