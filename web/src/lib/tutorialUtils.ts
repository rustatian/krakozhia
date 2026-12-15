import type { CodeCanvasMode } from "./walkthroughUtils";
import type {
  ReviewComment,
  ReviewCommentThread,
  ReviewFile,
  Review,
  ReviewWhyNote,
  TutorialComment,
  TutorialCommentThread,
  TutorialFile,
  TutorialNote,
  TutorialNoteCategory,
  TutorialStep,
} from "../types";

export type AppRoute =
  | { kind: "projects_list" }
  | { kind: "project_detail"; project: string }
  | { kind: "document_detail" }
  | { kind: "note_detail" }
  | { kind: "jobs" }
  | { kind: "instructions" }
  | { kind: "learnings" }
  | { kind: "resources" }
  | { kind: "reviews_list" }
  | { kind: "review_detail"; id: string }
  | { kind: "tutorials_list" }
  | { kind: "tutorial_detail"; id: string };

export function parseAppRoute(pathname: string): AppRoute {
  const normalized = pathname.replace(/\/+$/, "") || "/";
  switch (normalized) {
    case "/":
    case "/projects":
      return { kind: "projects_list" };
    case "/document":
      return { kind: "document_detail" };
    case "/note":
      return { kind: "note_detail" };
    case "/jobs":
      return { kind: "jobs" };
    case "/instructions":
      return { kind: "instructions" };
    case "/learnings":
      return { kind: "learnings" };
    case "/resources":
      return { kind: "resources" };
    case "/reviews":
      return { kind: "reviews_list" };
    case "/tutorials":
      return { kind: "tutorials_list" };
    default:
      break;
  }
  if (normalized.startsWith("/projects/")) {
    const segment = normalized.slice("/projects/".length).split("/")[0] ?? "";
    if (segment) {
      return { kind: "project_detail", project: safeDecodeSegment(segment) };
    }
    return { kind: "projects_list" };
  }
  if (normalized.startsWith("/reviews/")) {
    const segment = normalized.slice("/reviews/".length).split("/")[0] ?? "";
    if (segment) {
      return { kind: "review_detail", id: safeDecodeSegment(segment) };
    }
    return { kind: "reviews_list" };
  }
  if (normalized.startsWith("/tutorials/")) {
    const segment = normalized.slice("/tutorials/".length).split("/")[0] ?? "";
    if (segment) {
      return { kind: "tutorial_detail", id: safeDecodeSegment(segment) };
    }
    return { kind: "tutorials_list" };
  }
  return { kind: "projects_list" };
}

function safeDecodeSegment(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
}

export interface SlicedLine {
  lineNumber: number;
  text: string;
}

export function sliceFileLines(
  content: string,
  startLine: number,
  endLine: number,
): { lines: SlicedLine[]; snippet: string } {
  if (!content || startLine < 1 || endLine < startLine) {
    return { lines: [], snippet: "" };
  }
  const trimmed = content.endsWith("\n") ? content.slice(0, -1) : content;
  const all = trimmed.split("\n");
  if (startLine > all.length) {
    return { lines: [], snippet: "" };
  }
  const clampedEnd = Math.min(endLine, all.length);
  const lines: SlicedLine[] = [];
  for (let ln = startLine; ln <= clampedEnd; ln += 1) {
    lines.push({ lineNumber: ln, text: all[ln - 1] ?? "" });
  }
  return {
    lines,
    snippet: lines.map((l) => l.text).join("\n"),
  };
}

export function normalizeTutorialNoteCategoryLabel(
  category: TutorialNoteCategory | string | undefined,
): string {
  switch (category) {
    case "invariant":
      return "INVARIANT";
    case "gotcha":
      return "GOTCHA";
    case "skip_risk":
      return "SKIP RISK";
    default:
      return "WHY";
  }
}

export function toReviewWhyNote(note: TutorialNote): ReviewWhyNote {
  return {
    id: note.id,
    review_id: note.tutorial_id,
    revision: note.step_index,
    file_path: note.file_path,
    side: "after",
    start_line: note.start_line,
    end_line: note.end_line,
    order_index: note.order_index,
    category: note.category,
    body_md: note.body_md,
    references: note.references,
    created_at: note.created_at,
  };
}

export function toReviewComment(comment: TutorialComment): ReviewComment {
  return {
    id: comment.id,
    review_id: comment.tutorial_id,
    revision: comment.step_index,
    parent_id: comment.parent_id,
    file_path: comment.file_path,
    side:
      comment.side === "general"
        ? "general"
        : comment.side === "before"
          ? "before"
          : "after",
    start_line: comment.start_line ?? 0,
    end_line: comment.end_line ?? 0,
    code_snippet: comment.code_snippet,
    author: comment.author,
    body: comment.body,
    status: comment.status,
    references: comment.references,
    created_at: comment.created_at,
    updated_at: comment.updated_at,
  };
}

export function toReviewCommentThread(
  thread: TutorialCommentThread,
): ReviewCommentThread {
  return {
    root: toReviewComment(thread.root),
    replies: thread.replies.map(toReviewComment),
    nearby_why_notes: [],
  };
}

export function toReviewFiles(files: TutorialFile[]): ReviewFile[] {
  return files.map((f) => ({
    id: f.id,
    review_id: f.tutorial_id,
    revision: f.step_index,
    path: f.path,
    change_type: f.change_type,
    language: f.language,
    added_lines: f.added_lines,
    deleted_lines: f.deleted_lines,
    before_content: f.before_content,
    after_content: f.after_content,
    unified_diff: f.unified_diff,
    viewed: false,
  }));
}

export function filterNotesForSlice(
  notes: TutorialNote[],
  stepIndex: number,
  filePath: string,
  startLine: number,
  endLine: number,
): TutorialNote[] {
  return notes.filter(
    (n) =>
      n.step_index === stepIndex &&
      n.file_path === filePath &&
      n.end_line >= startLine &&
      n.start_line <= endLine,
  );
}

export function filterThreadsForSlice(
  threads: TutorialCommentThread[],
  stepIndex: number,
  filePath: string,
  startLine: number,
  endLine: number,
): TutorialCommentThread[] {
  return threads.filter((t) => {
    const r = t.root;
    if ((r.side !== "file" && r.side !== "after") || r.step_index !== stepIndex || r.file_path !== filePath) {
      return false;
    }
    const rEnd = r.end_line ?? 0;
    const rStart = r.start_line ?? 0;
    return rEnd >= startLine && rStart <= endLine;
  });
}

export function tutorialCompletionStats(steps: TutorialStep[]): {
  completed: number;
  total: number;
  percent: number;
} {
  const total = steps.length;
  if (total === 0) {
    return { completed: 0, total: 0, percent: 0 };
  }
  const completed = steps.filter((s) => s.completed).length;
  return {
    completed,
    total,
    percent: Math.round((completed / total) * 100),
  };
}

export function tutorialFileCodeMode(
  mode: "guided" | "diff" | "full",
): CodeCanvasMode {
  return mode === "diff" ? "diff" : "final";
}

export function isReviewTutorialEligible(
  reviewStatus: Review["status"] | string,
  latestRevisionStatus?: "draft" | "ready" | string,
): boolean {
  if (latestRevisionStatus && latestRevisionStatus !== "ready") {
    return false;
  }
  return (
    reviewStatus === "open" ||
    reviewStatus === "approved" ||
    reviewStatus === "archived"
  );
}
