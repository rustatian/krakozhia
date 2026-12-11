export interface Review {
  id: string;
  project: string;
  title: string;
  branch: string;
  base_ref: string;
  base_sha: string;
  status: "draft" | "open" | "changes_requested" | "approved" | "archived";
  current_revision: number;
  created_at: string;
  updated_at: string;
}

export interface ReviewSummaryResponse extends Review {
  url: string;
  file_count: number;
  added_lines: number;
  deleted_lines: number;
  open_comment_count: number;
  latest_revision_status: "draft" | "ready";
}

export interface ReviewRevisionInfo {
  revision: number;
  head_sha: string;
  step_summary_md?: string;
  status: "draft" | "ready";
  source_agent?: string;
  created_at: string;
}

export interface ReviewTestEntry {
  command: string;
  scope?: string;
  passed: boolean;
  summary?: string;
}

export type ReviewDiagramTone = "neutral" | "blue" | "green" | "amber" | "red" | "purple";

export type ReviewDiagramRole =
  | "default"
  | "entry"
  | "guard"
  | "io"
  | "warn"
  | "error"
  | "shutdown";

export interface ReviewDiagramGroup {
  id: string;
  title: string;
  tone?: ReviewDiagramTone;
}

export interface ReviewDiagramNode {
  id: string;
  group?: string;
  label: string;
  detail?: string;
  role?: ReviewDiagramRole;
  references?: ReviewCodeReference[];
}

export interface ReviewDiagramEdge {
  from: string;
  to: string;
  label?: string;
  style?: "solid" | "dashed";
}

export interface ReviewDiagram {
  title?: string;
  subtitle?: string;
  direction?: "lr" | "tb";
  groups?: ReviewDiagramGroup[];
  nodes: ReviewDiagramNode[];
  edges?: ReviewDiagramEdge[];
}

export interface ReviewRevision {
  review_id: string;
  revision: number;
  head_sha: string;
  summary_md: string;
  step_summary_md?: string;
  tests: ReviewTestEntry[];
  reading_order: string[];
  diagram?: ReviewDiagram;
  diagram_mermaid?: string;
  status: "draft" | "ready";
  source_agent?: string;
  created_at: string;
}

export type FileChangeType = "added" | "modified" | "deleted" | "renamed" | "context";

export interface ReviewFile {
  id: number;
  review_id: string;
  revision: number;
  path: string;
  old_path?: string;
  change_type: FileChangeType;
  language?: string;
  added_lines: number;
  deleted_lines: number;
  before_content: string;
  after_content: string;
  before_sha?: string;
  after_sha?: string;
  unified_diff: string;
  omitted_reason?: string;
  viewed: boolean;
}

export interface ReviewWhyNote {
  id: number;
  review_id: string;
  revision: number;
  file_path: string;
  side: "after" | "before" | "file";
  start_line: number;
  end_line: number;
  order_index: number;
  category?: string;
  body_md: string;
  references?: ReviewCodeReference[];
  created_at: string;
}

export interface ReviewCodeReference {
  file_path: string;
  symbol?: string;
  start_line?: number;
  end_line?: number;
  snippet: string;
}

export interface ReviewComment {
  id: number;
  review_id: string;
  revision: number;
  parent_id?: number;
  file_path?: string;
  side: "after" | "before" | "general";
  start_line: number;
  end_line: number;
  code_snippet?: string;
  author: "human" | "agent";
  body: string;
  status: "open" | "addressed" | "resolved";
  references?: ReviewCodeReference[];
  created_at: string;
  updated_at: string;
}

export interface ReviewCommentThread {
  root: ReviewComment;
  replies: ReviewComment[];
  nearby_why_notes: ReviewWhyNote[];
}

export interface ReviewDetailResponse {
  url: string;
  review: Review;
  revisions: ReviewRevisionInfo[];
  revision: ReviewRevision;
  files: ReviewFile[];
  why_notes: ReviewWhyNote[];
  comments: ReviewCommentThread[];
}

export type AgentPresenceStatus = "listening" | "replying" | "offline";

export interface ReviewStreamEvent {
  event:
    | "presence"
    | "comment.created"
    | "comment.replied"
    | "comment.status"
    | "file.viewed"
    | "review.status"
    | "revision.created"
    | "revision.ready"
    | "review.deleted"
    | "timeout";
  review_id: string;
  revision?: number;
  status?: string;
  comment?: ReviewComment;
  file_id?: number;
  viewed?: boolean;
  agent_status?: AgentPresenceStatus;
  watchers?: number;
  replying_comment_id?: number;
  next_after_comment?: number;
}
