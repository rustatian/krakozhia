import { describe, expect, it } from "vitest";
import type {
  TutorialCommentThread,
  TutorialNote,
  TutorialStep,
} from "../types";
import {
  filterNotesForSlice,
  filterThreadsForSlice,
  isReviewTutorialEligible,
  normalizeTutorialNoteCategoryLabel,
  parseAppRoute,
  sliceFileLines,
  toReviewComment,
  tutorialCompletionStats,
  tutorialFileCodeMode,
} from "./tutorialUtils";

describe("parseAppRoute", () => {
  it.each([
    { pathname: "/", want: { kind: "projects_list" } },
    { pathname: "/projects/krakozhia", want: { kind: "project_detail", project: "krakozhia" } },
    { pathname: "/projects/my%20app", want: { kind: "project_detail", project: "my app" } },
    { pathname: "/document", want: { kind: "document_detail" } },
    { pathname: "/note", want: { kind: "note_detail" } },
    { pathname: "/jobs", want: { kind: "jobs" } },
    { pathname: "/instructions", want: { kind: "instructions" } },
    { pathname: "/learnings", want: { kind: "learnings" } },
    { pathname: "/resources", want: { kind: "resources" } },
    { pathname: "/reviews", want: { kind: "reviews_list" } },
    { pathname: "/reviews/", want: { kind: "reviews_list" } },
    { pathname: "/reviews/rev_123", want: { kind: "review_detail", id: "rev_123" } },
    { pathname: "/tutorials", want: { kind: "tutorials_list" } },
    { pathname: "/tutorials/", want: { kind: "tutorials_list" } },
    { pathname: "/tutorials/tut_abc%201", want: { kind: "tutorial_detail", id: "tut_abc 1" } },
    { pathname: "/unknown", want: { kind: "projects_list" } },
  ])("parses $pathname", ({ pathname, want }) => {
    expect(parseAppRoute(pathname)).toEqual(want);
  });
});

describe("sliceFileLines", () => {
  const src = "line1\nline2\nline3\nline4\n";

  it.each([
    {
      name: "extracts inclusive middle range",
      content: src,
      start: 2,
      end: 3,
      wantNums: [2, 3],
      wantSnippet: "line2\nline3",
    },
    {
      name: "clamps endLine to file length",
      content: src,
      start: 3,
      end: 10,
      wantNums: [3, 4],
      wantSnippet: "line3\nline4",
    },
    {
      name: "returns empty when startLine exceeds file length",
      content: src,
      start: 6,
      end: 8,
      wantNums: [],
      wantSnippet: "",
    },
    {
      name: "returns empty for invalid inverted range",
      content: src,
      start: 3,
      end: 2,
      wantNums: [],
      wantSnippet: "",
    },
  ])("$name", ({ content, start, end, wantNums, wantSnippet }) => {
    const res = sliceFileLines(content, start, end);
    expect(res.lines.map((l) => l.lineNumber)).toEqual(wantNums);
    expect(res.snippet).toBe(wantSnippet);
  });
});

describe("slice filters", () => {
  const notes: TutorialNote[] = [
    {
      id: 1,
      tutorial_id: "tut_1",
      step_index: 1,
      file_path: "src/vfs.rs",
      start_line: 10,
      end_line: 14,
      order_index: 1,
      category: "invariant",
      body_md: "Keep fast path zero-alloc",
      created_at: "",
    },
    {
      id: 2,
      tutorial_id: "tut_1",
      step_index: 2,
      file_path: "src/vfs.rs",
      start_line: 10,
      end_line: 12,
      order_index: 1,
      category: "why",
      body_md: "Different step",
      created_at: "",
    },
  ];

  const threads: TutorialCommentThread[] = [
    {
      root: {
        id: 10,
        tutorial_id: "tut_1",
        step_index: 1,
        file_path: "src/vfs.rs",
        side: "file",
        start_line: 12,
        end_line: 12,
        author: "human",
        body: "Question?",
        status: "open",
        created_at: "",
        updated_at: "",
      },
      replies: [],
    },
    {
      root: {
        id: 11,
        tutorial_id: "tut_1",
        step_index: 1,
        side: "general",
        author: "human",
        body: "General question",
        status: "open",
        created_at: "",
        updated_at: "",
      },
      replies: [],
    },
  ];

  it("matches overlapping notes and file threads for the target step and lines", () => {
    expect(filterNotesForSlice(notes, 1, "src/vfs.rs", 8, 12).map((n) => n.id)).toEqual([1]);
    expect(filterNotesForSlice(notes, 1, "src/vfs.rs", 15, 20)).toEqual([]);
    expect(filterThreadsForSlice(threads, 1, "src/vfs.rs", 11, 15).map((t) => t.root.id)).toEqual([10]);
  });
});

describe("tutorial metadata helpers", () => {
  it.each([
    { status: "open", rev: "ready", want: true },
    { status: "approved", rev: "ready", want: true },
    { status: "archived", rev: "ready", want: true },
    { status: "draft", rev: "draft", want: false },
    { status: "changes_requested", rev: "ready", want: false },
    { status: "open", rev: "draft", want: false },
  ])("isReviewTutorialEligible($status, $rev) == $want", ({ status, rev, want }) => {
    expect(isReviewTutorialEligible(status, rev)).toBe(want);
  });

  it.each([
    { category: "why", want: "WHY" },
    { category: "invariant", want: "INVARIANT" },
    { category: "gotcha", want: "GOTCHA" },
    { category: "skip_risk", want: "SKIP RISK" },
  ])("normalizes $category label", ({ category, want }) => {
    expect(normalizeTutorialNoteCategoryLabel(category)).toBe(want);
  });

  it("computes completion statistics", () => {
    const steps: TutorialStep[] = [
      { id: 1, tutorial_id: "tut_1", step_index: 0, title: "S0", completed: true, created_at: "" },
      { id: 2, tutorial_id: "tut_1", step_index: 1, title: "S1", completed: false, created_at: "" },
      { id: 3, tutorial_id: "tut_1", step_index: 2, title: "S2", completed: true, created_at: "" },
    ];
    expect(tutorialCompletionStats(steps)).toEqual({ completed: 2, total: 3, percent: 67 });
    expect(tutorialCompletionStats([])).toEqual({ completed: 0, total: 0, percent: 0 });
  });

  it("maps tutorial step view mode to FileReviewSection canvas mode", () => {
    expect(tutorialFileCodeMode("diff")).toBe("diff");
    expect(tutorialFileCodeMode("full")).toBe("final");
    expect(tutorialFileCodeMode("guided")).toBe("final");
  });

  it("preserves before and after sides when adapting tutorial comments", () => {
    const base = {
      id: 1,
      tutorial_id: "tut_1",
      step_index: 0,
      file_path: "main.go",
      start_line: 1,
      end_line: 1,
      author: "human" as const,
      body: "Why removed?",
      status: "open" as const,
      created_at: "",
      updated_at: "",
    };
    expect(toReviewComment({ ...base, side: "before" }).side).toBe("before");
    expect(toReviewComment({ ...base, side: "after" }).side).toBe("after");
    expect(toReviewComment({ ...base, side: "file" }).side).toBe("after");
    expect(toReviewComment({ ...base, side: "general" }).side).toBe("general");
  });
});
