import { describe, expect, it } from "vitest";
import type { ReviewCommentThread, ReviewFile, ReviewWhyNote } from "../types";
import {
  buildWalkthroughModel,
  computeOrthogonalConnector,
  groupFilesByFolder,
  resolveEffectiveCodeMode,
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
