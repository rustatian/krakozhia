use std::collections::HashMap;

use crate::pb::{
    self, BuiltinInjectedSkill, EnrichmentJob, GetPromptsRequest, GetPromptsResponse, JobStatus,
    ListJobsRequest, ListJobsResponse, PromptTemplate, WatchJobsRequest, WatchJobsResponse,
};

use super::client::{
    DEFAULT_INITIAL_BACKOFF, GrpcClient, RpcCall, STREAM_HEALTHY_RESET_AFTER, StreamFrame,
    StreamSubscription, ops_client, rpc_request,
};
use super::reviews::{proto_enum, ts_seconds};

const DEFAULT_JOB_LIST_LIMIT: i32 = 100;
const DEFAULT_JOB_POLL_INTERVAL_SECS: i32 = 30;

/// Base reviewer prompt template returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptTemplateItem {
    pub id: String,
    pub title: String,
    pub description: String,
    pub body_md: String,
}

impl From<PromptTemplate> for PromptTemplateItem {
    fn from(t: PromptTemplate) -> Self {
        Self {
            id: t.id,
            title: t.title,
            description: t.description,
            body_md: t.body_md,
        }
    }
}

/// Bundled agent skill returned by `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuiltinSkillItem {
    pub name: String,
    pub description: String,
    pub content_md: String,
}

impl From<BuiltinInjectedSkill> for BuiltinSkillItem {
    fn from(s: BuiltinInjectedSkill) -> Self {
        Self {
            name: s.name,
            description: s.description,
            content_md: s.content_md,
        }
    }
}

/// Base audit prompt templates and bundled skills from `OpsService.GetPrompts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptsCatalog {
    pub templates: Vec<PromptTemplateItem>,
    pub skills: Vec<BuiltinSkillItem>,
}

impl From<GetPromptsResponse> for PromptsCatalog {
    fn from(resp: GetPromptsResponse) -> Self {
        Self {
            templates: resp.templates.into_iter().map(Into::into).collect(),
            skills: resp.skills.into_iter().map(Into::into).collect(),
        }
    }
}

/// Full background enrichment job record returned by `OpsService` and `KnowledgeService.GetProjectDetail`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnrichmentJobItem {
    pub id: i64,
    pub job_type: String,
    pub target_kind: String,
    pub target_id: String,
    pub project: String,
    pub status: JobStatus,
    pub attempts: i32,
    pub last_error: String,
    pub lease_owner: String,
    pub lease_expires_at: Option<i64>,
    pub created_at: Option<i64>,
    pub run_after: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<EnrichmentJob> for EnrichmentJobItem {
    fn from(job: EnrichmentJob) -> Self {
        Self {
            id: job.id,
            job_type: job.job_type,
            target_kind: job.target_kind,
            target_id: job.target_id,
            project: job.project,
            status: proto_enum(job.status),
            attempts: job.attempts,
            last_error: job.last_error,
            lease_owner: job.lease_owner,
            lease_expires_at: ts_seconds(job.lease_expires_at),
            created_at: ts_seconds(job.created_at),
            run_after: ts_seconds(job.run_after),
            updated_at: ts_seconds(job.updated_at),
        }
    }
}

/// Queue totals by canonical job status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobStatusCounts {
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

impl JobStatusCounts {
    /// Projects job status counts from the backend `counts_by_status` map.
    pub fn from_counts_map(counts: &HashMap<String, i64>) -> Self {
        Self {
            pending: *counts.get("pending").unwrap_or(&0),
            running: *counts.get("running").unwrap_or(&0),
            done: *counts.get("done").unwrap_or(&0),
            failed: *counts.get("failed").unwrap_or(&0),
        }
    }
}

/// Query filters passed to `OpsService.ListJobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListJobsFilter {
    pub project: String,
    pub status: JobStatus,
    pub limit: i32,
}

impl Default for ListJobsFilter {
    fn default() -> Self {
        Self {
            project: String::new(),
            status: JobStatus::Unspecified,
            limit: DEFAULT_JOB_LIST_LIMIT,
        }
    }
}

/// Unary jobs query result returned by `OpsService.ListJobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobsListPage {
    pub jobs: Vec<EnrichmentJobItem>,
    pub counts: JobStatusCounts,
}

impl From<ListJobsResponse> for JobsListPage {
    fn from(resp: ListJobsResponse) -> Self {
        Self {
            jobs: resp.jobs.into_iter().map(Into::into).collect(),
            counts: JobStatusCounts::from_counts_map(&resp.counts_by_status),
        }
    }
}

/// Filter parameters for `OpsService.WatchJobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchJobsFilter {
    pub project: String,
    pub status: JobStatus,
    pub limit: i32,
    pub poll_interval_seconds: i32,
}

impl Default for WatchJobsFilter {
    fn default() -> Self {
        Self {
            project: String::new(),
            status: JobStatus::Unspecified,
            limit: DEFAULT_JOB_LIST_LIMIT,
            poll_interval_seconds: DEFAULT_JOB_POLL_INTERVAL_SECS,
        }
    }
}

