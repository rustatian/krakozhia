import { describe, expect, it } from "vitest";
import {
  buildWalkthroughItems,
  countCommentsByFile,
  extractInlineCodeRefs,
  mapPierreSideToStore,
  mapSideToPierre,
  orderReviewFiles,
  pairInterRevisionFiles,
} from "./reviewUtils";
import type { ReviewCommentThread, ReviewFile, ReviewWhyNote } from "../types";

function makeFile(overrides: Partial<ReviewFile>): ReviewFile {
  return {
    id: 1,
    review_id: "rev_1",
    revision: 1,
    path: "a.go",
    change_type: "modified",
    added_lines: 1,
    deleted_lines: 0,
    before_content: "old\n",
    after_content: "new\n",
    unified_diff: "",
    viewed: false,
    ...overrides,
  };
}

describe("orderReviewFiles", () => {
  it("orders changed files by reading_order and separates context files", () => {
    const files = [
      makeFile({ id: 1, path: "c.go" }),
      makeFile({ id: 2, path: "ctx.go", change_type: "context" }),
      makeFile({ id: 3, path: "a.go" }),
      makeFile({ id: 4, path: "b.go" }),
    ];

    const res = orderReviewFiles(files, ["b.go", "a.go", "missing.go"]);
    expect(res.changedFiles.map((f) => f.path)).toEqual(["b.go", "a.go", "c.go"]);
    expect(res.contextFiles.map((f) => f.path)).toEqual(["ctx.go"]);
  });
});

describe("buildWalkthroughItems", () => {
  it("sorts WHY notes by file reading order then line order", () => {
    const files = [makeFile({ id: 10, path: "b.go" }), makeFile({ id: 11, path: "a.go" })];
    const notes: ReviewWhyNote[] = [
      {
        id: 1,
        review_id: "rev_1",
        revision: 1,
        file_path: "a.go",
        side: "after",
        start_line: 20,
        end_line: 22,
        order_index: 1,
        body_md: "Second file",
        created_at: "",
      },
      {
        id: 2,
        review_id: "rev_1",
        revision: 1,
        file_path: "b.go",
        side: "after",
        start_line: 5,
        end_line: 8,
        order_index: 2,
        body_md: "First file",
        created_at: "",
      },
    ];

    const items = buildWalkthroughItems(files, notes);
    expect(items.map((x) => x.noteId)).toEqual([2, 1]);
    expect(items[0].fileId).toBe(10);
  });
});

describe("side mapping", () => {
  it("maps store and @pierre/diffs sides cleanly", () => {
    expect(mapSideToPierre("after")).toBe("additions");
    expect(mapSideToPierre("before")).toBe("deletions");
    expect(mapPierreSideToStore("additions")).toBe("after");
    expect(mapPierreSideToStore("deletions")).toBe("before");
  });
});

describe("pairInterRevisionFiles", () => {
  it("pairs modified, newly changed, unchanged, and reverted files across revisions", () => {
    const rev1 = [
      makeFile({ id: 1, revision: 1, path: "same.go", after_content: "same\n" }),
      makeFile({ id: 2, revision: 1, path: "edited.go", after_content: "v1\n" }),
      makeFile({
        id: 3,
        revision: 1,
        path: "reverted_mod.go",
        change_type: "modified",
        before_content: "base\n",
        after_content: "temp\n",
      }),
      makeFile({
        id: 4,
        revision: 1,
        path: "reverted_add.go",
        change_type: "added",
        before_content: "",
        after_content: "newfile\n",
      }),
    ];
    const rev2 = [
      makeFile({ id: 5, revision: 2, path: "same.go", after_content: "same\n" }),
      makeFile({ id: 6, revision: 2, path: "edited.go", after_content: "v2\n" }),
      makeFile({
        id: 7,
        revision: 2,
        path: "new_in_v2.go",
        change_type: "modified",
        before_content: "orig\n",
        after_content: "changed\n",
      }),
    ];

    const pairs = pairInterRevisionFiles(rev1, rev2);
    expect(pairs.find((p) => p.path === "same.go")?.isUnchangedBetweenRevisions).toBe(true);
    expect(pairs.find((p) => p.path === "edited.go")?.beforeContent).toBe("v1\n");
    expect(pairs.find((p) => p.path === "edited.go")?.afterContent).toBe("v2\n");

    const newInV2 = pairs.find((p) => p.path === "new_in_v2.go");
    expect(newInV2?.changeType).toBe("modified");
    expect(newInV2?.beforeContent).toBe("orig\n");
    expect(newInV2?.afterContent).toBe("changed\n");

    const revertedMod = pairs.find((p) => p.path === "reverted_mod.go");
    expect(revertedMod?.changeType).toBe("modified");
    expect(revertedMod?.beforeContent).toBe("temp\n");
    expect(revertedMod?.afterContent).toBe("base\n");

    const revertedAdd = pairs.find((p) => p.path === "reverted_add.go");
    expect(revertedAdd?.changeType).toBe("deleted");
    expect(revertedAdd?.beforeContent).toBe("newfile\n");
    expect(revertedAdd?.afterContent).toBe("");
  });
});

