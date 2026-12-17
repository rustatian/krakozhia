import type {
  Review,
  ReviewAuditDetailResponse,
  ReviewAuditMode,
  ReviewComment,
  ReviewDetailResponse,
  ReviewFindingHumanDecision,
  ReviewSummaryResponse,
  SyncReviewResponse,
  Tutorial,
  TutorialComment,
  TutorialDetailResponse,
  TutorialStep,
  TutorialSummaryResponse,
} from "./types";

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
  }
}

async function requestJSON<T>(url: string, init?: RequestInit): Promise<T> {
  const resp = await fetch(url, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...init?.headers,
    },
  });

  if (!resp.ok) {
    let msg = `Request failed (${resp.status})`;
    try {
      const payload = (await resp.json()) as { error?: string };
      if (payload.error) {
        msg = payload.error;
      }
    } catch {
      // Preserve generic HTTP error when body is not JSON.
    }
    throw new ApiError(resp.status, msg);
  }
  return (await resp.json()) as T;
}

export async function listReviews(params?: {
  project?: string;
  status?: string;
  limit?: number;
}): Promise<ReviewSummaryResponse[]> {
  const q = new URLSearchParams();
  if (params?.project) {
    q.set("project", params.project);
  }
  if (params?.status) {
    q.set("status", params.status);
  }
  if (params?.limit && params.limit > 0) {
    q.set("limit", String(params.limit));
  }
  const qs = q.toString();
  const data = await requestJSON<{ reviews: ReviewSummaryResponse[] }>(
    qs ? `/reviews/api/reviews?${qs}` : "/reviews/api/reviews",
  );
  return data.reviews;
}

export async function getReview(
  reviewID: string,
  revision?: number,
): Promise<ReviewDetailResponse> {
  const q = revision && revision > 0 ? `?revision=${revision}` : "";
  return requestJSON<ReviewDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}${q}`,
  );
}

export interface CreateCommentPayload {
  revision?: number;
  parent_id?: number;
  file_path?: string;
  side?: "after" | "before" | "general";
  start_line?: number;
  end_line?: number;
  body: string;
}

export async function createComment(
  reviewID: string,
  payload: CreateCommentPayload,
): Promise<ReviewComment> {
  return requestJSON<ReviewComment>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/comments`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
  );
}

export async function updateCommentStatus(
  reviewID: string,
  commentID: number,
  status: "resolved" | "open",
): Promise<ReviewComment> {
  return requestJSON<ReviewComment>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/comments/${commentID}/status`,
    {
      method: "POST",
      body: JSON.stringify({ status }),
    },
  );
}

export async function setFileViewed(
  reviewID: string,
  fileID: number,
  viewed: boolean,
): Promise<{ file_id: number; viewed: boolean }> {
  return requestJSON<{ file_id: number; viewed: boolean }>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/files/${fileID}/viewed`,
    {
      method: "POST",
      body: JSON.stringify({ viewed }),
    },
  );
}

export async function updateReviewStatus(
  reviewID: string,
  status: "open" | "approved" | "archived",
  expectedRevision?: number,
): Promise<Review> {
  const body: { status: string; expected_revision?: number } = { status };
  if (expectedRevision !== undefined && expectedRevision > 0) {
    body.expected_revision = expectedRevision;
  }
  return requestJSON<Review>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/status`,
    {
      method: "POST",
      body: JSON.stringify(body),
    },
  );
}

export async function syncReviewBranch(
  reviewID: string,
): Promise<SyncReviewResponse> {
  return requestJSON<SyncReviewResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/sync`,
    { method: "POST" },
  );
}

export async function deleteReview(reviewID: string): Promise<{ deleted: string }> {
  return requestJSON<{ deleted: string }>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}`,
    { method: "DELETE" },
  );
}

export interface StartReviewAuditPayload {
  revision?: number;
  mode?: ReviewAuditMode;
  base_revision?: number;
  reviewers?: string[];
}

export async function startReviewAudit(
  reviewID: string,
  payload?: StartReviewAuditPayload,
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits`,
    {
      method: "POST",
      body: JSON.stringify(payload ?? {}),
    },
  );
}

