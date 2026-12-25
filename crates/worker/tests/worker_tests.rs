//! Integration tests for worker CacheLease, oversized stdout killing, and unified executor.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, pack_review_snapshot_tar_zst, pack_skill_tar_zst,
};
use krakozhia_protocol::audit::ReviewAuditMode;
use krakozhia_protocol::review::{Review, ReviewDetail, ReviewFile, ReviewRevision};
use krakozhia_protocol::skill::{
    ReviewSkillFileDigest, ReviewSkillFilePayload, compute_skill_content_hash,
};
use krakozhia_protocol::temporal::{
    AuditManifest, AuditManifestSkill, PromptArchive, ReviewerAuditPayload, WorkerActivityOutcome,
};
use krakozhia_worker::activities::WorkerState;
use krakozhia_worker::activities::executor::{
    CliActivitySpec, EncodedNodeOutput, SkillSelection, execute_cli_activity,
    has_fresh_fallback_headroom,
};
use krakozhia_worker::cli::{MAX_REVIEWER_JSONL_LINE_BYTES, ReviewerRunOptions, run_reviewer_cli};
use krakozhia_worker::config::{ReviewerKind, WorkerConfig};
use krakozhia_worker::progress::{ActivityRuntime, ReviewerHeartbeat};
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
    let detail = ReviewDetail {
        url: String::new(),
        audit_workflow_url: String::new(),
        temporal_ui_url: String::new(),
        agent_online: false,
        review: Review {
            id: "rev_1".to_string(),
            project: "krakozhia".to_string(),
            title: "Worker test".to_string(),
            ..Review::default()
        },
        revisions: Vec::new(),
        revision: ReviewRevision {
            revision: 1,
            ..ReviewRevision::default()
        },
        files: vec![ReviewFile {
            path: "src/lib.rs".to_string(),
            after_content: "pub fn ok() {}\n".to_string(),
            ..ReviewFile::default()
        }],
        files_meta: Vec::new(),
        latest_audit: None,
    };
    let snap_key = ArtifactKey::revision_snapshot("rev_1", 1).unwrap();
    let snap_bytes = pack_review_snapshot_tar_zst(&detail, "", "", "").unwrap();
    artifacts.put_bytes(&snap_key, snap_bytes).await.unwrap();

    let mut skills = Vec::new();
    let skill_md = b"---\nname: sample\ndescription: sample skill\n---\nBody\n";
    let sha = hex::encode(Sha256::digest(skill_md));
    let skill_hash = compute_skill_content_hash(
        "",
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
    skills.push(AuditManifestSkill {
        name: "sample".to_string(),
        description: "sample skill".to_string(),
        content_hash: skill_hash,
        artifact_key: skill_key.to_string(),
        overlay_md: String::new(),
        path_patterns: Vec::new(),
        lenses: Vec::new(),
    });

    let manifest = AuditManifest {
        review_id: "rev_1".to_string(),
        audit_id: "aud_1".to_string(),
        title: "Worker test".to_string(),
        project: "krakozhia".to_string(),
        revision: 1,
        mode: ReviewAuditMode::Full,
        snapshot_key: snap_key.to_string(),
        skills,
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

    // Missing skill tarball is skipped gracefully.
    assert!(
        cache
            .lease_skill(&artifacts, &manifest.skills[0])
            .await
            .unwrap()
            .is_none()
    );

    drop(l1);
    assert!(cache.is_leased(l2.path()));
    let path = l2.path().to_path_buf();
    drop(l2);
    assert!(!cache.is_leased(&path));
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
async fn executor_uploads_artifacts_and_preserves_metadata_on_terminal_failure() {
    let tmp = TempDir::new().unwrap();
    let host_home = tmp.path().join("host");
    fs::create_dir_all(&host_home).unwrap();
    let artifacts = ArtifactStore::in_memory();
    let (_manifest, manifest_key) = seed_manifest(&artifacts, false).await;

    let ok_bin = write_exec_script(
        tmp.path(),
        "agy-ok",
        "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"init\",\"conversation_id\":\"sess-ok\"}'\nprintf '%s\\n' '{\"type\":\"result\",\"result\":{\"structured_output\":{\"summary_md\":\"clean\",\"findings\":[]}}}'\n",
    );
    let state = WorkerState {
        artifacts: artifacts.clone(),
        cache: LocalCache::new(tmp.path()),
        progress_client: None,
        config: WorkerConfig {
            temporal_address: "127.0.0.1:7233".to_string(),
            temporal_namespace: "default".to_string(),
            server_url: String::new(),
            reviewer_queue_prefix: "krakozhia-review".to_string(),
            reviewers: vec![ReviewerKind::Agy],
            work_root: tmp.path().to_path_buf(),
            agy_cmd: "agy".to_string(),
            agy_mode: "plan".to_string(),
            codex_cmd: "codex".to_string(),
            agy_concurrency: 1,
            codex_concurrency: 1,
            agy_allow_auto_agent_mode_without_sandbox: None,
        },
        resolved_bins: Arc::new(HashMap::from([(ReviewerKind::Agy, ok_bin)])),
        shutdown: CancellationToken::new(),
    };

    let rt_ok = TestActivityRuntime {
        attempt: 1,
        max_attempts: 3,
        deadline: Some(SystemTime::now() + Duration::from_secs(300)),
        cancel: CancellationToken::new(),
    };
    let outcome = execute_cli_activity(
        &state,
        rt_ok,
        CliActivitySpec {
            audit_id: "aud_1",
            node_key: "agy:general",
            kind: ReviewerKind::Agy,
            manifest_key: manifest_key.as_str(),
            model: "test-model",
            reasoning_effort: "",
            codex_profile: "",
            enable_subagents: false,
            prior_session_id: "",
            schema_json: "{}",
            schema_filename: "schema.json",
            initial_stage: "start",
            default_max_attempts: 3,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            extra_file: None,
            skill_selection: SkillSelection::All,
            host_home_override: Some(host_home.clone()),
        },
        |_m, _p, _ws| "prompt body".to_string(),
        |raw| {
            let p: ReviewerAuditPayload = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            serde_json::to_vec(&p)
                .map(|json_bytes| EncodedNodeOutput { json_bytes })
                .map_err(|e| e.to_string())
        },
    )
    .await
    .unwrap();
    let WorkerActivityOutcome::Succeeded {
        output_key,
        prompt_key,
        session_id,
    } = outcome
    else {
        panic!("expected Succeeded");
    };
    assert_eq!(session_id, "sess-ok");
    let archived: PromptArchive = artifacts
        .get_json_zst(&ArtifactKey::parse(&prompt_key).unwrap())
        .await
        .unwrap();
    assert_eq!(archived.prompt_md, "prompt body");
    let payload: ReviewerAuditPayload = artifacts
        .get_json(&ArtifactKey::parse(&output_key).unwrap())
        .await
        .unwrap();
    assert_eq!(payload.summary_md, "clean");

    // Verify deadline guard blocks fresh-session fallback when <= 120s remain.
    assert!(!has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(60)
    )));
    assert!(has_fresh_fallback_headroom(Some(
        SystemTime::now() + Duration::from_secs(180)
    )));

    // Final attempt failure with tight deadline returns TerminalFailure without retry fallback.
    let counter_file = tmp.path().join("invocations");
    let fail_bin = write_exec_script(
        tmp.path(),
        "agy-fail",
        &format!(
            "#!/bin/sh\necho x >> {}\nprintf '%s\\n' '{{\"type\":\"init\",\"conversation_id\":\"sess-part\"}}'\necho 'transient boom' >&2\nexit 1\n",
            counter_file.display()
        ),
    );
    let fail_state = WorkerState {
        resolved_bins: Arc::new(HashMap::from([(ReviewerKind::Agy, fail_bin)])),
        ..state
    };
    let rt_final = TestActivityRuntime {
        attempt: 3,
        max_attempts: 3,
        deadline: Some(SystemTime::now() + Duration::from_secs(60)),
        cancel: CancellationToken::new(),
    };
    let fail_out = execute_cli_activity(
        &fail_state,
        rt_final,
        CliActivitySpec {
            audit_id: "aud_1",
            node_key: "agy:general",
            kind: ReviewerKind::Agy,
            manifest_key: manifest_key.as_str(),
            model: "test-model",
            reasoning_effort: "",
            codex_profile: "",
            enable_subagents: false,
            prior_session_id: "sess-old",
            schema_json: "{}",
            schema_filename: "schema.json",
            initial_stage: "start",
            default_max_attempts: 3,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            extra_file: None,
            skill_selection: SkillSelection::All,
            host_home_override: Some(host_home),
        },
        |_m, _p, _ws| "prompt fail".to_string(),
        |raw| {
            Ok(EncodedNodeOutput {
                json_bytes: raw.as_bytes().to_vec(),
            })
        },
    )
    .await
    .unwrap();
    let WorkerActivityOutcome::TerminalFailure {
        error,
        prompt_key,
        session_id,
    } = fail_out
    else {
        panic!("expected TerminalFailure");
    };
    assert!(error.contains("transient boom"));
    assert_eq!(session_id, "sess-part");
    assert!(!prompt_key.is_empty());
    // Exactly one CLI invocation because remaining deadline <= 120s blocked fallback.
    assert_eq!(
        fs::read_to_string(&counter_file).unwrap().lines().count(),
        1
    );
}
