import { describe, expect, test } from "bun:test";
import {
  buildReviewTreeEntries,
  groupFileAnnotations,
  isValidTheme,
  normalizeReviewSide,
  shouldDefaultFocusedMode,
  toServerSide,
  type ReviewFileIndexItem,
  type ServerAnnotationDescriptor,
} from "./island-helpers";

describe("normalizeReviewSide and toServerSide", () => {
  test.each([
    { name: "before_maps_to_deletions", raw: "before", want: "deletions" as const, server: "before" as const },
    { name: "deletions_stays_deletions", raw: "deletions", want: "deletions" as const, server: "before" as const },
    { name: "after_maps_to_additions", raw: "after", want: "additions" as const, server: "after" as const },
    { name: "undefined_defaults_to_additions", raw: undefined, want: "additions" as const, server: "after" as const },
  ])("$name", ({ raw, want, server }) => {
    const got = normalizeReviewSide(raw);
    expect(got).toBe(want);
    expect(toServerSide(got)).toBe(server);
  });
});

describe("shouldDefaultFocusedMode", () => {
  test.each([
    { name: "small_pr_12_uses_stream", count: 12, want: false },
    { name: "large_pr_13_uses_focused", count: 13, want: true },
    { name: "huge_pr_59_uses_focused", count: 59, want: true },
  ])("$name", ({ count, want }) => {
    expect(shouldDefaultFocusedMode(count)).toBe(want);
  });
});

describe("buildReviewTreeEntries", () => {
  const sample: ReviewFileIndexItem[] = [
    { id: 1, path: "internal/server/a.go", change_type: "modified", added_lines: 5, deleted_lines: 1, viewed: false, finding_count: 2, open_comment_count: 0 },
    { id: 2, path: "internal/server/b.go", change_type: "added", added_lines: 20, deleted_lines: 0, viewed: true, finding_count: 0, open_comment_count: 1 },
    { id: 3, path: "docs/old.md", change_type: "deleted", added_lines: 0, deleted_lines: 10, viewed: false, finding_count: 0, open_comment_count: 0 },
    { id: 4, path: "README.md", change_type: "context", added_lines: 0, deleted_lines: 0, viewed: false, finding_count: 0, open_comment_count: 0 },
  ];

  test("filters to findings only outside compare mode and ignores findingsOnly in compare mode", () => {
    const filtered = buildReviewTreeEntries(sample, { findingsOnly: true, compareMode: false });
    expect(filtered.paths).toEqual(["internal/server/a.go"]);
    expect(filtered.gitStatus).toEqual([{ path: "internal/server/a.go", status: "modified" }]);

    const compared = buildReviewTreeEntries(sample, { findingsOnly: true, compareMode: true });
    expect(compared.paths).toEqual([
      "internal/server/a.go",
      "internal/server/b.go",
      "docs/old.md",
      "README.md",
    ]);
    expect(compared.gitStatus.map((s) => s.status)).toEqual([
      "modified",
      "added",
      "deleted",
      "ignored",
    ]);
  });
});

describe("groupFileAnnotations", () => {
  const items: ServerAnnotationDescriptor[] = [
    { id: "f1", kind: "finding", file_path: "a.go", side: "after", line: 14, html: "<div>f1</div>" },
    { id: "c1", kind: "comment", file_path: "a.go", side: "after", line: 14, html: "<div>c1</div>" },
    { id: "f2", kind: "finding", file_path: "a.go", side: "before", line: 8, html: "<div>f2</div>" },
    { id: "n1", kind: "note", file_path: "a.go", side: "after", line: 20, category: "skip_risk", html: "<div>risk</div>" },
    { id: "n2", kind: "note", file_path: "a.go", side: "after", line: 22, category: "why", html: "<div>why</div>" },
    { id: "other", kind: "finding", file_path: "b.go", side: "after", line: 3, html: "<div>other</div>" },
  ];

  test("groups same-line annotations and filters by file and skipRiskOnly", () => {
    const grouped = groupFileAnnotations(items, "a.go");
    expect(grouped.map((g) => `${g.side}:${g.lineNumber}:${g.items.length}`)).toEqual([
      "additions:14:2",
      "deletions:8:1",
      "additions:20:1",
      "additions:22:1",
    ]);

    const riskOnly = groupFileAnnotations(items, "a.go", { plainFileOnly: true, skipRiskOnly: true });
    expect(riskOnly).toHaveLength(1);
    expect(riskOnly[0].items[0].id).toBe("n1");
  });
});

describe("isValidTheme", () => {
  test.each([
    { raw: "dark", want: true },
    { raw: "light", want: true },
    { raw: "system", want: false },
    { raw: null, want: false },
  ])("theme=$raw", ({ raw, want }) => {
    expect(isValidTheme(raw)).toBe(want);
  });
});
