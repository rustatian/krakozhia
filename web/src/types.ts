export interface Review {
  id: string;
  project: string;
  repo_full_name?: string;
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
  guidance_from_revision?: number;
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

export interface SyncReviewResponse {
  review_id: string;
  revision: number;
  head_sha: string;
  base_sha: string;
  status: Review["status"];
  synced: boolean;
  up_to_date: boolean;
  commit_count: number;
  message: string;
  url: string;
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

export type TutorialStatus = "requested" | "generating" | "ready" | "failed" | "cancelled";

export type TutorialNoteCategory = "why" | "invariant" | "gotcha" | "skip_risk";

export type TutorialCalloutKind = "breaks_if_skipped" | "invariant" | "gotcha" | "tip";

export type WorkerPresenceStatus = "online" | "replying" | "offline";

export interface TutorialScopeItem {
  title: string;
  summary: string;
  files?: string[];
}

export interface TutorialOmittedItem {
  title: string;
  reason: string;
  review_file_path?: string;
  review_start_line?: number;
  review_end_line?: number;
  snippet?: string;
}

export interface TutorialScope {
  included?: TutorialScopeItem[];
  omitted?: TutorialOmittedItem[];
}

export interface TutorialSourceLink {
  title: string;
  url: string;
  note?: string;
}

export interface TutorialSourceGroup {
  group: string;
  links: TutorialSourceLink[];
}

export interface TutorialComparisonCard {
  title: string;
  tone?: ReviewDiagramTone;
  summary: string;
  points?: string[];
}

export interface TutorialExplorerItem {
  id: string;
  label: string;
  meta?: string;
  tone?: ReviewDiagramTone;
  detail_md: string;
  steps?: string[];
}

export interface TutorialExplorer {
  mode: "layout" | "matrix" | "presets";
  prompt?: string;
  items: TutorialExplorerItem[];
}

export interface TutorialVisual {
  kind: "diagram" | "comparison" | "explorer";
  title?: string;
  subtitle?: string;
  diagram?: ReviewDiagram;
  cards?: TutorialComparisonCard[];
  explorer?: TutorialExplorer;
}

export interface TutorialCallout {
  kind: TutorialCalloutKind;
  title: string;
  body_md: string;
}

export interface TutorialSection {
  id: string;
  title: string;
  file_path?: string;
  start_line?: number;
  end_line?: number;
  intro_md?: string;
  after_md?: string;
  hint_md?: string;
  command?: string;
  callouts?: TutorialCallout[];
}

export interface TutorialCheck {
  command: string;
  passed: boolean;
  output_excerpt?: string;
}

export interface Tutorial {
  id: string;
  review_id?: string;
  project: string;
  title: string;
  subtitle?: string;
  language?: string;
  focus_prompt?: string;
  status: TutorialStatus;
  status_message?: string;
  error_message?: string;
  overview_md?: string;
  scope?: TutorialScope;
  diagram?: ReviewDiagram;
  sources?: TutorialSourceGroup[];
  source_agent?: string;
  source_conversation_id?: string;
  worker_id?: string;
  heartbeat_at?: string;
  created_at: string;
  updated_at: string;
}

export interface TutorialSummaryResponse extends Tutorial {
  url: string;
  step_count: number;
  completed_step_count: number;
  open_comment_count: number;
}

export interface TutorialStep {
  id: number;
  tutorial_id: string;
  step_index: number;
  title: string;
  summary_md?: string;
  commit_sha?: string;
  completed: boolean;
  visuals?: TutorialVisual[];
  sections?: TutorialSection[];
  checks?: TutorialCheck[];
  created_at: string;
}

export interface TutorialFile {
  id: number;
  tutorial_id: string;
  step_index: number;
  path: string;
  change_type: "added" | "modified" | "deleted" | "renamed";
  language?: string;
  added_lines: number;
  deleted_lines: number;
  before_content: string;
  after_content: string;
  unified_diff: string;
}

export interface TutorialNote {
  id: number;
  tutorial_id: string;
  step_index: number;
  file_path: string;
  start_line: number;
  end_line: number;
  order_index: number;
  category: TutorialNoteCategory;
  body_md: string;
  references?: ReviewCodeReference[];
  created_at: string;
}

export interface TutorialComment {
  id: number;
  tutorial_id: string;
  step_index: number;
  parent_id?: number;
  file_path?: string;
  side: "file" | "before" | "after" | "general";
  start_line?: number;
  end_line?: number;
  code_snippet?: string;
  author: "human" | "agent";
  body: string;
  status: "open" | "addressed" | "resolved";
  references?: ReviewCodeReference[];
  created_at: string;
  updated_at: string;
}

export interface TutorialCommentThread {
  root: TutorialComment;
  replies: TutorialComment[];
}

export interface TutorialDetailResponse {
  url: string;
  tutorial: Tutorial;
  steps: TutorialStep[];
  files: TutorialFile[];
  notes: TutorialNote[];
  comments: TutorialCommentThread[];
}

export interface TutorialStreamEvent {
  event:
    | "presence"
    | "tutorial.requested"
    | "tutorial.status"
    | "tutorial.cancelled"
    | "tutorial.deleted"
    | "step.completed"
    | "tutorial.comment.created"
    | "comment.replied"
    | "comment.status";
  tutorial_id: string;
  review_id?: string;
  project?: string;
  status?: TutorialStatus | string;
  status_message?: string;
  error_message?: string;
  step_index?: number;
  completed?: boolean;
  comment?: TutorialComment;
  worker_status?: WorkerPresenceStatus;
  workers?: number;
  replying_comment_id?: number;
  next_after_comment?: number;
}
