//! Integration tests for skills ETag caching, full-repo job materialization, and inline activities.

use std::fs;
use std::os::unix::fs::PermissionsExt;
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
    AuditManifestGate, GeneralReviewInput, PlanReviewInput, REVIEW_WORKER_QUEUE,
    ReviewActivityContext, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_worker::activities::WorkerState;
use krakozhia_worker::activities::planner::run_plan_review;
use krakozhia_worker::activities::specialist::{run_general_review, run_specialist_review};
use krakozhia_worker::activities::synthesizer::run_synthesize_findings;
use krakozhia_worker::cli::{MAX_REVIEWER_JSONL_LINE_BYTES, ReviewerRunOptions, run_reviewer_cli};
use krakozhia_worker::config::WorkerConfig;
use krakozhia_worker::progress::{ActivityRuntime, ReviewerHeartbeat};
use krakozhia_worker::runner::has_fresh_fallback_headroom;
use krakozhia_worker::workspace::{MaterializeJobRequest, SkillsBundleCache, materialize_repo_job};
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
    let base_key = ArtifactKey::revision_snapshot_attempt("rev_1", 1, "a1").unwrap();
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

    let snap_key = ArtifactKey::revision_snapshot_attempt("rev_1", 2, "a2").unwrap();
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
            total_touched_paths: 1,
            touched_paths: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
            ..Default::default()
        },
        ..Default::default()
    }
}

#[tokio::test]
async fn skills_cache_handles_missing_etag_cold_start_corrupt_and_delta_workspace_cleanup() {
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

    let cold_cache = SkillsBundleCache::new(tmp.path());
    let b_cold = cold_cache.refresh(&artifacts).await.unwrap();
    assert_eq!(b1.dir, b_cold.dir);
    assert_eq!(b_cold.manifest.skills[0].name, "sample");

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

    let ws = materialize_repo_job(MaterializeJobRequest {
        work_root: tmp.path(),
        artifacts: &artifacts,
        bundle_root: &b1.dir,
        bundle_manifest: &b1.manifest,
        bundle_lease: b1.lease,
        ctx: &ctx,
        node_key: "general",
        skill_filter: None,
        lens_slug: None,
    })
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

    // Missing base snapshot fails and cleans up the already-extracted job_dir (#106).
    let mut bad_base_ctx = ctx.clone();
    bad_base_ctx.base_snapshot_key = Some("reviews/rev_1/rev-missing.tar.zst".to_string());
    assert!(
        materialize_repo_job(MaterializeJobRequest {
            work_root: tmp.path(),
            artifacts: &artifacts,
            bundle_root: &b1.dir,
            bundle_manifest: &b1.manifest,
            bundle_lease: None,
            ctx: &bad_base_ctx,
            node_key: "missing-base",
            skill_filter: None,
            lens_slug: None,
        })
        .await
        .is_err()
    );
    let failed_parent = tmp.path().join("jobs/rev_1/missing-base");
    let remaining: Vec<_> = fs::read_dir(&failed_parent)
        .map(|rd| rd.flatten().collect())
        .unwrap_or_default();
    assert!(
        remaining.is_empty(),
        "failed delta setup leaked job directories: {remaining:?}"
    );
}

