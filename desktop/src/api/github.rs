use crate::pb;

use super::client::{
    DEFAULT_INITIAL_BACKOFF, GrpcClient, RpcCall, STREAM_HEALTHY_RESET_AFTER, StreamFrame,
    StreamSubscription, github_client, rpc_request,
};
use super::error::ApiError;
use super::knowledge::{GitHubItemRecord, GitHubRepoItem};
use super::reviews::{proto_enum, ts_seconds};

const MAX_LIST_GITHUB_ITEMS_LIMIT: i32 = 200;

/// Event category emitted by `GitHubService.WatchGitHubEvents`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GitHubEventKind {
    #[default]
    Unspecified,
    Connected,
    RepoUpdated,
    ItemUpdated,
    ItemDeleted,
    CommentUpdated,
    CommentDeleted,
    ChecksUpdated,
    Reconciled,
    ResyncRequired,
}

impl From<pb::GitHubEventKind> for GitHubEventKind {
    fn from(kind: pb::GitHubEventKind) -> Self {
        match kind {
            pb::GitHubEventKind::Unspecified => Self::Unspecified,
            pb::GitHubEventKind::Connected => Self::Connected,
            pb::GitHubEventKind::RepoUpdated => Self::RepoUpdated,
            pb::GitHubEventKind::ItemUpdated => Self::ItemUpdated,
            pb::GitHubEventKind::ItemDeleted => Self::ItemDeleted,
            pb::GitHubEventKind::CommentUpdated => Self::CommentUpdated,
            pb::GitHubEventKind::CommentDeleted => Self::CommentDeleted,
            pb::GitHubEventKind::ChecksUpdated => Self::ChecksUpdated,
            pb::GitHubEventKind::Reconciled => Self::Reconciled,
            pb::GitHubEventKind::ResyncRequired => Self::ResyncRequired,
        }
    }
}

/// Synced GitHub issue, PR, review, or discussion comment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubCommentRecord {
    pub id: String,
    pub item_id: String,
    pub repo_full_name: String,
    pub comment_kind: String,
    pub github_id: i64,
    pub thread_id: String,
    pub in_reply_to_id: Option<i64>,
    pub author_login: String,
    pub author_association: String,
    pub body: String,
    pub review_state: String,
    pub path: String,
    pub line: Option<i32>,
    pub side: String,
    pub diff_hunk: String,
    pub commit_sha: String,
    pub is_resolved: bool,
    pub url: String,
    pub github_created_at: Option<i64>,
    pub github_updated_at: Option<i64>,
}

impl From<pb::GitHubComment> for GitHubCommentRecord {
    fn from(c: pb::GitHubComment) -> Self {
        Self {
            id: c.id,
            item_id: c.item_id,
            repo_full_name: c.repo_full_name,
            comment_kind: c.comment_kind,
            github_id: c.github_id,
            thread_id: c.thread_id,
            in_reply_to_id: c.in_reply_to_id,
            author_login: c.author_login,
            author_association: c.author_association,
            body: c.body,
            review_state: c.review_state,
            path: c.path,
            line: c.line,
            side: c.side,
            diff_hunk: c.diff_hunk,
            commit_sha: c.commit_sha,
            is_resolved: c.is_resolved,
            url: c.url,
            github_created_at: ts_seconds(c.github_created_at),
            github_updated_at: ts_seconds(c.github_updated_at),
        }
    }
}

/// Synced GitHub check run or commit status attached to a `head_sha`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubCheckRunRecord {
    pub id: String,
    pub repo_full_name: String,
    pub head_sha: String,
    pub source_kind: String,
    pub name: String,
    pub app_name: String,
    pub status: String,
    pub conclusion: String,
    pub details_url: String,
    pub summary: String,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl From<pb::GitHubCheckRun> for GitHubCheckRunRecord {
    fn from(r: pb::GitHubCheckRun) -> Self {
        Self {
            id: r.id,
            repo_full_name: r.repo_full_name,
            head_sha: r.head_sha,
            source_kind: r.source_kind,
            name: r.name,
            app_name: r.app_name,
            status: r.status,
            conclusion: r.conclusion,
            details_url: r.details_url,
            summary: r.summary,
            started_at: ts_seconds(r.started_at),
            completed_at: ts_seconds(r.completed_at),
            updated_at: ts_seconds(r.updated_at),
        }
    }
}

/// Full hydrated payload returned by `GitHubService.GetGitHubItem`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubItemDetailData {
    pub item: GitHubItemRecord,
    pub repo: Option<GitHubRepoItem>,
    pub comments: Vec<GitHubCommentRecord>,
    pub check_runs: Vec<GitHubCheckRunRecord>,
}

impl TryFrom<pb::GetGitHubItemResponse> for GitHubItemDetailData {
    type Error = ApiError;

    fn try_from(resp: pb::GetGitHubItemResponse) -> Result<Self, Self::Error> {
        let item = resp
            .item
            .map(GitHubItemRecord::from)
            .ok_or_else(|| ApiError::Transport("missing github item in response".to_string()))?;
        Ok(Self {
            item,
            repo: resp.repo.map(GitHubRepoItem::from),
            comments: resp.comments.into_iter().map(Into::into).collect(),
            check_runs: resp.check_runs.into_iter().map(Into::into).collect(),
        })
    }
}

