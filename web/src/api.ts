import type {
  Review,
  ReviewComment,
  ReviewDetailResponse,
  ReviewSummaryResponse,
} from "./types";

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
    throw new Error(msg);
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
  status: "open" | "changes_requested" | "approved" | "archived",
): Promise<Review> {
  return requestJSON<Review>(
    `/reviews/api/reviews/${encodeURIComponent(reviewID)}/status`,
    {
      method: "POST",
      body: JSON.stringify({ status }),
    },
  );
}