/// Full filtered jobs frame emitted by `OpsService.WatchJobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobsStreamSnapshot {
    pub jobs: Vec<EnrichmentJobItem>,
    pub counts: JobStatusCounts,
    pub sampled_at: Option<i64>,
}

impl From<WatchJobsResponse> for JobsStreamSnapshot {
    fn from(resp: WatchJobsResponse) -> Self {
        Self {
            jobs: resp.jobs.into_iter().map(Into::into).collect(),
            counts: JobStatusCounts::from_counts_map(&resp.counts_by_status),
            sampled_at: ts_seconds(resp.sampled_at),
        }
    }
}

/// Owns a filtered `OpsService.WatchJobs` stream task and aborts it on drop.
pub type JobsWatchSubscription = StreamSubscription<JobsStreamSnapshot>;

impl GrpcClient {
    /// Fetches base review audit prompt templates and bundled agent skills via `OpsService.GetPrompts`.
    pub fn get_prompts(&self) -> RpcCall<PromptsCatalog> {
        self.spawn_unary(|conn| async move {
            let mut client = ops_client(&conn);
            let resp = client
                .get_prompts(rpc_request(GetPromptsRequest {}))
                .await?
                .into_inner();
            Ok(PromptsCatalog::from(resp))
        })
    }

    /// Lists background enrichment jobs filtered by project and status via `OpsService.ListJobs`.
    pub fn list_jobs(&self, filter: ListJobsFilter) -> RpcCall<JobsListPage> {
        self.spawn_unary(move |conn| async move {
            let mut client = ops_client(&conn);
            let resp = client
                .list_jobs(rpc_request(ListJobsRequest {
                    project: filter.project,
                    status: filter.status as i32,
                    limit: filter.limit.clamp(1, 200),
                }))
                .await?
                .into_inner();
            Ok(JobsListPage::from(resp))
        })
    }

    /// Subscribes to filtered job updates over `OpsService.WatchJobs` with reconnect backoff.
    pub fn watch_jobs_filtered(&self, filter: WatchJobsFilter) -> JobsWatchSubscription {
        let _ = pb::JobStatus::Unspecified;
        self.spawn_watch_stream(
            32,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
            "job stream closed",
            move |conn| {
                let req_filter = filter.clone();
                async move {
                    let mut client = ops_client(&conn);
                    let req = tonic::Request::new(WatchJobsRequest {
                        project: req_filter.project,
                        status: req_filter.status as i32,
                        limit: req_filter.limit.clamp(1, 200),
                        poll_interval_seconds: req_filter.poll_interval_seconds.clamp(1, 60),
                    });
                    Ok(client.watch_jobs(req).await?.into_inner())
                }
            },
            |resp| StreamFrame::Item(JobsStreamSnapshot::from(resp)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_status_counts_and_snapshot_mapping_table() {
        struct CountCase {
            pairs: &'static [(&'static str, i64)],
            want: JobStatusCounts,
        }
        let cases = [
            CountCase {
                pairs: &[],
                want: JobStatusCounts::default(),
            },
            CountCase {
                pairs: &[("pending", 4), ("running", 2), ("done", 99), ("failed", 1)],
                want: JobStatusCounts {
                    pending: 4,
                    running: 2,
                    done: 99,
                    failed: 1,
                },
            },
            CountCase {
                pairs: &[("running", 3), ("unknown", 7)],
                want: JobStatusCounts {
                    pending: 0,
                    running: 3,
                    done: 0,
                    failed: 0,
                },
            },
        ];

        for case in cases {
            let map: HashMap<String, i64> = case
                .pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), *v))
                .collect();
            assert_eq!(JobStatusCounts::from_counts_map(&map), case.want);
        }

        let snap = JobsStreamSnapshot::from(WatchJobsResponse {
            jobs: vec![EnrichmentJob {
                id: 42,
                job_type: "embed_chunks".to_string(),
                target_kind: "doc".to_string(),
                target_id: "krakozhia/spec".to_string(),
                project: "krakozhia".to_string(),
                status: JobStatus::Failed as i32,
                attempts: 3,
                last_error: "timeout".to_string(),
                lease_owner: "worker-1".to_string(),
                created_at: Some(prost_types::Timestamp {
                    seconds: 100,
                    nanos: 0,
                }),
                updated_at: Some(prost_types::Timestamp {
                    seconds: 200,
                    nanos: 0,
                }),
                ..Default::default()
            }],
            counts_by_status: HashMap::from([("failed".to_string(), 1)]),
            sampled_at: Some(prost_types::Timestamp {
                seconds: 300,
                nanos: 0,
            }),
        });

        assert_eq!(snap.counts.failed, 1);
        assert_eq!(snap.sampled_at, Some(300));
        assert_eq!(snap.jobs.len(), 1);
        assert_eq!(snap.jobs[0].status, JobStatus::Failed);
        assert_eq!(snap.jobs[0].created_at, Some(100));
        assert_eq!(snap.jobs[0].updated_at, Some(200));
    }
}