/// One paginated page returned by `GitHubService.ListGitHubItems`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubItemsPage {
    pub items: Vec<GitHubItemRecord>,
    pub next_cursor: String,
}

impl From<pb::ListGitHubItemsResponse> for GitHubItemsPage {
    fn from(resp: pb::ListGitHubItemsResponse) -> Self {
        Self {
            items: resp.items.into_iter().map(Into::into).collect(),
            next_cursor: resp.next_cursor,
        }
    }
}

/// Live invalidation metadata event delivered by `GitHubService.WatchGitHubEvents`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubEventRecord {
    pub seq: u64,
    pub kind: GitHubEventKind,
    pub action: String,
    pub project: String,
    pub owner: String,
    pub repo_full_name: String,
    pub item_id: String,
    pub target_id: String,
    pub deleted: bool,
    pub occurred_at: Option<i64>,
}

impl From<pb::GitHubEvent> for GitHubEventRecord {
    fn from(ev: pb::GitHubEvent) -> Self {
        let kind: pb::GitHubEventKind = proto_enum(ev.kind);
        Self {
            seq: ev.seq,
            kind: kind.into(),
            action: ev.action,
            project: ev.project,
            owner: ev.owner,
            repo_full_name: ev.repo_full_name,
            item_id: ev.item_id,
            target_id: ev.target_id,
            deleted: ev.deleted,
            occurred_at: ts_seconds(ev.occurred_at),
        }
    }
}

/// Filter parameters for `GitHubService.ListGitHubRepos` and `ListGitHubItems`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubListFilter {
    pub owner: String,
    pub repo_full_name: String,
    pub project: String,
    pub kind: String,
    pub state: String,
    pub query: String,
    pub include_archived: bool,
    pub limit: i32,
    pub cursor: String,
}

/// Scope filter for `GitHubService.WatchGitHubEvents`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitHubWatchFilter {
    pub owner: String,
    pub repo_full_name: String,
    pub item_id: String,
}

/// Summary returned by `KnowledgeService.SyncGitHub`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncGitHubResult {
    pub owners: i32,
    pub repos_scanned: i32,
    pub items_upserted: i32,
    pub items_changed: i32,
    pub errors: Vec<String>,
}

impl From<pb::SyncGitHubResponse> for SyncGitHubResult {
    fn from(resp: pb::SyncGitHubResponse) -> Self {
        Self {
            owners: resp.owners,
            repos_scanned: resp.repos_scanned,
            items_upserted: resp.items_upserted,
            items_changed: resp.items_changed,
            errors: resp.errors,
        }
    }
}

/// Owns a `WatchGitHubEvents` stream task and aborts it on drop.
pub type GitHubEventSubscription = StreamSubscription<GitHubEventRecord>;

impl GrpcClient {
    /// Triggers a manual GitHub synchronization via `KnowledgeService.SyncGitHub`.
    pub fn sync_github(&self) -> RpcCall<SyncGitHubResult> {
        self.spawn_unary(move |conn| async move {
            let mut client = super::client::knowledge_client(&conn);
            let resp = client
                .sync_git_hub(rpc_request(pb::SyncGitHubRequest {}))
                .await?
                .into_inner();
            Ok(SyncGitHubResult::from(resp))
        })
    }

    /// Lists synced GitHub repositories via `GitHubService.ListGitHubRepos`.
    pub fn list_github_repos(&self, filter: GitHubListFilter) -> RpcCall<Vec<GitHubRepoItem>> {
        self.spawn_unary(move |conn| async move {
            let mut client = github_client(&conn);
            let resp = client
                .list_git_hub_repos(rpc_request(pb::ListGitHubReposRequest {
                    owner: filter.owner,
                    project: filter.project,
                    include_archived: filter.include_archived,
                    query: filter.query,
                }))
                .await?
                .into_inner();
            Ok(resp.repos.into_iter().map(Into::into).collect())
        })
    }

    /// Lists synced GitHub pull requests, issues, and discussions via `GitHubService.ListGitHubItems`.
    pub fn list_github_items(&self, filter: GitHubListFilter) -> RpcCall<GitHubItemsPage> {
        self.spawn_unary(move |conn| async move {
            let mut client = github_client(&conn);
            let limit = if filter.limit <= 0 {
                0
            } else {
                filter.limit.min(MAX_LIST_GITHUB_ITEMS_LIMIT)
            };
            let resp = client
                .list_git_hub_items(rpc_request(pb::ListGitHubItemsRequest {
                    owner: filter.owner,
                    repo_full_name: filter.repo_full_name,
                    project: filter.project,
                    kind: filter.kind,
                    state: filter.state,
                    query: filter.query,
                    limit,
                    cursor: filter.cursor,
                }))
                .await?
                .into_inner();
            Ok(GitHubItemsPage::from(resp))
        })
    }

