import { describe, expect, it } from "vitest";
import type { ReviewCommentThread, ReviewFile, ReviewWhyNote } from "../types";
import {
  buildWalkthroughModel,
  clampWalkthroughRailWidth,
  computeOrthogonalConnector,
  computeRailScrollTop,
  getCardThreadsStatusAction,
  groupFilesByFolder,
  parseSavedWalkthroughRailWidth,
  resolveEffectiveCodeMode,
  shouldReplaceDiffModels,
  walkthroughDraftKey,
} from "./walkthroughUtils";

function makeWhy(overrides: Partial<ReviewWhyNote>): ReviewWhyNote {
  return {
    id: 1,
    review_id: "rev_1",
    revision: 1,
    file_path: "server.go",
    side: "after",
    start_line: 1,
    end_line: 1,
    order_index: 0,
    category: "safety",
    body_md: "Bound payload size before decoding.",
    created_at: "",
    ...overrides,
  };
}

function makeThread(overrides: Partial<ReviewCommentThread["root"]>): ReviewCommentThread {
  return {
    root: {
      id: 10,
      review_id: "rev_1",
      revision: 1,
      file_path: "server.go",
      side: "after",
      start_line: 2,
      end_line: 3,
      author: "human",
      body: "Why 16 MiB?",
      status: "open",
      created_at: "",
      updated_at: "",
      ...overrides,
    },
    replies: [],
    nearby_why_notes: [],
  };
}

describe("resolveEffectiveCodeMode", () => {
  it.each([
    { name: "honors original on modified file", pref: "original", change: "modified", before: "a\n", after: "b\n", want: "original" },
    { name: "honors final on modified file", pref: "final", change: "modified", before: "a\n", after: "b\n", want: "final" },
    { name: "honors diff on modified file", pref: "diff", change: "modified", before: "a\n", after: "b\n", want: "diff" },
    { name: "switches added empty-before file from original to final", pref: "original", change: "added", before: "", after: "new\n", want: "final" },
    { name: "switches deleted empty-after file from final to original", pref: "final", change: "deleted", before: "old\n", after: "", want: "original" },
    { name: "forces context file to final", pref: "diff", change: "context", before: "", after: "ctx\n", want: "final" },
  ] as const)("$name", ({ pref, change, before, after, want }) => {
    expect(resolveEffectiveCodeMode(pref, change, before, after)).toBe(want);
  });
});