#[tokio::test]
async fn oversized_stdout_line_terminates_child_without_hanging() {
    let tmp = TempDir::new().unwrap();
    let script = write_exec_script(
        tmp.path(),
        "fake-reviewer",
        &format!(
            "#!/bin/sh\nhead -c {} /dev/zero | tr '\\0' 'a'\necho ''\nsleep 30\n",
            MAX_REVIEWER_JSONL_LINE_BYTES + 1024
        ),
    );
    let opts = ReviewerRunOptions {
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
async fn typed_worker_activities_cover_resume_fallback_plan_general_specialist_and_synthesis() {
    let tmp = TempDir::new().unwrap();
    let artifacts = ArtifactStore::in_memory();
    let ctx = seed_context_and_bundle(&artifacts).await;

    // Fails when invoked with `-r`, succeeds on fresh-session fallback.
    let resume_fallback_bin = write_exec_script(
        tmp.path(),
        "reviewer-fallback",
        "#!/bin/sh\nfor arg in \"$@\"; do if [ \"$arg\" = \"-r\" ]; then echo 'session not found' >&2; exit 1; fi; done\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"fresh-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"checked\",\"findings\":[{\"title\":\"Bug\",\"severity\":\"high\",\"file_path\":\"src/lib.rs\",\"side\":\"after\",\"start_line\":1,\"end_line\":1,\"body_md\":\"bad\"}]}}}'\n",
    );
    let plan_bad_bin = write_exec_script(
        tmp.path(),
        "plan-bad",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"plan-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"response\":\"not json\"}}'\n",
    );
    let review_ok_bin = write_exec_script(
        tmp.path(),
        "review-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"rev-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"clean\",\"findings\":[{\"title\":\"Check\",\"severity\":\"medium\",\"file_path\":\"src/lib.rs\",\"side\":\"after\",\"start_line\":1,\"end_line\":1,\"body_md\":\"note\"}]}}}'\n",
    );
    let synth_ok_bin = write_exec_script(
        tmp.path(),
        "synth-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"syn-s1\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"merged\",\"clusters\":[{\"canonical_finding_id\":10,\"duplicate_ids\":[11],\"found_by_nodes\":[\"correctness-security\",\"general\"]}],\"dismissals\":[]}}}'\n",
    );
    let synth_bad_id_bin = write_exec_script(
        tmp.path(),
        "synth-bad-id",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"syn-bad\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"bad\",\"clusters\":[{\"canonical_finding_id\":999,\"duplicate_ids\":[],\"found_by_nodes\":[]}],\"dismissals\":[]}}}'\n",
    );

    let make_state = |bin: std::path::PathBuf| WorkerState {
        artifacts: artifacts.clone(),
        skills_cache: SkillsBundleCache::new(tmp.path()),
        config: WorkerConfig {
            temporal_address: "127.0.0.1:7233".to_string(),
            temporal_namespace: "default".to_string(),
            task_queue: REVIEW_WORKER_QUEUE.to_string(),
            concurrency: 1,
            work_root: tmp.path().to_path_buf(),
            cli_bin: bin.display().to_string(),
            cli_mode: "plan".to_string(),
            cli_extra_args: Vec::new(),
            auth_rel_paths: Vec::new(),
            allow_sandbox_flag: None,
        },
        resolved_bin: bin,
    };

    let rt = TestActivityRuntime {
        attempt: 1,
        max_attempts: 2,
        deadline: Some(SystemTime::now() + Duration::from_secs(300)),
        cancel: CancellationToken::new(),
    };

    // Stale resume session falls back cleanly to a fresh session.
    let fallback_state = make_state(resume_fallback_bin);
    let gen_fallback = run_general_review(
        &fallback_state,
        rt.clone(),
        GeneralReviewInput {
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
    } = gen_fallback
    else {
        panic!("expected general review Succeeded after fallback");
    };
    assert_eq!(step, ReviewStep::General);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].anchor_verified);
    assert_eq!(session_id, "fresh-s1");

    // Invalid planner JSON falls back to deterministic plan.
    let plan_state = make_state(plan_bad_bin);
    let plan_out = run_plan_review(
        &plan_state,
        rt.clone(),
        PlanReviewInput { ctx: ctx.clone() },
    )
    .await
    .unwrap();
    assert!(plan_out.used_fallback);
    assert!(!plan_out.steps.is_empty());

    // Specialist review succeeds with verified anchors.
    let review_state = make_state(review_ok_bin);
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

    // Zero findings skips synthesizer without running CLI.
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
        reviewer: "reviewer".to_string(),
        node_key: "correctness-security".to_string(),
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
    let synth_state = make_state(synth_ok_bin);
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
    let bad_synth_state = make_state(synth_bad_id_bin);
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
