import { describe, expect, it } from "vitest";
import {
  MAX_MERGE_LEARNINGS,
  countUnicodeChars,
  deletedSourceIdsOnApply,
  isMergeableLearningStatus,
  parseLanguageInput,
  toggleCardOverlapGroup,
  toggleMergeSelection,
  toggleOverlapSelection,
} from "./learningMergeUtils";

describe("isMergeableLearningStatus", () => {
  it("allows only candidate and active learnings", () => {
    const cases: Array<{ status: string; want: boolean }> = [
      { status: "candidate", want: true },
      { status: "active", want: true },
      { status: "promoted", want: false },
      { status: "archived", want: false },
      { status: "rejected", want: false },
    ];
    for (const tc of cases) {
      expect(isMergeableLearningStatus(tc.status)).toBe(tc.want);
    }
  });
});

describe("toggleMergeSelection", () => {
  it("adds, removes, and enforces max selection size", () => {
    expect(toggleMergeSelection([], "a")).toEqual(["a"]);
    expect(toggleMergeSelection(["a", "b"], "a")).toEqual(["b"]);
    const full = ["l1", "l2", "l3", "l4", "l5", "l6"];
    expect(full.length).toBe(MAX_MERGE_LEARNINGS);
    expect(toggleMergeSelection(full, "l7")).toEqual(full);
    expect(toggleMergeSelection(full, "l3")).toEqual(["l1", "l2", "l4", "l5", "l6"]);
  });
});

describe("toggleOverlapSelection", () => {
  it("auto-includes the parent card when selecting an overlap row and removes only the overlap when unchecking", () => {
    expect(toggleOverlapSelection([], "cand-1", "act-1")).toEqual(["cand-1", "act-1"]);
    expect(toggleOverlapSelection(["cand-1", "act-1"], "cand-1", "act-2")).toEqual([
      "cand-1",
      "act-1",
      "act-2",
    ]);
    expect(toggleOverlapSelection(["cand-1", "act-1", "act-2"], "cand-1", "act-1")).toEqual([
      "cand-1",
      "act-2",
    ]);
    expect(toggleOverlapSelection(["a", "b", "c", "d", "e"], "cand-1", "act-1")).toEqual([
      "a",
      "b",
      "c",
      "d",
      "e",
    ]);
  });
});

describe("toggleCardOverlapGroup", () => {
  it("selects all learnings in an overlap group and deselects them when all are already selected", () => {
    const selected = toggleCardOverlapGroup([], "cand-1", ["act-1", "act-2"]);
    expect(selected).toEqual(["cand-1", "act-1", "act-2"]);
    expect(toggleCardOverlapGroup(selected, "cand-1", ["act-1", "act-2"])).toEqual([]);
    expect(
      toggleCardOverlapGroup(["other", "cand-1"], "cand-1", ["act-1", "act-2"]),
    ).toEqual(["other", "cand-1", "act-1", "act-2"]);
  });
});

describe("parseLanguageInput", () => {
  it("parses comma-separated languages and handles none/blank", () => {
    expect(parseLanguageInput("")).toEqual([]);
    expect(parseLanguageInput("  none  ")).toEqual([]);
    expect(parseLanguageInput("go, rust,  ")).toEqual(["go", "rust"]);
  });
});

describe("deletedSourceIdsOnApply", () => {
  it("excludes reused target ID and deletes all sources when target ID is new", () => {
    expect(deletedSourceIdsOnApply(["cand-1", "act-1", "act-2"], "act-1")).toEqual([
      "cand-1",
      "act-2",
    ]);
    expect(deletedSourceIdsOnApply(["cand-1", "act-1", "act-2"], "merged-rule")).toEqual([
      "cand-1",
      "act-1",
      "act-2",
    ]);
  });
});

describe("countUnicodeChars", () => {
  it("counts Unicode code points on trimmed text", () => {
    expect(countUnicodeChars("  abc  ")).toBe(3);
    expect(countUnicodeChars("é🚀")).toBe(2);
  });
});