describe("buildWalkthroughModel", () => {
  it("pairs diff hunks with overlapping WHY notes and inline threads without duplication", () => {
    const before = [
      "func decode() {",
      "  a := 1",
      "  b := 2",
      "  c := 3",
      "  d := 4",
      "  e := 5",
      "  return a",
      "}",
      "",
    ].join("\n");
    const after = [
      "func decode() {",
      "  a := limit(1)",
      "  a2 := check(a)",
      "  b := 2",
      "  c := 3",
      "  d := 4",
      "  e := 5",
      "  return checkEOF(a2)",
      "}",
      "",
    ].join("\n");

    const model = buildWalkthroughModel({
      beforeContent: before,
      afterContent: after,
      changeType: "modified",
      revision: 1,
      whyNotes: [
        makeWhy({ id: 1, side: "file", start_line: 0, end_line: 0, body_md: "Whole file rationale." }),
        makeWhy({ id: 2, side: "after", start_line: 2, end_line: 3, category: "safety", body_md: "Cap wire size early. Prevents OOM." }),
        makeWhy({ id: 3, side: "after", start_line: 8, end_line: 8, category: "correctness", body_md: "Reject trailing JSON bytes." }),
      ],
      threads: [
        makeThread({ id: 10, side: "after", start_line: 2, end_line: 3, body: "Question on hunk 1" }),
        makeThread({ id: 11, side: "after", start_line: 5, end_line: 5, body: "Question on untouched line 5" }),
        makeThread({ id: 12, revision: 0, side: "after", start_line: 2, end_line: 2, body: "Historical revision comment" }),
      ],
    });

    expect(model.fileWhyNotes.map((n) => n.id)).toEqual([1]);
    expect(model.topThreads.map((t) => t.root.id)).toEqual([12]);

    // Expect 2 diff hunks + 1 standalone annotation card for untouched line 5, sorted by line.
    expect(model.items).toHaveLength(3);
    expect(model.items[0].kind).toBe("change");
    expect(model.items[0].index).toBe(1);
    expect(model.items[0].originalRange).toEqual({ start: 2, end: 2, anchorOnly: false });
    expect(model.items[0].finalRange).toEqual({ start: 2, end: 3, anchorOnly: false });
    expect(model.items[0].whyNotes.map((n) => n.id)).toEqual([2]);
    expect(model.items[0].threads.map((t) => t.root.id)).toEqual([10]);
    expect(model.items[0].title).toBe("Cap wire size early.");

    expect(model.items[1].kind).toBe("annotation");
    expect(model.items[1].index).toBe(2);
    expect(model.items[1].finalRange).toEqual({ start: 5, end: 5, anchorOnly: false });
    expect(model.items[1].threads.map((t) => t.root.id)).toEqual([11]);

    expect(model.items[2].kind).toBe("change");
    expect(model.items[2].index).toBe(3);
    expect(model.items[2].originalRange).toEqual({ start: 7, end: 7, anchorOnly: false });
    expect(model.items[2].finalRange).toEqual({ start: 8, end: 8, anchorOnly: false });
    expect(model.items[2].whyNotes.map((n) => n.id)).toEqual([3]);
  });

  it("marks pure insertion with anchorOnly originalRange and pure deletion with anchorOnly finalRange", () => {
    const modelIns = buildWalkthroughModel({
      beforeContent: "line1\nline2\n",
      afterContent: "line1\ninserted\nline2\n",
      changeType: "modified",
      revision: 1,
      whyNotes: [],
      threads: [],
    });
    expect(modelIns.items).toHaveLength(1);
    expect(modelIns.items[0].changeKind).toBe("added");
    expect(modelIns.items[0].originalRange).toEqual({ start: 1, end: 1, anchorOnly: true });
    expect(modelIns.items[0].finalRange).toEqual({ start: 2, end: 2, anchorOnly: false });

    const modelDel = buildWalkthroughModel({
      beforeContent: "line1\nremoved\nline2\n",
      afterContent: "line1\nline2\n",
      changeType: "modified",
      revision: 1,
      whyNotes: [],
      threads: [],
    });
    expect(modelDel.items).toHaveLength(1);
    expect(modelDel.items[0].changeKind).toBe("deleted");
    expect(modelDel.items[0].originalRange).toEqual({ start: 2, end: 2, anchorOnly: false });
    expect(modelDel.items[0].finalRange).toEqual({ start: 1, end: 1, anchorOnly: true });
  });
});

describe("groupFilesByFolder", () => {
  it("groups files by parent directory while preserving reading order numbers", () => {
    const files = [
      { id: 1, path: "internal/server/reviews.go" },
      { id: 2, path: "main.go" },
      { id: 3, path: "internal/server/ui_api.go" },
    ] as ReviewFile[];

    const groups = groupFilesByFolder(files);
    expect(groups).toEqual([
      {
        folder: "internal/server",
        entries: [
          { file: files[0], baseName: "reviews.go", orderIndex: 1 },
          { file: files[2], baseName: "ui_api.go", orderIndex: 3 },
        ],
      },
      {
        folder: "",
        entries: [{ file: files[1], baseName: "main.go", orderIndex: 2 }],
      },
    ]);
  });
});

