import type { ReviewSummaryResponse, TutorialSummaryResponse } from "./types";

export interface UIStats {
  documents: number;
  chunks: number;
  notes: number;
  benchmarks: number;
  github_repos: number;
  github_items: number;
  learnings: number;
  candidate_learnings: number;
  resources: number;
  reviews: number;
  active_jobs: number;
  jobs_by_status: Record<string, number>;
}

export interface ProjectSummary {
  project: string;
  documents: number;
  notes: number;
  active_jobs: number;
  failed_jobs: number;
  has_brief: boolean;
  last_updated_at: string;
}

export interface UIProjectsResponse {
  query: string;
  stats: UIStats;
  total_projects: number;
  projects: ProjectSummary[];
}

export interface ProjectBrief {
  project: string;
  brief_md: string;
  source_hash: string;
  updated_at: string;
}

export interface KBDocument {
  id: string;
  project: string;
  name: string;
  doc_type: string;
  title: string;
  summary: string;
  tags: string[] | null;
  current_revision: number;
  revision: number;
  content_md: string;
  source_agent: string;
  created_at: string;
  updated_at: string;
}

export interface KBChunk {
  id: string;
  document_id: string;
  section_index: number;
  heading_path: string;
  content: string;
  context_prefix: string;
  updated_at: string;
}

export interface KBRecordLink {
  id: number;
  source_kind: string;
  source_id: string;
  target_kind: string;
  target_id: string;
  relation: string;
  source?: string;
  note: string;
  created_at: string;
}

export interface KBNote {
  id: string;
  project: string;
  note_type: string;
  name: string;
  description: string;
  summary: string;
  tags: string[] | null;
  content: string;
  content_hash: string;
  source_agent: string;
  updated_at: string;
}

export interface KBBenchmark {
  id: number;
  project: string;
  suite: string;
  metric: string;
  value: number;
  unit: string;
  baseline_id?: number | null;
  delta_pct?: number | null;
  git_commit: string;
  branch: string;
  environment: string;
  status: string;
  notes: string;
  document_id?: string | null;
  source_agent: string;
  recorded_at: string;
}

export interface KBGitHubRepo {
  full_name: string;
  owner: string;
  name: string;
  project: string;
  description: string;
  is_private: boolean;
  is_archived: boolean;
  updated_at: string;
}

export interface KBGitHubItem {
  id: string;
  repo_full_name: string;
  owner: string;
  project: string;
  kind: string;
  number: number;
  state: string;
  issue_type: string;
  title: string;
  milestone_title: string;
  sub_issues_total: number;
  sub_issues_completed: number;
  url: string;
  github_updated_at: string;
}

export interface KBEnrichmentJob {
  id: number;
  job_type: string;
  target_kind: string;
  target_id: string;
  project: string;
  status: string;
  attempts: number;
  last_error: string;
  created_at: string;
  updated_at: string;
}

export interface KBGlobalInstructions {
  revision: number;
  content_md: string;
  content_hash: string;
  source_agent: string;
  created_at: string;
}

export interface KBLearning {
  id: string;
  project: string;
  languages?: string[] | null;
  category: string;
  title: string;
  content: string;
  evidence?: string;
  status: string;
  source_agent: string;
  created_at: string;
  updated_at: string;
}

export interface SimilarLearningRef {
  id: string;
  project?: string;
  status: string;
  title: string;
  distance: number;
}

export interface LearningMergeDraft {
  id: string;
  project: string;
  languages: string[];
  category: string;
  title: string;
  content: string;
  evidence: string;
  status: "candidate" | "active";
}

export interface UILearningMergeDraftResponse {
  sources: KBLearning[];
  draft: LearningMergeDraft;
  warning?: string;
}

export interface UILearningMergeApplyPayload {
  source_ids: string[];
  id: string;
  project: string;
  languages: string[];
  category: string;
  title: string;
  content: string;
  status: "candidate" | "active";
}

export interface UILearningMergeApplyResponse {
  learning: KBLearning;
  deleted_ids: string[];
  warning?: string;
}

export interface KBResource {
  id: string;
  project: string;
  languages?: string[] | null;
  topics?: string[] | null;
  title: string;
  url: string;
  when_to_read: string;
  notes?: string;
  source_agent?: string;
  created_at: string;
  updated_at: string;
}

export interface UIProjectDetailResponse {
  project: string;
  requested_project: string;
  brief: ProjectBrief | null;
  documents: KBDocument[];
  doc_count: number;
  doc_type: string;
  doc_types: string[];
  notes: KBNote[];
  benchmarks: KBBenchmark[];
  resources: KBResource[];
  reviews: ReviewSummaryResponse[];
  tutorials: TutorialSummaryResponse[];
  github_repos: KBGitHubRepo[];
  github_items: KBGitHubItem[];
  jobs: KBEnrichmentJob[];
  job_status: string;
  job_counts: Record<string, number>;
  rendered_at: string;
}

export interface UIDocumentResponse {
  document: KBDocument;
  chunks: KBChunk[];
  links: KBRecordLink[];
}

export interface UINoteResponse {
  note: KBNote;
}

export interface UIJobsResponse {
  status: string;
  project: string;
  job_counts: Record<string, number>;
  jobs: KBEnrichmentJob[];
  rendered_at: string;
}

export interface UIInstructionsResponse {
  instructions: KBGlobalInstructions | null;
}

export interface UILearningsResponse {
  status: string;
  project: string;
  projects: string[];
  language: string;
  languages: string[];
  category: string;
  query: string;
  learnings: KBLearning[];
  overlaps: Record<string, SimilarLearningRef[]>;
}

export interface UIResourcesResponse {
  project: string;
  projects: string[];
  language: string;
  languages: string[];
  topic: string;
  topics: string[];
  query: string;
  resources: KBResource[];
}

export interface KBSearchRelatedRef {
  kind: string;
  id: string;
  title?: string;
  relation: string;
}

export interface KBSearchHit {
  kind: "doc" | "note" | "github" | "learning" | "resource" | string;
  id: string;
  document_id?: string;
  project: string;
  title: string;
  heading_path?: string;
  doc_type?: string;
  snippet: string;
  score: number;
  distance?: number;
  rerank_score?: number;
  url?: string;
  state?: string;
  updated_at?: string;
  superseded_by?: string;
  related?: KBSearchRelatedRef[];
}

export interface KBSearchRequest {
  query: string;
  project?: string;
  kind?: "" | "doc" | "note" | "github" | "learning" | "resource";
  limit?: number;
  rerank?: boolean;
}

export interface KBSearchResponse {
  hits: KBSearchHit[];
  embed_ms: number;
  query_ms: number;
  rerank_ms: number;
  degraded: boolean;
}

export interface SaveUIInstructionsResponse {
  revision: number;
  content_hash: string;
  unchanged: boolean;
}

export interface SaveUILearningPayload {
  id?: string;
  project?: string;
  languages?: string[];
  category: string;
  title: string;
  content: string;
  evidence?: string;
  status?: "candidate" | "active";
  create_only?: boolean;
}

export interface SaveUILearningResponse extends KBLearning {
  warning?: string;
}