describe("countCommentsByFile", () => {
  it("counts open and total threads per file path", () => {
    const threads: ReviewCommentThread[] = [
      {
        root: {
          id: 1,
          review_id: "rev_1",
          revision: 1,
          file_path: "a.go",
          side: "after",
          start_line: 1,
          end_line: 1,
          author: "human",
          body: "Fix",
          status: "open",
          created_at: "",
          updated_at: "",
        },
        replies: [],
        nearby_why_notes: [],
      },
      {
        root: {
          id: 2,
          review_id: "rev_1",
          revision: 1,
          file_path: "a.go",
          side: "after",
          start_line: 4,
          end_line: 4,
          author: "human",
          body: "Done",
          status: "resolved",
          created_at: "",
          updated_at: "",
        },
        replies: [],
        nearby_why_notes: [],
      },
      {
        root: {
          id: 3,
          review_id: "rev_1",
          revision: 1,
          side: "general",
          start_line: 0,
          end_line: 0,
          author: "human",
          body: "General note",
          status: "open",
          created_at: "",
          updated_at: "",
        },
        replies: [],
        nearby_why_notes: [],
      },
    ];

    expect(countCommentsByFile(threads)).toEqual({
      "a.go": { open: 1, total: 2 },
    });
  });
});

describe("extractInlineCodeRefs", () => {
  const files: ReviewFile[] = [
    makeFile({
      path: "crates/sapi/src/spawn.rs",
      after_content: Array.from({ length: 85 }, (_, i) => `// spawn line ${i + 1}`).join("\n") + "\n",
    }),
    makeFile({
      path: "crates/sapi/src/cli.rs",
      after_content: [
        "package cli",
        "pub struct CliRunner {",
        "  stack: usize,",
        "}",
        "impl CliRunner {",
        "  pub fn run(&self) {}",
        "}",
      ].join("\n"),
    }),
    makeFile({
      path: "crates/sapi/src/legacy.rs",
      change_type: "deleted",
      before_content: "pub fn old_hook() {\n  return;\n}\n",
      after_content: "",
    }),
    makeFile({ path: "crates/a/mod.rs", after_content: "pub const A: i32 = 1;\n" }),
    makeFile({ path: "crates/b/mod.rs", after_content: "pub const B: i32 = 2;\n" }),
  ];

  it("extracts path:line, path:start-end, and comma-followed line ranges", () => {
    const refs = extractInlineCodeRefs(
      "Look at crates/sapi/src/spawn.rs:55-58, 77 for details and ignore https://example.com:8080/spawn.rs:55.",
      files,
    );
    expect(refs).toHaveLength(2);
    expect(refs[0]).toMatchObject({
      filePath: "crates/sapi/src/spawn.rs",
      startLine: 55,
      endLine: 58,
      highlightStart: 55,
      highlightEnd: 58,
      inReview: true,
    });
    expect(refs[1]).toMatchObject({
      filePath: "crates/sapi/src/spawn.rs",
      startLine: 75,
      endLine: 79,
      highlightStart: 77,
      highlightEnd: 77,
      inReview: true,
    });
  });

  it("resolves unambiguous basenames, Symbol (path), deleted files, and skips ambiguous basenames", () => {
    const refs = extractInlineCodeRefs(
      "Check CliRunner (cli.rs), old_hook (legacy.rs), and skip ambiguous mod.rs:1.",
      files,
    );
    expect(refs).toHaveLength(2);
    expect(refs[0]).toMatchObject({
      filePath: "crates/sapi/src/cli.rs",
      symbol: "CliRunner",
      startLine: 1,
      highlightStart: 2,
      inReview: true,
    });
    expect(refs[1]).toMatchObject({
      filePath: "crates/sapi/src/legacy.rs",
      symbol: "old_hook",
      highlightStart: 1,
      inReview: true,
    });
  });

  it("includes explicit out-of-diff references and deduplicates overlapping auto-detected lines", () => {
    const refs = extractInlineCodeRefs(
      "See crates/sapi/src/spawn.rs:55-58 and PoolSettings in crates/config/src/pool.rs.",
      files,
      [
        {
          file_path: "crates/config/src/pool.rs",
          symbol: "PoolSettings",
          start_line: 18,
          end_line: 21,
          snippet: "pub struct PoolSettings {\n  pub max_workers: usize,\n}",
        },
        {
          file_path: "crates/sapi/src/spawn.rs",
          start_line: 55,
          end_line: 58,
          snippet: "// explicit override",
        },
      ],
    );
    expect(refs).toHaveLength(2);
    expect(refs[0]).toMatchObject({
      filePath: "crates/config/src/pool.rs",
      symbol: "PoolSettings",
      startLine: 18,
      endLine: 21,
      inReview: false,
    });
    expect(refs[1]).toMatchObject({
      filePath: "crates/sapi/src/spawn.rs",
      snippet: "// explicit override",
      inReview: true,
    });
  });

  it("matches in-review Symbol in path, ignores plain prose words, rejects out-of-bounds lines, and canonicalizes suffix refs", () => {
    const symbolRefs = extractInlineCodeRefs(
      "Handle error in cli.rs and Open in cli.rs, then inspect CliRunner in cli.rs and `run` in cli.rs, skipping cli.rs:999.",
      files,
    );
    expect(symbolRefs).toHaveLength(2);
    expect(symbolRefs[0]).toMatchObject({
      filePath: "crates/sapi/src/cli.rs",
      symbol: "CliRunner",
      startLine: 1,
      highlightStart: 2,
      inReview: true,
    });
    expect(symbolRefs[1]).toMatchObject({
      filePath: "crates/sapi/src/cli.rs",
      symbol: "run",
      highlightStart: 6,
      inReview: true,
    });

    const canonicalRefs = extractInlineCodeRefs(
      "Check crates/sapi/src/cli.rs:2-4.",
      files,
      [
        {
          file_path: "cli.rs",
          symbol: "CliRunner",
          start_line: 2,
          end_line: 4,
          snippet: "pub struct CliRunner {",
        },
      ],
    );
    expect(canonicalRefs).toHaveLength(1);
    expect(canonicalRefs[0]).toMatchObject({
      filePath: "crates/sapi/src/cli.rs",
      symbol: "CliRunner",
      inReview: true,
    });
  });
});