describe("computeOrthogonalConnector", () => {
  it("returns stepped path coordinates between editor anchor and card", () => {
    const res = computeOrthogonalConnector(
      { right: 600, midY: 120 },
      { left: 660, anchorY: 200 },
    );
    expect(res).toEqual({
      startX: 600,
      startY: 120,
      endX: 660,
      endY: 200,
      pathD: "M 600 120 L 626 120 L 626 200 L 654 200",
    });
  });

  it("returns null when card left is not to the right of anchor", () => {
    expect(
      computeOrthogonalConnector({ right: 600, midY: 120 }, { left: 590, anchorY: 200 }),
    ).toBeNull();
  });
});

describe("clampWalkthroughRailWidth", () => {
  it.each([
    { name: "keeps width within stage bounds", width: 640, stageWidth: 1600, want: 640 },
    { name: "clamps narrow width to minimum", width: 180, stageWidth: 1600, want: 320 },
    { name: "preserves minimum editor width", width: 1400, stageWidth: 1600, want: 1280 },
    { name: "allows widening past half stage width", width: 1100, stageWidth: 1600, want: 1100 },
    { name: "clamps to minimum on tight stage", width: 450, stageWidth: 500, want: 320 },
    { name: "rounds fractional pixel widths", width: 512.6, stageWidth: 1440, want: 513 },
    { name: "falls back to minimum on non-finite input", width: Number.NaN, stageWidth: 1440, want: 320 },
    { name: "keeps wide value when stage width is zero", width: 900, stageWidth: 0, want: 900 },
    { name: "clamps small value when stage width is zero", width: 100, stageWidth: 0, want: 320 },
  ])("$name", ({ width, stageWidth, want }) => {
    expect(clampWalkthroughRailWidth(width, stageWidth)).toBe(want);
  });
});

describe("parseSavedWalkthroughRailWidth", () => {
  it.each([
    { name: "rejects null", raw: null, want: null },
    { name: "rejects empty string", raw: "", want: null },
    { name: "rejects non-numeric text", raw: "wide", want: null },
    { name: "rejects Infinity", raw: "Infinity", want: null },
    { name: "rejects values below minimum", raw: "319", want: null },
    { name: "accepts minimum width", raw: "320", want: 320 },
    { name: "rounds valid decimal width", raw: "640.4", want: 640 },
    { name: "accepts wide desktop width", raw: "920", want: 920 },
  ])("$name", ({ raw, want }) => {
    expect(parseSavedWalkthroughRailWidth(raw)).toBe(want);
  });
});

describe("computeRailScrollTop", () => {
  it.each([
    {
      name: "returns null when rail height is zero",
      input: { railTop: 100, railHeight: 0, railScrollTop: 400, cardTop: 50, cardHeight: 200 },
      want: null,
    },
    {
      name: "returns null when card is already fully visible",
      input: { railTop: 100, railHeight: 800, railScrollTop: 500, cardTop: 250, cardHeight: 260 },
      want: null,
    },
    {
      name: "scrolls up into upper band when card is above viewport",
      input: { railTop: 100, railHeight: 800, railScrollTop: 1200, cardTop: -300, cardHeight: 260 },
      want: 672,
    },
    {
      name: "scrolls down into upper band when card is below viewport",
      input: { railTop: 100, railHeight: 800, railScrollTop: 0, cardTop: 1100, cardHeight: 260 },
      want: 872,
    },
    {
      name: "nudges down minimally when visible card expands past bottom",
      input: { railTop: 100, railHeight: 800, railScrollTop: 200, cardTop: 720, cardHeight: 300 },
      want: 332,
    },
    {
      name: "clamps scroll target at zero near top of rail",
      input: { railTop: 100, railHeight: 800, railScrollTop: 600, cardTop: -460, cardHeight: 200 },
      want: 0,
    },
    {
      name: "aligns tall card header to top padding when taller than viewport",
      input: { railTop: 100, railHeight: 500, railScrollTop: 800, cardTop: 400, cardHeight: 700 },
      want: 1088,
    },
    {
      name: "returns null when tall card header is already near top",
      input: { railTop: 100, railHeight: 500, railScrollTop: 1088, cardTop: 112, cardHeight: 700 },
      want: null,
    },
  ])("$name", ({ input, want }) => {
    expect(computeRailScrollTop(input)).toBe(want);
  });
});