export async function cancelReviewAudit(
  reviewID: string,
  auditID: string,
  reason?: string,
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits/${encodeURIComponent(auditID)}/cancel`,
    {
      method: "POST",
      body: JSON.stringify({ reason: reason ?? "cancelled by user" }),
    },
  );
}

export async function retryReviewAuditRun(
  reviewID: string,
  auditID: string,
  reviewer: string,
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits/${encodeURIComponent(auditID)}/runs/${encodeURIComponent(reviewer)}/retry`,
    { method: "POST" },
  );
}

export async function askReviewFinding(
  reviewID: string,
  auditID: string,
  findingID: number,
  bodyMD: string,
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits/${encodeURIComponent(auditID)}/findings/${findingID}/ask`,
    {
      method: "POST",
      body: JSON.stringify({ body_md: bodyMD }),
    },
  );
}

export async function setReviewFindingDecision(
  reviewID: string,
  auditID: string,
  findingID: number,
  decision: ReviewFindingHumanDecision,
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits/${encodeURIComponent(auditID)}/findings/${findingID}/decision`,
    {
      method: "POST",
      body: JSON.stringify({ decision }),
    },
  );
}

export async function submitReviewFixPlan(
  reviewID: string,
  auditID: string,
  approvedFindingIDs: number[],
): Promise<ReviewAuditDetailResponse> {
  return requestJSON<ReviewAuditDetailResponse>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/audits/${encodeURIComponent(auditID)}/fix-plan`,
    {
      method: "POST",
      body: JSON.stringify({
        approved_finding_ids: approvedFindingIDs,
      }),
    },
  );
}

export async function listTutorials(params?: {
  project?: string;
  review_id?: string;
  status?: string;
  limit?: number;
}): Promise<TutorialSummaryResponse[]> {
  const q = new URLSearchParams();
  if (params?.project) {
    q.set("project", params.project);
  }
  if (params?.review_id) {
    q.set("review_id", params.review_id);
  }
  if (params?.status) {
    q.set("status", params.status);
  }
  if (params?.limit && params.limit > 0) {
    q.set("limit", String(params.limit));
  }
  const qs = q.toString();
  const data = await requestJSON<{ tutorials: TutorialSummaryResponse[] }>(
    qs ? `/tutorials/api/tutorials?${qs}` : "/tutorials/api/tutorials",
  );
  return data.tutorials;
}

export async function getTutorial(
  tutorialID: string,
): Promise<TutorialDetailResponse> {
  return requestJSON<TutorialDetailResponse>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}`,
  );
}

export async function requestTutorialFromReview(
  reviewID: string,
  focusPrompt?: string,
): Promise<TutorialSummaryResponse> {
  return requestJSON<TutorialSummaryResponse>(
    `/tutorials/api/reviews/${encodeURIComponent(reviewID)}/tutorials`,
    {
      method: "POST",
      body: JSON.stringify({ focus_prompt: focusPrompt ?? "" }),
    },
  );
}

export async function retryTutorial(tutorialID: string): Promise<Tutorial> {
  return requestJSON<Tutorial>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/retry`,
    { method: "POST" },
  );
}

export async function cancelTutorial(tutorialID: string): Promise<Tutorial> {
  return requestJSON<Tutorial>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/cancel`,
    { method: "POST" },
  );
}

export async function setTutorialStepCompleted(
  tutorialID: string,
  stepIndex: number,
  completed: boolean,
): Promise<TutorialStep> {
  return requestJSON<TutorialStep>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/steps/${stepIndex}/completed`,
    {
      method: "POST",
      body: JSON.stringify({ completed }),
    },
  );
}

export interface CreateTutorialCommentPayload {
  step_index: number;
  parent_id?: number;
  file_path?: string;
  side?: "file" | "before" | "after" | "general";
  start_line?: number;
  end_line?: number;
  body: string;
}

export async function createTutorialComment(
  tutorialID: string,
  payload: CreateTutorialCommentPayload,
): Promise<TutorialComment> {
  return requestJSON<TutorialComment>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/comments`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
  );
}

export async function updateTutorialCommentStatus(
  tutorialID: string,
  commentID: number,
  status: "resolved" | "open",
): Promise<TutorialComment> {
  return requestJSON<TutorialComment>(
    `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/comments/${commentID}/status`,
    {
      method: "POST",
      body: JSON.stringify({ status }),
    },
  );
}