    /// Fetches one synced GitHub item with repository metadata, comments, and check runs.
    pub fn get_github_item(&self, id: String) -> RpcCall<GitHubItemDetailData> {
        self.spawn_unary(move |conn| async move {
            let mut client = github_client(&conn);
            let resp = client
                .get_git_hub_item(rpc_request(pb::GetGitHubItemRequest { id }))
                .await?
                .into_inner();
            GitHubItemDetailData::try_from(resp)
        })
    }

    /// Subscribes to `GitHubService.WatchGitHubEvents` with reconnect backoff.
    pub fn watch_github_events(&self, filter: GitHubWatchFilter) -> GitHubEventSubscription {
        self.spawn_watch_stream(
            64,
            DEFAULT_INITIAL_BACKOFF,
            STREAM_HEALTHY_RESET_AFTER,
            "github event stream closed",
            move |conn| {
                let req_filter = filter.clone();
                async move {
                    let mut client = github_client(&conn);
                    let req = tonic::Request::new(pb::WatchGitHubEventsRequest {
                        owner: req_filter.owner,
                        repo_full_name: req_filter.repo_full_name,
                        item_id: req_filter.item_id,
                    });
                    Ok(client.watch_git_hub_events(req).await?.into_inner())
                }
            },
            |resp: pb::WatchGitHubEventsResponse| match resp.event {
                Some(ev) => StreamFrame::Item(GitHubEventRecord::from(ev)),
                None => StreamFrame::Skip,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::api::{ConnectionConfig, StreamEvent};
    use crate::test_support::{MockGrpcServer, MockServerConfig, TEST_BEARER_TOKEN};

    #[test]
    fn github_event_and_detail_mapping() {
        let ev = GitHubEventRecord::from(pb::GitHubEvent {
            seq: 42,
            kind: pb::GitHubEventKind::ResyncRequired as i32,
            action: "overflow".to_string(),
            project: "krakozhia".to_string(),
            owner: "rustatian".to_string(),
            repo_full_name: "rustatian/krakozhia".to_string(),
            item_id: "rustatian/krakozhia#pr:7".to_string(),
            target_id: "chk_1".to_string(),
            deleted: false,
            occurred_at: Some(prost_types::Timestamp {
                seconds: 1_760_000_000,
                nanos: 0,
            }),
        });
        assert_eq!(ev.kind, GitHubEventKind::ResyncRequired);
        assert_eq!(ev.occurred_at, Some(1_760_000_000));

        assert!(GitHubItemDetailData::try_from(pb::GetGitHubItemResponse::default()).is_err());
    }

    #[gpui::test]
    async fn github_client_rpcs_and_watch_stream(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let server = MockGrpcServer::start_with(MockServerConfig {
            github_repos: vec![pb::GitHubRepo {
                full_name: "rustatian/krakozhia".to_string(),
                owner: "rustatian".to_string(),
                name: "krakozhia".to_string(),
                project: "krakozhia".to_string(),
                default_branch: "main".to_string(),
                open_prs_count: 2,
                ..Default::default()
            }],
            github_items: vec![pb::GitHubItem {
                id: "rustatian/krakozhia#pr:10".to_string(),
                repo_full_name: "rustatian/krakozhia".to_string(),
                owner: "rustatian".to_string(),
                project: "krakozhia".to_string(),
                kind: "pr".to_string(),
                number: 10,
                state: "open".to_string(),
                title: "Add live GitHub views".to_string(),
                checks_state: "success".to_string(),
                checks_passed: 3,
                ..Default::default()
            }],
            ..Default::default()
        });
        let client = GrpcClient::new().expect("create GrpcClient");
        client
            .configure(&ConnectionConfig {
                grpc_url: server.grpc_url.clone(),
                token: TEST_BEARER_TOKEN.to_string(),
            })
            .expect("configure client");

        let repos_call = client.list_github_repos(GitHubListFilter::default());
        let repos = cx
            .spawn(async move |_| repos_call.recv().await)
            .await
            .expect("list repos");
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].default_branch, "main");
        assert_eq!(repos[0].open_prs_count, 2);

        let items_call = client.list_github_items(GitHubListFilter {
            limit: 50,
            ..Default::default()
        });
        let page = cx
            .spawn(async move |_| items_call.recv().await)
            .await
            .expect("list items");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].checks_passed, 3);

        let detail_call = client.get_github_item("rustatian/krakozhia#pr:10".to_string());
        let detail = cx
            .spawn(async move |_| detail_call.recv().await)
            .await
            .expect("get item");
        assert_eq!(detail.item.number, 10);
        assert_eq!(
            detail.repo.as_ref().map(|r| r.full_name.as_str()),
            Some("rustatian/krakozhia")
        );

        let sub = client.watch_github_events(GitHubWatchFilter {
            owner: "rustatian".to_string(),
            ..Default::default()
        });
        let rx = sub.receiver.clone();
        let events = cx
            .spawn(async move |_| {
                vec![
                    rx.recv().await.expect("connected"),
                    rx.recv().await.expect("connected event"),
                ]
            })
            .await;
        assert_eq!(events[0], StreamEvent::Connected);
        assert!(matches!(
            events[1],
            StreamEvent::Item(ref ev) if ev.kind == GitHubEventKind::Connected
        ));
        drop(sub);
    }
}
