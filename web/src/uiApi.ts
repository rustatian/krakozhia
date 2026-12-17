import { ApiError } from "./api";
import type {
  KBLearning,
  KBResource,
  KBSearchRequest,
  KBSearchResponse,
  SaveUIInstructionsResponse,
  SaveUILearningPayload,
  SaveUILearningResponse,
  UIDocumentResponse,
  UIInstructionsResponse,
  UIJobsResponse,
  UILearningMergeApplyPayload,
  UILearningMergeApplyResponse,
  UILearningMergeDraftResponse,
  UILearningsResponse,
  UINoteResponse,
  UIProjectDetailResponse,
  UIProjectsResponse,
  UIResourcesResponse,
} from "./uiTypes";

const UI_API_BASE = "/ui/api";

async function uiRequest<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`${UI_API_BASE}${path}`, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
  });
  const text = await res.text();
  if (!res.ok) {
    let message = `${res.status} ${res.statusText}`;
    try {
      const parsed = JSON.parse(text) as { error?: string };
      if (parsed.error) {
        message = parsed.error;
      }
    } catch {
      if (text.trim()) {
        message = text.trim();
      }
    }
    throw new ApiError(res.status, message);
  }
  return (text ? JSON.parse(text) : undefined) as T;
}

export function fetchProjects(query = ""): Promise<UIProjectsResponse> {
  const params = new URLSearchParams();
  if (query.trim()) {
    params.set("q", query.trim());
  }
  const qs = params.toString();
  return uiRequest<UIProjectsResponse>(`/projects${qs ? `?${qs}` : ""}`);
}

export function fetchProjectDetail(
  project: string,
  opts?: { docType?: string; jobStatus?: string; signal?: AbortSignal },
): Promise<UIProjectDetailResponse> {
  const params = new URLSearchParams();
  if (opts?.docType) {
    params.set("type", opts.docType);
  }
  if (opts?.jobStatus) {
    params.set("status", opts.jobStatus);
  }
  const qs = params.toString();
  return uiRequest<UIProjectDetailResponse>(
    `/projects/${encodeURIComponent(project)}${qs ? `?${qs}` : ""}`,
    { signal: opts?.signal },
  );
}

export function fetchDocument(id: string, revision = 0): Promise<UIDocumentResponse> {
  const params = new URLSearchParams({ id });
  if (revision > 0) {
    params.set("revision", String(revision));
  }
  return uiRequest<UIDocumentResponse>(`/document?${params.toString()}`);
}

export function fetchNote(id: string): Promise<UINoteResponse> {
  const params = new URLSearchParams({ id });
  return uiRequest<UINoteResponse>(`/note?${params.toString()}`);
}

export function fetchJobs(opts?: {
  status?: string;
  project?: string;
  signal?: AbortSignal;
}): Promise<UIJobsResponse> {
  const params = new URLSearchParams();
  if (opts?.status) {
    params.set("status", opts.status);
  }
  if (opts?.project) {
    params.set("project", opts.project);
  }
  const qs = params.toString();
  return uiRequest<UIJobsResponse>(`/jobs${qs ? `?${qs}` : ""}`, { signal: opts?.signal });
}

export function fetchInstructions(revision = 0): Promise<UIInstructionsResponse> {
  const qs = revision > 0 ? `?revision=${revision}` : "";
  return uiRequest<UIInstructionsResponse>(`/instructions${qs}`);
}

export function saveUIInstructions(contentMD: string): Promise<SaveUIInstructionsResponse> {
  return uiRequest<SaveUIInstructionsResponse>("/instructions", {
    method: "POST",
    body: JSON.stringify({ content_md: contentMD, source_agent: "webui" }),
  });
}

export function searchKnowledgeUI(
  payload: KBSearchRequest,
  signal?: AbortSignal,
): Promise<KBSearchResponse> {
  return uiRequest<KBSearchResponse>("/search", {
    method: "POST",
    body: JSON.stringify(payload),
    signal,
  });
}

export function fetchLearnings(opts?: {
  status?: string;
  project?: string;
  language?: string;
  category?: string;
  query?: string;
  signal?: AbortSignal;
}): Promise<UILearningsResponse> {
  const params = new URLSearchParams();
  if (opts?.status) {
    params.set("status", opts.status);
  }
  if (opts?.project) {
    params.set("project", opts.project);
  }
  if (opts?.language) {
    params.set("language", opts.language);
  }
  if (opts?.category) {
    params.set("category", opts.category);
  }
  if (opts?.query) {
    params.set("q", opts.query);
  }
  const qs = params.toString();
  return uiRequest<UILearningsResponse>(`/learnings${qs ? `?${qs}` : ""}`, {
    signal: opts?.signal,
  });
}

export function updateUILearningStatus(
  id: string,
  status: "active" | "archived" | "rejected",
): Promise<KBLearning> {
  return uiRequest<KBLearning>("/learnings/status", {
    method: "POST",
    body: JSON.stringify({ id, status }),
  });
}

export function updateUILearningProject(id: string, project: string): Promise<KBLearning> {
  return uiRequest<KBLearning>("/learnings/project", {
    method: "POST",
    body: JSON.stringify({ id, project }),
  });
}

export function updateUILearningLanguages(
  id: string,
  languages: string[],
): Promise<KBLearning> {
  return uiRequest<KBLearning>("/learnings/languages", {
    method: "POST",
    body: JSON.stringify({ id, languages }),
  });
}

export function draftUILearningMerge(
  ids: string[],
  instructions = "",
  signal?: AbortSignal,
): Promise<UILearningMergeDraftResponse> {
  return uiRequest<UILearningMergeDraftResponse>("/learnings/merge/draft", {
    method: "POST",
    body: JSON.stringify({ ids, instructions }),
    signal,
  });
}

export function applyUILearningMerge(
  payload: UILearningMergeApplyPayload,
): Promise<UILearningMergeApplyResponse> {
  return uiRequest<UILearningMergeApplyResponse>("/learnings/merge/apply", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function saveUILearning(
  payload: SaveUILearningPayload,
): Promise<SaveUILearningResponse> {
  return uiRequest<SaveUILearningResponse>("/learnings", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function deleteUILearning(id: string): Promise<{ deleted: string }> {
  return uiRequest<{ deleted: string }>(`/learnings/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export function fetchResources(opts?: {
  project?: string;
  language?: string;
  topic?: string;
  query?: string;
  signal?: AbortSignal;
}): Promise<UIResourcesResponse> {
  const params = new URLSearchParams();
  if (opts?.project) {
    params.set("project", opts.project);
  }
  if (opts?.language) {
    params.set("language", opts.language);
  }
  if (opts?.topic) {
    params.set("topic", opts.topic);
  }
  if (opts?.query) {
    params.set("q", opts.query);
  }
  const qs = params.toString();
  return uiRequest<UIResourcesResponse>(`/resources${qs ? `?${qs}` : ""}`, {
    signal: opts?.signal,
  });
}

export function saveUIResource(payload: {
  id?: string;
  project: string;
  languages: string[];
  topics: string[];
  title: string;
  url: string;
  when_to_read: string;
  notes: string;
}): Promise<KBResource> {
  return uiRequest<KBResource>("/resources", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function deleteUIResource(id: string): Promise<{ deleted: string }> {
  return uiRequest<{ deleted: string }>(`/resources/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}