describe("getCardThreadsStatusAction", () => {
  it.each([
    {
      name: "returns null when card has no threads",
      threads: [],
      want: null,
    },
    {
      name: "resolves single open thread",
      threads: [makeThread({ id: 10, status: "open" })],
      want: { nextStatus: "resolved", targetCommentIDs: [10], label: "Resolve" },
    },
    {
      name: "resolves single addressed thread",
      threads: [makeThread({ id: 11, status: "addressed" })],
      want: { nextStatus: "resolved", targetCommentIDs: [11], label: "Resolve" },
    },
    {
      name: "resolves only unresolved threads when mixed with resolved threads",
      threads: [
        makeThread({ id: 1, status: "resolved" }),
        makeThread({ id: 2, status: "open" }),
        makeThread({ id: 3, status: "addressed" }),
      ],
      want: { nextStatus: "resolved", targetCommentIDs: [2, 3], label: "Resolve" },
    },
    {
      name: "reopens all threads when every thread in the card is resolved",
      threads: [
        makeThread({ id: 4, status: "resolved" }),
        makeThread({ id: 5, status: "resolved" }),
      ],
      want: { nextStatus: "open", targetCommentIDs: [4, 5], label: "Reopen" },
    },
  ])("$name", ({ threads, want }) => {
    expect(getCardThreadsStatusAction(threads)).toEqual(want);
  });
});

describe("shouldReplaceDiffModels", () => {
  const base = {
    filePath: "a.go",
    langId: "go",
    beforeContent: "func f() int { return 0 }",
    afterContent: "func f() int { return 1 }",
  };

  it.each([
    {
      name: "replaces when no previous snapshot exists",
      prev: null,
      next: base,
      want: true,
    },
    {
      name: "skips replacement when path, language, and both contents match",
      prev: base,
      next: { ...base },
      want: false,
    },
    {
      name: "replaces when afterContent changes with identical length",
      prev: base,
      next: { ...base, afterContent: "func f() int { return 2 }" },
      want: true,
    },
    {
      name: "replaces when beforeContent changes with identical length",
      prev: base,
      next: { ...base, beforeContent: "func f() int { return 9 }" },
      want: true,
    },
    {
      name: "replaces when filePath or langId changes",
      prev: base,
      next: { ...base, filePath: "b.go" },
      want: true,
    },
  ])("$name", ({ prev, next, want }) => {
    expect(shouldReplaceDiffModels(prev, next)).toBe(want);
  });
});

describe("walkthroughDraftKey", () => {
  const modHunk = {
    id: "hunk-1",
    changeKind: "modified" as const,
    originalRange: { start: 1, end: 2, anchorOnly: false },
    finalRange: { start: 1, end: 3, anchorOnly: false },
  };
  const delHunk = {
    id: "hunk-1",
    changeKind: "deleted" as const,
    originalRange: { start: 4, end: 5, anchorOnly: false },
    finalRange: { start: 3, end: 3, anchorOnly: true },
  };

  it("distinguishes identical hunk IDs across files, revisions, scopes, and sides", () => {
    const kFileA = walkthroughDraftKey("rev_1", 1, "a.go", modHunk);
    const kFileB = walkthroughDraftKey("rev_1", 1, "b.go", modHunk);
    const kRev2 = walkthroughDraftKey("rev_1", 2, "a.go", modHunk);
    const kOtherReview = walkthroughDraftKey("rev_2", 1, "a.go", modHunk);
    const kDeleted = walkthroughDraftKey("rev_1", 1, "a.go", delHunk);
    expect(new Set([kFileA, kFileB, kRev2, kOtherReview, kDeleted]).size).toBe(5);
    expect(kFileA).toBe(walkthroughDraftKey("rev_1", 1, "a.go", { ...modHunk }));
  });
});
