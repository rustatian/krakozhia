import { describe, expect, it } from "vitest";
import {
  applyReviewListStatusUpdate,
  buildCrossFileSymbolIndex,
  canApproveReviewRevision,
  canSyncReviewBranch,
  collectCompareStepSummaries,
  countCommentsByFile,
  createLatestRequestGuard,
  createReconnectRefreshTracker,
  extractInlineCodeRefs,
  findNewerReadyRevision,
  formatThreadReplyCount,
  getLatestOverviewRevision,
  groupFilesByFolder,
  normalizeCodeReferenceSnippet,
  normalizeEscapedNamespaces,
  orderReviewFiles,
  pairInterRevisionFiles,
  resolveOverviewDisplayMode,
  shouldFoldCommentSectionByDefault,
  shouldFoldThreadByDefault,
  splitAutoCodeTokens,
} from "./reviewUtils";
import type {
  Review,
  ReviewCommentThread,
  ReviewFile,
  ReviewRevisionInfo,
  ReviewSummaryResponse,
} from "../types";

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

describe("pairInterRevisionFiles", () => {
  it("pairs modified, added-in-both, unchanged, restored, deleted, omitted, and reverted files accurately", () => {
    const cases: Array<{
      name: string;
      rev1: ReviewFile[];
      rev2: ReviewFile[];
      want: {
        changeType: ReviewFile["change_type"];
        beforeContent: string;
        afterContent: string;
        addedLines: number;
        deletedLines: number;
        isUnchangedBetweenRevisions: boolean;
        omittedReason?: string;
      };
      targetPath: string;
    }> = [
      {
        name: "added_in_both_revs_with_removals_becomes_modified_with_exact_counts",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "runtime.rs",
            change_type: "added",
            added_lines: 4,
            deleted_lines: 0,
            before_content: "",
            after_content: "pub struct RuntimeHandle;\npub fn create() {}\npub fn old_only() {}\npub fn keep() {}\n",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "runtime.rs",
            change_type: "added",
            added_lines: 3,
            deleted_lines: 0,
            before_content: "",
            after_content: "pub fn create() {}\npub fn new_only() {}\npub fn keep() {}\n",
          }),
        ],
        targetPath: "runtime.rs",
        want: {
          changeType: "modified",
          beforeContent: "pub struct RuntimeHandle;\npub fn create() {}\npub fn old_only() {}\npub fn keep() {}\n",
          afterContent: "pub fn create() {}\npub fn new_only() {}\npub fn keep() {}\n",
          addedLines: 1,
          deletedLines: 2,
          isUnchangedBetweenRevisions: false,
        },
      },
      {
        name: "added_in_both_revs_identical_is_unchanged",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "lib.rs",
            change_type: "added",
            added_lines: 2,
            before_content: "",
            after_content: "pub fn a() {}\npub fn b() {}\n",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "lib.rs",
            change_type: "added",
            added_lines: 2,
            before_content: "",
            after_content: "pub fn a() {}\npub fn b() {}\n",
          }),
        ],
        targetPath: "lib.rs",
        want: {
          changeType: "modified",
          beforeContent: "pub fn a() {}\npub fn b() {}\n",
          afterContent: "pub fn a() {}\npub fn b() {}\n",
          addedLines: 0,
          deletedLines: 0,
          isUnchangedBetweenRevisions: true,
        },
      },
      {
        name: "deleted_in_rev1_then_restored_in_rev2_is_added",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "restored.rs",
            change_type: "deleted",
            before_content: "old\n",
            after_content: "",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "restored.rs",
            change_type: "modified",
            before_content: "old\n",
            after_content: "old\nnew\n",
          }),
        ],
        targetPath: "restored.rs",
        want: {
          changeType: "added",
          beforeContent: "",
          afterContent: "old\nnew\n",
          addedLines: 2,
          deletedLines: 0,
          isUnchangedBetweenRevisions: false,
        },
      },
      {
        name: "added_in_rev1_then_deleted_in_rev2_is_deleted",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "removed.rs",
            change_type: "added",
            before_content: "",
            after_content: "line1\nline2\n",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "removed.rs",
            change_type: "deleted",
            before_content: "base\n",
            after_content: "",
          }),
        ],
        targetPath: "removed.rs",
        want: {
          changeType: "deleted",
          beforeContent: "line1\nline2\n",
          afterContent: "",
          addedLines: 0,
          deletedLines: 2,
          isUnchangedBetweenRevisions: false,
        },
      },
      {
        name: "omitted_lockfile_with_identical_after_sha_is_unchanged",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1153,
            deleted_lines: 4,
            before_content: "",
            after_content: "",
            after_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            omitted_reason: "lockfile",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1153,
            deleted_lines: 4,
            before_content: "",
            after_content: "",
            after_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            omitted_reason: "lockfile",
          }),
        ],
        targetPath: "Cargo.lock",
        want: {
          changeType: "modified",
          beforeContent: "",
          afterContent: "",
          addedLines: 0,
          deletedLines: 0,
          isUnchangedBetweenRevisions: true,
          omittedReason: "lockfile",
        },
      },
      {
        name: "omitted_lockfile_with_different_after_sha_is_changed_even_when_counts_match",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 10,
            deleted_lines: 2,
            before_content: "",
            after_content: "",
            after_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            omitted_reason: "lockfile",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 10,
            deleted_lines: 2,
            before_content: "",
            after_content: "",
            after_sha: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            omitted_reason: "lockfile",
          }),
        ],
        targetPath: "Cargo.lock",
        want: {
          changeType: "modified",
          beforeContent: "",
          afterContent: "",
          addedLines: 0,
          deletedLines: 0,
          isUnchangedBetweenRevisions: false,
          omittedReason: "lockfile",
        },
      },
      {
        name: "legacy_omitted_lockfile_without_sha_matching_stats_is_unchanged",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1153,
            deleted_lines: 4,
            before_content: "",
            after_content: "",
            omitted_reason: "lockfile",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1153,
            deleted_lines: 4,
            before_content: "",
            after_content: "",
            omitted_reason: "lockfile",
          }),
        ],
        targetPath: "Cargo.lock",
        want: {
          changeType: "modified",
          beforeContent: "",
          afterContent: "",
          addedLines: 0,
          deletedLines: 0,
          isUnchangedBetweenRevisions: true,
          omittedReason: "lockfile",
        },
      },
      {
        name: "legacy_omitted_lockfile_without_sha_differing_stats_is_changed",
        rev1: [
          makeFile({
            id: 1,
            revision: 1,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1153,
            deleted_lines: 4,
            before_content: "",
            after_content: "",
            omitted_reason: "lockfile",
          }),
        ],
        rev2: [
          makeFile({
            id: 2,
            revision: 2,
            path: "Cargo.lock",
            change_type: "modified",
            added_lines: 1160,
            deleted_lines: 5,
            before_content: "",
            after_content: "",
            omitted_reason: "lockfile",
          }),
        ],
        targetPath: "Cargo.lock",
        want: {
          changeType: "modified",
          beforeContent: "",
          afterContent: "",
          addedLines: 0,
          deletedLines: 0,
          isUnchangedBetweenRevisions: false,
          omittedReason: "lockfile",
        },
      },
      {
        name: "new_file_in_rev2_only_computes_diff_against_base",
        rev1: [],
        rev2: [
          makeFile({
            id: 7,
            revision: 2,
            path: "new_in_v2.go",
            change_type: "modified",
            before_content: "orig\n",
            after_content: "orig\nchanged\n",
          }),
        ],
        targetPath: "new_in_v2.go",
        want: {
          changeType: "modified",
          beforeContent: "orig\n",
          afterContent: "orig\nchanged\n",
          addedLines: 1,
          deletedLines: 0,
          isUnchangedBetweenRevisions: false,
        },
      },
      {
        name: "reverted_modified_file_flips_back_to_base",
        rev1: [
          makeFile({
            id: 3,
            revision: 1,
            path: "reverted_mod.go",
            change_type: "modified",
            before_content: "base\n",
            after_content: "temp1\ntemp2\n",
          }),
        ],
        rev2: [],
        targetPath: "reverted_mod.go",
        want: {
          changeType: "modified",
          beforeContent: "temp1\ntemp2\n",
          afterContent: "base\n",
          addedLines: 1,
          deletedLines: 2,
          isUnchangedBetweenRevisions: false,
        },
      },
      {
        name: "reverted_added_file_is_deleted",
        rev1: [
          makeFile({
            id: 4,
            revision: 1,
            path: "reverted_add.go",
            change_type: "added",
            before_content: "",
            after_content: "newfile\n",
          }),
        ],
        rev2: [],
        targetPath: "reverted_add.go",
        want: {
          changeType: "deleted",
          beforeContent: "newfile\n",
          afterContent: "",
          addedLines: 0,
          deletedLines: 1,
          isUnchangedBetweenRevisions: false,
        },
      },
    ];

    for (const tc of cases) {
      const pairs = pairInterRevisionFiles(tc.rev1, tc.rev2);
      const got = pairs.find((p) => p.path === tc.targetPath);
      expect(got, tc.name).toBeDefined();
      expect(got?.changeType, tc.name).toBe(tc.want.changeType);
      expect(got?.beforeContent, tc.name).toBe(tc.want.beforeContent);
      expect(got?.afterContent, tc.name).toBe(tc.want.afterContent);
      expect(got?.addedLines, tc.name).toBe(tc.want.addedLines);
      expect(got?.deletedLines, tc.name).toBe(tc.want.deletedLines);
      expect(got?.isUnchangedBetweenRevisions, tc.name).toBe(
        tc.want.isUnchangedBetweenRevisions,
      );
      if (tc.want.omittedReason !== undefined) {
        expect(got?.omittedReason, tc.name).toBe(tc.want.omittedReason);
      }
    }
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

  it("resolves cross-file symbols automatically while skipping same-file, ambiguous, and header declarations", () => {
    const crossFiles: ReviewFile[] = [
      makeFile({
        path: "crates/sapi/src/spawn.rs",
        after_content: [
          "pub fn spawn_php_thread(config: PhpThreadConfig) {",
          "    let _ = fatal_error_recorded();",
          "}",
          "pub fn shared_helper() {}",
        ].join("\n"),
      }),
      makeFile({
        path: "crates/sapi/src/runtime.rs",
        after_content: [
          "pub struct PhpThreadConfig {",
          "    pub name: String,",
          "}",
          "pub fn fatal_error_recorded() -> bool {",
          "    false",
          "}",
          "pub fn shared_helper() {}",
        ].join("\n"),
      }),
      makeFile({
        path: "crates/sapi/module.h",
        after_content: "bool rapira_take_had_fatal(void);\n",
      }),
      makeFile({
        path: "crates/sapi/module.c",
        after_content: [
          "bool rapira_take_had_fatal(void) {",
          "    bool v = rapira_had_fatal;",
          "    rapira_had_fatal = false;",
          "    return v;",
          "}",
        ].join("\n"),
      }),
      makeFile({
        path: "internal/server/server.go",
        after_content: "func (s *Server) ShutdownNow() {\n    close(s.done)\n}\n",
      }),
    ];

    const symbolIndex = buildCrossFileSymbolIndex(crossFiles);
    const refs = extractInlineCodeRefs(
      "Calls fatal_error_recorded(), rapira_take_had_fatal(), and `Server.ShutdownNow()` inside spawn_php_thread() while ignoring shared_helper() and Engine::drop().",
      crossFiles,
      [
        {
          file_path: "crates/config/src/pool.rs",
          symbol: "PoolSettings",
          start_line: 10,
          end_line: 12,
          snippet: "pub struct PoolSettings {}",
        },
      ],
      {
        currentFilePath: "crates/sapi/src/spawn.rs",
        symbolIndex,
      },
    );

    expect(refs.map((r) => [r.symbol, r.filePath, r.startLine, r.inReview])).toEqual([
      ["PoolSettings", "crates/config/src/pool.rs", 10, false],
      ["fatal_error_recorded", "crates/sapi/src/runtime.rs", 4, true],
      ["rapira_take_had_fatal", "crates/sapi/module.c", 1, true],
      ["Server.ShutdownNow", "internal/server/server.go", 1, true],
    ]);
  });

  it("handles URLs, regex braces, Rust generic trait impls, and single-line Go/TS declarations without over-capturing", () => {
    const files: ReviewFile[] = [
      makeFile({
        path: "internal/cfg/cfg.go",
        after_content: [
          "func Ping() string { return \"https://example.com\" }",
          "const MaxRetries = 5",
          "type ReviewID string",
          "const (",
          "    FlagA = 1",
          "    FlagB = 2",
          ")",
          "type EngineSettings struct {",
          "    Workers int",
          "}",
          "func (s *EngineSettings) ShutdownNow() {}",
        ].join("\n"),
      }),
      makeFile({
        path: "web/src/lib/constants.ts",
        after_content: [
          "const BRACE_RE = /{foo}/g;",
          "export const MAX_ITEMS: number = 12",
          "export type ItemID = string",
          "export function nextHelper() {",
          "  return 1;",
          "}",
        ].join("\n"),
      }),
      makeFile({
        path: "crates/core/src/wrapper.rs",
        after_content: [
          "impl<'a, T: Send> MyTrait<'a, T> for Wrapper<T> {",
          "    fn execute(&self) {}",
          "}",
          "impl Other {",
          "    fn execute(&self) {}",
          "}",
        ].join("\n"),
      }),
      makeFile({
        path: "crates/core/header_only.h",
        after_content: "int header_only_fn(int a);\n",
      }),
    ];

    const symbolIndex = buildCrossFileSymbolIndex(files);
    expect(symbolIndex.get("MaxRetries")?.[0]).toMatchObject({
      line: 2,
      endLine: 2,
      snippet: "const MaxRetries = 5",
    });
    expect(symbolIndex.get("ReviewID")?.[0]).toMatchObject({
      line: 3,
      endLine: 3,
      snippet: "type ReviewID string",
    });
    expect(symbolIndex.get("FlagA")).toBeUndefined();
    expect(symbolIndex.get("EngineSettings")?.[0]).toMatchObject({
      line: 8,
      endLine: 10,
    });
    expect(symbolIndex.get("MAX_ITEMS")?.[0]).toMatchObject({
      line: 2,
      endLine: 2,
      snippet: "export const MAX_ITEMS: number = 12",
    });
    expect(symbolIndex.get("ItemID")?.[0]).toMatchObject({
      line: 3,
      endLine: 3,
      snippet: "export type ItemID = string",
    });
    expect(symbolIndex.get("Wrapper::execute")?.[0]).toMatchObject({
      line: 2,
      filePath: "crates/core/src/wrapper.rs",
    });

    // General comment (no currentFilePath), qualified disambiguation, header-only fallback,
    // and explicit ref with start_line=0 deduplicating auto-detected cross-file symbol.
    const refs = extractInlineCodeRefs(
      "Uses EngineSettings, `EngineSettings.ShutdownNow()`, execute(), Wrapper::execute(), MAX_ITEMS, header_only_fn(), and ambiguous execute().",
      files,
      [
        {
          file_path: "internal/cfg/cfg.go",
          symbol: "EngineSettings",
          start_line: 0,
          end_line: 0,
          snippet: "type EngineSettings struct { Workers int }",
        },
      ],
      { symbolIndex },
    );

    expect(refs.map((r) => [r.symbol, r.filePath, r.startLine])).toEqual([
      ["EngineSettings", "internal/cfg/cfg.go", 0],
      ["EngineSettings.ShutdownNow", "internal/cfg/cfg.go", 11],
      ["Wrapper::execute", "crates/core/src/wrapper.rs", 2],
      ["MAX_ITEMS", "web/src/lib/constants.ts", 2],
      ["header_only_fn", "crates/core/header_only.h", 1],
    ]);
  });
});

describe("splitAutoCodeTokens", () => {
  it("highlights methods, constants, scoped symbols, and camelCase types while keeping prose and URLs plain", () => {
    const segs = splitAutoCodeTokens(
      "Calls fatal_error_recorded() and rapira_take_had_fatal() with DEFAULT_STACK_SIZE, CycleAction::Continue, and PhpThreadConfig before checking https://example.com/my_path/FooBar.",
    );
    const codeTokens = segs.filter((s) => s.code).map((s) => s.text);
    expect(codeTokens).toEqual([
      "fatal_error_recorded()",
      "rapira_take_had_fatal()",
      "DEFAULT_STACK_SIZE",
      "CycleAction::Continue",
      "PhpThreadConfig",
    ]);
    expect(segs.some((s) => !s.code && s.text.includes("https://example.com/my_path/FooBar"))).toBe(true);
  });

  it("does not break file names containing underscores or camelCase mid-token", () => {
    const segs = splitAutoCodeTokens("Edit ReviewWorkspace.tsx, go.mod, index.php, and my_mod.rs before spawn.rs:5.");
    expect(segs.filter((s) => s.code)).toEqual([]);
  });

  it("keeps abbreviations like e.g. plain and strips trailing periods from field access", () => {
    const segs = splitAutoCodeTokens("Updates config.name. For plugins, e.g., Temporal, pass expected_threads: 2.");
    expect(segs.filter((s) => s.code).map((s) => s.text)).toEqual([
      "config.name",
      "expected_threads",
    ]);
  });

  it("scans long unbroken strings and padded C lines without regex backtracking delays", () => {
    const t0 = performance.now();
    const longSegs = splitAutoCodeTokens(`A${"a".repeat(20000)}!`);
    const longIndex = buildCrossFileSymbolIndex([
      makeFile({
        path: "crates/sapi/module.c",
        after_content: `int ${" ".repeat(20000)}();\n`,
      }),
    ]);
    const elapsedMs = performance.now() - t0;
    expect(longSegs.filter((s) => s.code)).toEqual([]);
    expect(longIndex.size).toBe(0);
    expect(elapsedMs).toBeLessThan(200);
  });
});

describe("normalizeCodeReferenceSnippet", () => {
  it.each<{
    name: string;
    input: string;
    expected: string;
  }>([
    {
      name: "unescapes double-escaped multi-line Go snippet with comment apostrophe and double quotes",
      input:
        '\\t\\t// might be nil if the user didn\'t set the metrics\\n\\t\\tif p.temporal.tallyCloser != nil {\\n\\t\\t\\tif err := p.temporal.tallyCloser.Close(); err != nil {\\n\\t\\t\\t\\tp.log.Error("failed to close tally metrics", "error", err)\\n\\t\\t\\t}\\n\\t\\t}',
      expected: [
        "\t\t// might be nil if the user didn't set the metrics",
        "\t\tif p.temporal.tallyCloser != nil {",
        "\t\t\tif err := p.temporal.tallyCloser.Close(); err != nil {",
        '\t\t\t\tp.log.Error("failed to close tally metrics", "error", err)',
        "\t\t\t}",
        "\t\t}",
      ].join("\n"),
    },
    {
      name: "preserves string and char escapes inside double-escaped snippet",
      input: '\\tfmt.Printf("hi\\n")\\n\\tif ch == \'\\n\' { return }',
      expected: '\tfmt.Printf("hi\\n")\n\tif ch == \'\\n\' { return }',
    },
    {
      name: "unescapes double-escaped Windows CRLF sequences",
      input: "line1\\r\\n\\tline2\\r\\n",
      expected: "line1\n\tline2",
    },
    {
      name: "unescapes single-line snippet with leading escaped tab",
      input: "\\treturn err",
      expected: "\treturn err",
    },
    {
      name: "keeps legitimate single-line string escapes unchanged",
      input: 'fmt.Printf("hello\\tworld\\n")',
      expected: 'fmt.Printf("hello\\tworld\\n")',
    },
    {
      name: "keeps already multi-line snippet unchanged",
      input: '\tif ok {\n\t\tfmt.Printf("hi\\n")\n\t}',
      expected: '\tif ok {\n\t\tfmt.Printf("hi\\n")\n\t}',
    },
  ])("$name", ({ input, expected }) => {
    expect(normalizeCodeReferenceSnippet(input)).toBe(expected);
  });

  it("normalizes double-escaped explicit references in extractInlineCodeRefs", () => {
    const refs = extractInlineCodeRefs("See `Plugin.Stop`", [], [
      {
        file_path: "plugin.go",
        symbol: "Plugin.Stop",
        start_line: 327,
        end_line: 332,
        snippet: '\\t\\tif ok {\\n\\t\\t\\tclose(ch)\\n\\t\\t}',
      },
    ]);
    expect(refs).toHaveLength(1);
    expect(refs[0].snippet).toBe("\t\tif ok {\n\t\t\tclose(ch)\n\t\t}");
  });
});

describe("extractInlineCodeRefs dotted symbol matching", () => {
  const goAndRustFiles: ReviewFile[] = [
    makeFile({
      path: "statsd_reporter.go",
      after_content: [
        "package rrtemporal",
        "func report(statter Statter) {",
        '    statter.Gauge("k", 1, 1.0)',
        "}",
      ].join("\n"),
    }),
    makeFile({
      path: "metrics.go",
      after_content: [
        "package rrtemporal",
        "type tallyMetricsHandler struct{}",
        "func (h tallyMetricsHandler) Gauge(name string) {}",
        "func initMetrics() {}",
        "type Server struct{}",
        "func (s *Server) ShutdownNow() {}",
      ].join("\n"),
    }),
    makeFile({
      path: "crates/core/src/wrapper.rs",
      after_content: [
        "impl Wrapper {",
        "    pub fn execute(&self) {}",
        "}",
      ].join("\n"),
    }),
    makeFile({
      path: "crates/core/src/caller.rs",
      after_content: "pub fn run() {}",
    }),
  ];

  const symbolIndex = buildCrossFileSymbolIndex(goAndRustFiles);

  it.each<{
    name: string;
    body: string;
    currentFilePath: string;
    expectedSymbols: Array<string | undefined>;
  }>([
    {
      name: "does not link statter.Gauge to unrelated tallyMetricsHandler.Gauge",
      body: "Calls `statter.Gauge` directly.",
      currentFilePath: "statsd_reporter.go",
      expectedSymbols: [],
    },
    {
      name: "does not link other::execute to Wrapper::execute",
      body: "Calls `other::execute` here.",
      currentFilePath: "crates/core/src/caller.rs",
      expectedSymbols: [],
    },
    {
      name: "links pkg.initMetrics to top-level unqualified initMetrics declaration",
      body: "Delegates to `pkg.initMetrics`.",
      currentFilePath: "statsd_reporter.go",
      expectedSymbols: ["initMetrics"],
    },
    {
      name: "links lowercase server.ShutdownNow to matching receiver type Server.ShutdownNow",
      body: "Calls `server.ShutdownNow` on exit.",
      currentFilePath: "statsd_reporter.go",
      expectedSymbols: ["Server.ShutdownNow"],
    },
  ])("$name", ({ body, currentFilePath, expectedSymbols }) => {
    const refs = extractInlineCodeRefs(body, goAndRustFiles, undefined, {
      currentFilePath,
      symbolIndex,
    });
    expect(refs.map((r) => r.symbol)).toEqual(expectedSymbols);
  });
});

function makeRevInfo(
  revision: number,
  status: "draft" | "ready" = "ready",
  stepSummaryMD = "",
): ReviewRevisionInfo {
  return {
    revision,
    head_sha: `sha${revision}0000`,
    status,
    step_summary_md: stepSummaryMD,
    created_at: `2026-12-11T10:0${revision}:00Z`,
  };
}

describe("getLatestOverviewRevision", () => {
  it.each<{
    name: string;
    revisions: ReviewRevisionInfo[];
    fallback: number;
    want: number;
  }>([
    {
      name: "picks_highest_ready_revision",
      revisions: [makeRevInfo(1, "ready"), makeRevInfo(5, "ready"), makeRevInfo(6, "ready")],
      fallback: 6,
      want: 6,
    },
    {
      name: "ignores_newer_draft_when_ready_exists",
      revisions: [makeRevInfo(1, "ready"), makeRevInfo(5, "ready"), makeRevInfo(6, "draft")],
      fallback: 6,
      want: 5,
    },
    {
      name: "falls_back_when_only_drafts_exist",
      revisions: [makeRevInfo(1, "draft")],
      fallback: 1,
      want: 1,
    },
    {
      name: "uses_max_revision_when_fallback_is_zero",
      revisions: [makeRevInfo(1, "draft"), makeRevInfo(2, "draft")],
      fallback: 0,
      want: 2,
    },
  ])("$name", ({ revisions, fallback, want }) => {
    expect(getLatestOverviewRevision(revisions, fallback)).toBe(want);
  });
});

describe("collectCompareStepSummaries", () => {
  it.each<{
    name: string;
    revisions: ReviewRevisionInfo[];
    fromRevision: number;
    toRevision: number;
    want: Array<{ fromRevision: number; toRevision: number; stepSummaryMD: string }>;
  }>([
    {
      name: "single_adjacent_step",
      revisions: [
        makeRevInfo(5, "ready", "Step 5"),
        makeRevInfo(6, "ready", "Fixed edge case in compare."),
      ],
      fromRevision: 5,
      toRevision: 6,
      want: [{ fromRevision: 5, toRevision: 6, stepSummaryMD: "Fixed edge case in compare." }],
    },
    {
      name: "multi_step_chronological",
      revisions: [
        makeRevInfo(3, "ready", "Step 3"),
        makeRevInfo(4, "ready", "Step 4 change."),
        makeRevInfo(5, "ready", "Step 5 change."),
        makeRevInfo(6, "ready", "Step 6 change."),
      ],
      fromRevision: 3,
      toRevision: 6,
      want: [
        { fromRevision: 3, toRevision: 4, stepSummaryMD: "Step 4 change." },
        { fromRevision: 4, toRevision: 5, stepSummaryMD: "Step 5 change." },
        { fromRevision: 5, toRevision: 6, stepSummaryMD: "Step 6 change." },
      ],
    },
    {
      name: "skips_abandoned_empty_draft_in_middle",
      revisions: [
        makeRevInfo(3, "ready", "Step 3"),
        makeRevInfo(4, "draft", ""),
        makeRevInfo(5, "ready", "Combined step after draft."),
        makeRevInfo(6, "ready", "Step 6 change."),
      ],
      fromRevision: 3,
      toRevision: 6,
      want: [
        { fromRevision: 3, toRevision: 5, stepSummaryMD: "Combined step after draft." },
        { fromRevision: 5, toRevision: 6, stepSummaryMD: "Step 6 change." },
      ],
    },
    {
      name: "legacy_empty_step_summary_preserved_on_ready_revision",
      revisions: [makeRevInfo(5, "ready", ""), makeRevInfo(6, "ready", "")],
      fromRevision: 5,
      toRevision: 6,
      want: [{ fromRevision: 5, toRevision: 6, stepSummaryMD: "" }],
    },
  ])("$name", ({ revisions, fromRevision, toRevision, want }) => {
    const got = collectCompareStepSummaries(revisions, fromRevision, toRevision);
    expect(
      got.map((s) => ({
        fromRevision: s.fromRevision,
        toRevision: s.toRevision,
        stepSummaryMD: s.stepSummaryMD,
      })),
    ).toEqual(want);
  });
});

describe("resolveOverviewDisplayMode", () => {
  const revisions6: ReviewRevisionInfo[] = [
    makeRevInfo(1, "ready", ""),
    makeRevInfo(2, "ready", "Step 2"),
    makeRevInfo(3, "ready", "Step 3"),
    makeRevInfo(4, "ready", "Step 4"),
    makeRevInfo(5, "ready", "Step 5"),
    makeRevInfo(6, "ready", "Step 6"),
  ];

  it.each<{
    name: string;
    revisions: ReviewRevisionInfo[];
    currentRevision: number;
    compareRevision: number;
    fallbackLatestRevision: number;
    currentStepSummaryMD?: string;
    want: ReturnType<typeof resolveOverviewDisplayMode>;
  }>([
    {
      name: "single_rev_1_draft_shows_base_latest",
      revisions: [makeRevInfo(1, "draft", "")],
      currentRevision: 1,
      compareRevision: 0,
      fallbackLatestRevision: 1,
      want: { kind: "base_latest", latestRevision: 1 },
    },
    {
      name: "single_rev_1_ready_shows_base_latest",
      revisions: [makeRevInfo(1, "ready", "")],
      currentRevision: 1,
      compareRevision: 0,
      fallbackLatestRevision: 1,
      want: { kind: "base_latest", latestRevision: 1 },
    },
    {
      name: "base_to_latest_ready_rev_6_shows_base_latest",
      revisions: revisions6,
      currentRevision: 6,
      compareRevision: 0,
      fallbackLatestRevision: 6,
      want: { kind: "base_latest", latestRevision: 6 },
    },
    {
      name: "base_to_rev_5_when_rev_6_is_draft_shows_base_latest",
      revisions: [...revisions6.slice(0, 5), makeRevInfo(6, "draft", "")],
      currentRevision: 5,
      compareRevision: 0,
      fallbackLatestRevision: 6,
      want: { kind: "base_latest", latestRevision: 5 },
    },
    {
      name: "base_to_draft_rev_6_newer_than_ready_rev_5_shows_base_latest",
      revisions: [...revisions6.slice(0, 5), makeRevInfo(6, "draft", "")],
      currentRevision: 6,
      compareRevision: 0,
      fallbackLatestRevision: 6,
      want: { kind: "base_latest", latestRevision: 5 },
    },
    {
      name: "compare_rev_5_to_rev_6_shows_compare_one_step",
      revisions: revisions6,
      currentRevision: 6,
      compareRevision: 5,
      fallbackLatestRevision: 6,
      want: {
        kind: "compare",
        fromRevision: 5,
        toRevision: 6,
        steps: [
          {
            fromRevision: 5,
            toRevision: 6,
            headSHA: "sha60000",
            stepSummaryMD: "Step 6",
          },
        ],
      },
    },
    {
      name: "compare_rev_3_to_rev_6_shows_compare_three_steps",
      revisions: revisions6,
      currentRevision: 6,
      compareRevision: 3,
      fallbackLatestRevision: 6,
      want: {
        kind: "compare",
        fromRevision: 3,
        toRevision: 6,
        steps: [
          { fromRevision: 3, toRevision: 4, headSHA: "sha40000", stepSummaryMD: "Step 4" },
          { fromRevision: 4, toRevision: 5, headSHA: "sha50000", stepSummaryMD: "Step 5" },
          { fromRevision: 5, toRevision: 6, headSHA: "sha60000", stepSummaryMD: "Step 6" },
        ],
      },
    },
    {
      name: "compare_rev_3_to_rev_6_with_abandoned_empty_draft_rev_4",
      revisions: [
        makeRevInfo(3, "ready", "Step 3"),
        makeRevInfo(4, "draft", ""),
        makeRevInfo(5, "ready", "Step 5"),
        makeRevInfo(6, "ready", "Step 6"),
      ],
      currentRevision: 6,
      compareRevision: 3,
      fallbackLatestRevision: 6,
      want: {
        kind: "compare",
        fromRevision: 3,
        toRevision: 6,
        steps: [
          { fromRevision: 3, toRevision: 5, headSHA: "sha50000", stepSummaryMD: "Step 5" },
          { fromRevision: 5, toRevision: 6, headSHA: "sha60000", stepSummaryMD: "Step 6" },
        ],
      },
    },
    {
      name: "compare_rev_1_to_draft_rev_3_preserves_ready_step_range",
      revisions: [
        makeRevInfo(1, "ready", ""),
        makeRevInfo(2, "ready", "Step 2"),
        makeRevInfo(3, "draft", ""),
      ],
      currentRevision: 3,
      compareRevision: 1,
      fallbackLatestRevision: 3,
      want: {
        kind: "compare",
        fromRevision: 1,
        toRevision: 3,
        steps: [
          { fromRevision: 1, toRevision: 2, headSHA: "sha20000", stepSummaryMD: "Step 2" },
        ],
      },
    },
    {
      name: "compare_rev_5_to_rev_6_legacy_empty_step_summary",
      revisions: [makeRevInfo(5, "ready", ""), makeRevInfo(6, "ready", "")],
      currentRevision: 6,
      compareRevision: 5,
      fallbackLatestRevision: 6,
      want: {
        kind: "compare",
        fromRevision: 5,
        toRevision: 6,
        steps: [
          { fromRevision: 5, toRevision: 6, headSHA: "sha60000", stepSummaryMD: "" },
        ],
      },
    },
    {
      name: "base_to_rev_4_historical_when_rev_6_is_latest",
      revisions: revisions6,
      currentRevision: 4,
      compareRevision: 0,
      fallbackLatestRevision: 6,
      want: {
        kind: "base_historical",
        latestRevision: 6,
        previousRevision: 3,
        stepSummaryMD: "Step 4",
      },
    },
    {
      name: "base_to_rev_1_historical_when_rev_6_is_latest",
      revisions: revisions6,
      currentRevision: 1,
      compareRevision: 0,
      fallbackLatestRevision: 6,
      want: {
        kind: "base_historical",
        latestRevision: 6,
        previousRevision: 0,
        stepSummaryMD: "",
      },
    },
    {
      name: "compare_rev_3_to_rev_4_when_rev_6_is_latest",
      revisions: revisions6,
      currentRevision: 4,
      compareRevision: 3,
      fallbackLatestRevision: 6,
      want: {
        kind: "compare",
        fromRevision: 3,
        toRevision: 4,
        steps: [
          { fromRevision: 3, toRevision: 4, headSHA: "sha40000", stepSummaryMD: "Step 4" },
        ],
      },
    },
  ])("$name", ({ revisions, currentRevision, compareRevision, fallbackLatestRevision, currentStepSummaryMD, want }) => {
    expect(
      resolveOverviewDisplayMode({
        revisions,
        currentRevision,
        compareRevision,
        fallbackLatestRevision,
        currentStepSummaryMD,
      }),
    ).toEqual(want);
  });
});

describe("normalizeEscapedNamespaces", () => {
  it.each<{
    name: string;
    input: string;
    want: string;
  }>([
    {
      name: "quadruple_backslashes_in_diagram_group_title",
      input: "Temporal\\\\\\\\Internal\\\\\\\\Bridge Runtime Lifecycle (rapira serve)",
      want: "Temporal\\Internal\\Bridge Runtime Lifecycle (rapira serve)",
    },
    {
      name: "double_backslashes_in_multi_segment_namespace",
      input: "Temporal\\\\Internal\\\\Bridge\\\\Runtime",
      want: "Temporal\\Internal\\Bridge\\Runtime",
    },
    {
      name: "double_backslashes_in_global_php_exception_classes",
      input: "Registers `BridgeException` (`\\\\RuntimeException`) and `DeadlockError` (`\\\\Error`)",
      want: "Registers `BridgeException` (`\\RuntimeException`) and `DeadlockError` (`\\Error`)",
    },
    {
      name: "leading_backslash_and_snake_case_function_call",
      input: "Calls `\\\\Rapira\\\\handle_request()`",
      want: "Calls `\\Rapira\\handle_request()`",
    },
    {
      name: "leading_backslash_multi_segment_class_constant",
      input: "class_exists(`\\\\Temporal\\\\Internal\\\\Bridge\\\\BridgeException::class`)",
      want: "class_exists(`\\Temporal\\Internal\\Bridge\\BridgeException::class`)",
    },
    {
      name: "three_plus_segment_namespace_with_lowercase_function",
      input: "Temporal\\\\Internal\\\\resolve",
      want: "Temporal\\Internal\\resolve",
    },
    {
      name: "mixed_double_and_single_separators",
      input: "Temporal\\\\Internal\\Bridge",
      want: "Temporal\\Internal\\Bridge",
    },
    {
      name: "possessive_apostrophe_before_namespace",
      input: "rapira serve's Temporal\\\\Internal\\\\Bridge",
      want: "rapira serve's Temporal\\Internal\\Bridge",
    },
    {
      name: "backtick_possessive_apostrophe_before_namespace",
      input: "Under `rapira serve`'s `Temporal\\\\\\\\Internal\\\\\\\\Bridge`",
      want: "Under `rapira serve`'s `Temporal\\Internal\\Bridge`",
    },
    {
      name: "lone_quote_inside_backticks_does_not_block_later_namespaces",
      input: 'The `"` char and `Temporal\\\\\\\\Internal\\\\\\\\Bridge` and `"` char',
      want: 'The `"` char and `Temporal\\Internal\\Bridge` and `"` char',
    },
    {
      name: "fenced_code_blocks_preserved_verbatim",
      input:
        'Summary:\n```c\nINIT_NS_CLASS_ENTRY(ce, "Temporal\\\\Internal\\\\Bridge", "Runtime");\n// Temporal\\\\Internal\\\\Bridge\n```\nDone.',
      want:
        'Summary:\n```c\nINIT_NS_CLASS_ENTRY(ce, "Temporal\\\\Internal\\\\Bridge", "Runtime");\n// Temporal\\\\Internal\\\\Bridge\n```\nDone.',
    },
    {
      name: "double_quoted_string_literals_preserved",
      input: 'INIT_NS_CLASS_ENTRY(ce, "Temporal\\\\Internal\\\\Bridge", "Runtime")',
      want: 'INIT_NS_CLASS_ENTRY(ce, "Temporal\\\\Internal\\\\Bridge", "Runtime")',
    },
    {
      name: "single_quoted_string_literals_inside_backticks_preserved",
      input: "`class_exists('Temporal\\\\Internal\\\\Bridge\\\\Runtime')`",
      want: "`class_exists('Temporal\\\\Internal\\\\Bridge\\\\Runtime')`",
    },
    {
      name: "single_quoted_literal_starting_with_s_inside_backticks_preserved",
      input: "`echo 's Temporal\\\\Internal\\\\Bridge'`",
      want: "`echo 's Temporal\\\\Internal\\\\Bridge'`",
    },
    {
      name: "windows_unc_lowercase_preserved",
      input: "\\\\server\\share\\file",
      want: "\\\\server\\share\\file",
    },
    {
      name: "windows_unc_pascalcase_preserved",
      input: "\\\\Server\\Share\\file",
      want: "\\\\Server\\Share\\file",
    },
    {
      name: "windows_unc_mixed_case_preserved",
      input: "\\\\Server\\share\\file",
      want: "\\\\Server\\share\\file",
    },
    {
      name: "windows_drive_path_preserved",
      input: "C:\\\\Users\\\\Alice\\\\file.txt",
      want: "C:\\\\Users\\\\Alice\\\\file.txt",
    },
    {
      name: "regex_lower_escapes_preserved",
      input: "\\\\d+\\\\s+\\\\w+",
      want: "\\\\d+\\\\s+\\\\w+",
    },
    {
      name: "regex_upper_escapes_preserved",
      input: "\\\\S+\\\\D+\\\\W+",
      want: "\\\\S+\\\\D+\\\\W+",
    },
    {
      name: "uppercase_macro_and_token_names_preserved",
      input: "\\\\EOF and \\\\NULL and \\\\U0001F600",
      want: "\\\\EOF and \\\\NULL and \\\\U0001F600",
    },
    {
      name: "escaped_newlines_and_tabs_preserved",
      input: "foo\\\\nbar and Title\\\\nDetail and Hello\\\\tworld and a \\\\ b",
      want: "foo\\\\nbar and Title\\\\nDetail and Hello\\\\tworld and a \\\\ b",
    },
    {
      name: "already_clean_single_backslash_namespaces_unchanged",
      input: "Temporal\\Internal\\Bridge and \\RuntimeException",
      want: "Temporal\\Internal\\Bridge and \\RuntimeException",
    },
  ])("$name", ({ input, want }) => {
    expect(normalizeEscapedNamespaces(input)).toBe(want);
  });
});

function makeSummary(overrides: Partial<ReviewSummaryResponse>): ReviewSummaryResponse {
  return {
    id: "rev_1",
    project: "krakozhia",
    title: "feat: first review",
    branch: "feat/one",
    base_ref: "main",
    base_sha: "aaa111",
    status: "open",
    current_revision: 1,
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T10:00:00Z",
    url: "https://kb.example.com/reviews/rev_1",
    file_count: 1,
    added_lines: 10,
    deleted_lines: 2,
    open_comment_count: 0,
    latest_revision_status: "ready",
    ...overrides,
  };
}

describe("applyReviewListStatusUpdate", () => {
  const baseRows: ReviewSummaryResponse[] = [
    makeSummary({ id: "rev_a", status: "open", updated_at: "2026-12-10T10:00:00Z" }),
    makeSummary({ id: "rev_b", status: "approved", updated_at: "2026-12-10T11:00:00Z" }),
  ];

  it.each<{
    name: string;
    rows: ReviewSummaryResponse[];
    updated: Pick<Review, "id" | "status" | "updated_at">;
    statusFilter: string;
    want: Array<{ id: string; status: Review["status"]; updated_at: string }>;
  }>([
    {
      name: "active_filter_removes_archived_review",
      rows: baseRows,
      updated: { id: "rev_a", status: "archived", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "",
      want: [{ id: "rev_b", status: "approved", updated_at: "2026-12-10T11:00:00Z" }],
    },
    {
      name: "named_status_filter_removes_mismatched_review",
      rows: [baseRows[0], baseRows[1]],
      updated: { id: "rev_b", status: "archived", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "approved",
      want: [{ id: "rev_a", status: "open", updated_at: "2026-12-10T10:00:00Z" }],
    },
    {
      name: "archived_filter_removes_reopened_review",
      rows: [
        makeSummary({ id: "rev_arch", status: "archived", updated_at: "2026-12-10T09:00:00Z" }),
        makeSummary({ id: "rev_keep", status: "archived", updated_at: "2026-12-10T08:00:00Z" }),
      ],
      updated: { id: "rev_arch", status: "open", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "archived",
      want: [{ id: "rev_keep", status: "archived", updated_at: "2026-12-10T08:00:00Z" }],
    },
    {
      name: "named_status_filter_keeps_matching_review_updated_in_place",
      rows: [baseRows[0]],
      updated: { id: "rev_a", status: "open", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "open",
      want: [{ id: "rev_a", status: "open", updated_at: "2026-12-11T12:00:00Z" }],
    },
    {
      name: "all_filter_updates_status_and_timestamp_in_place",
      rows: baseRows,
      updated: { id: "rev_a", status: "archived", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "all",
      want: [
        { id: "rev_a", status: "archived", updated_at: "2026-12-11T12:00:00Z" },
        { id: "rev_b", status: "approved", updated_at: "2026-12-10T11:00:00Z" },
      ],
    },
    {
      name: "active_filter_keeps_reopened_review_updated_in_place",
      rows: [makeSummary({ id: "rev_c", status: "changes_requested", updated_at: "2026-12-10T09:00:00Z" })],
      updated: { id: "rev_c", status: "open", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "",
      want: [{ id: "rev_c", status: "open", updated_at: "2026-12-11T12:00:00Z" }],
    },
    {
      name: "unknown_review_id_leaves_list_unchanged",
      rows: baseRows,
      updated: { id: "rev_missing", status: "archived", updated_at: "2026-12-11T12:00:00Z" },
      statusFilter: "all",
      want: [
        { id: "rev_a", status: "open", updated_at: "2026-12-10T10:00:00Z" },
        { id: "rev_b", status: "approved", updated_at: "2026-12-10T11:00:00Z" },
      ],
    },
  ])("$name", ({ rows, updated, statusFilter, want }) => {
    const got = applyReviewListStatusUpdate(rows, updated, statusFilter);
    expect(got.map((r) => ({ id: r.id, status: r.status, updated_at: r.updated_at }))).toEqual(
      want,
    );
  });
});

describe("comment folding helpers", () => {
  it.each([
    { name: "open_thread_expanded_by_default", status: "open", want: false },
    { name: "addressed_thread_expanded_by_default", status: "addressed", want: false },
    { name: "resolved_thread_folded_by_default", status: "resolved", want: true },
    { name: "unknown_status_expanded_by_default", status: "other", want: false },
  ])("shouldFoldThreadByDefault/$name", ({ status, want }) => {
    expect(shouldFoldThreadByDefault(status)).toBe(want);
  });

  it.each([
    { name: "zero_replies", count: 0, want: "" },
    { name: "negative_replies", count: -2, want: "" },
    { name: "single_reply", count: 1, want: "1 reply" },
    { name: "multiple_replies", count: 4, want: "4 replies" },
  ])("formatThreadReplyCount/$name", ({ count, want }) => {
    expect(formatThreadReplyCount(count)).toBe(want);
  });

  function threadWithStatus(id: number, status: "open" | "addressed" | "resolved") {
    return {
      root: {
        id,
        review_id: "rev_1",
        revision: 1,
        side: "general" as const,
        start_line: 0,
        end_line: 0,
        author: "human" as const,
        body: "test",
        status,
        created_at: "2026-12-11T00:00:00Z",
        updated_at: "2026-12-11T00:00:00Z",
      },
    };
  }

  it.each([
    {
      name: "empty_threads",
      threads: [],
      wantSectionFolded: false,
    },
    {
      name: "all_resolved_threads",
      threads: [threadWithStatus(1, "resolved"), threadWithStatus(2, "resolved")],
      wantSectionFolded: true,
    },
    {
      name: "mixed_open_addressed_resolved",
      threads: [
        threadWithStatus(1, "open"),
        threadWithStatus(2, "addressed"),
        threadWithStatus(3, "resolved"),
        threadWithStatus(4, "open"),
      ],
      wantSectionFolded: false,
    },
    {
      name: "addressed_and_resolved_only_keeps_section_open",
      threads: [threadWithStatus(1, "addressed"), threadWithStatus(2, "resolved")],
      wantSectionFolded: false,
    },
  ])("sectionFoldDefault/$name", ({ threads, wantSectionFolded }) => {
    expect(shouldFoldCommentSectionByDefault(threads)).toBe(wantSectionFolded);
  });
});

describe("canApproveReviewRevision", () => {
  it.each([
    {
      name: "allows_current_ready_revision",
      review: { status: "open" as const, current_revision: 2 },
      revision: { revision: 2, status: "ready" as const },
      want: true,
    },
    {
      name: "blocks_when_already_approved",
      review: { status: "approved" as const, current_revision: 2 },
      revision: { revision: 2, status: "ready" as const },
      want: false,
    },
    {
      name: "blocks_historical_ready_revision_when_newer_draft_exists",
      review: { status: "open" as const, current_revision: 2 },
      revision: { revision: 1, status: "ready" as const },
      want: false,
    },
    {
      name: "blocks_current_draft_revision_with_open_review",
      review: { status: "open" as const, current_revision: 2 },
      revision: { revision: 2, status: "draft" as const },
      want: false,
    },
    {
      name: "blocks_archived_review_even_when_current_revision_ready",
      review: { status: "archived" as const, current_revision: 2 },
      revision: { revision: 2, status: "ready" as const },
      want: false,
    },
    {
      name: "blocks_initial_draft_revision",
      review: { status: "draft" as const, current_revision: 1 },
      revision: { revision: 1, status: "draft" as const },
      want: false,
    },
  ])("canApproveReviewRevision/$name", ({ review, revision, want }) => {
    expect(canApproveReviewRevision(review, revision)).toBe(want);
  });
});

describe("canSyncReviewBranch", () => {
  it.each([
    {
      name: "allows_open_review_with_named_branch",
      review: { status: "open" as const, branch: "feat/sync-branch" },
      want: true,
    },
    {
      name: "allows_approved_review_with_named_branch",
      review: { status: "approved" as const, branch: "feat/sync-branch" },
      want: true,
    },
    {
      name: "allows_draft_review_with_named_branch",
      review: { status: "draft" as const, branch: "main" },
      want: true,
    },
    {
      name: "blocks_archived_review",
      review: { status: "archived" as const, branch: "feat/sync-branch" },
      want: false,
    },
    {
      name: "blocks_empty_branch",
      review: { status: "open" as const, branch: "   " },
      want: false,
    },
    {
      name: "blocks_detached_head",
      review: { status: "open" as const, branch: "HEAD" },
      want: false,
    },
  ])("canSyncReviewBranch/$name", ({ review, want }) => {
    expect(canSyncReviewBranch(review)).toBe(want);
  });
});

describe("createReconnectRefreshTracker", () => {
  it("skips initial clean open and triggers refresh after error or subsequent opens", () => {
    const tracker = createReconnectRefreshTracker();
    expect(tracker.onOpen()).toBe(false);
    tracker.onError();
    expect(tracker.onOpen()).toBe(true);
    expect(tracker.onOpen()).toBe(true);

    const erroredFirst = createReconnectRefreshTracker();
    erroredFirst.onError();
    expect(erroredFirst.onOpen()).toBe(true);
  });
});

describe("findNewerReadyRevision", () => {
  it.each([
    {
      name: "returns null when viewing latest ready revision",
      revisions: [makeRevInfo(1, "ready"), makeRevInfo(2, "ready")],
      current: 2,
      want: null,
    },
    {
      name: "ignores newer draft revisions",
      revisions: [makeRevInfo(1, "ready"), makeRevInfo(2, "draft")],
      current: 1,
      want: null,
    },
    {
      name: "returns highest ready revision above current",
      revisions: [makeRevInfo(1, "ready"), makeRevInfo(2, "ready"), makeRevInfo(3, "ready"), makeRevInfo(4, "draft")],
      current: 1,
      want: 3,
    },
  ])("$name", ({ revisions, current, want }) => {
    expect(findNewerReadyRevision(revisions, current)).toBe(want);
  });
});

describe("createLatestRequestGuard", () => {
  it("aborts superseded requests and marks delayed earlier responses obsolete", () => {
    const guard = createLatestRequestGuard();
    const first = guard.next();
    expect(first.isCurrent()).toBe(true);
    expect(first.signal.aborted).toBe(false);

    const second = guard.next();
    expect(first.signal.aborted).toBe(true);
    expect(first.isCurrent()).toBe(false);
    expect(second.signal.aborted).toBe(false);
    expect(second.isCurrent()).toBe(true);

    guard.abort();
    expect(second.signal.aborted).toBe(true);
    expect(second.isCurrent()).toBe(false);
  });
});

describe("groupFilesByFolder", () => {
  it("groups files by parent folder while preserving input order", () => {
    const grouped = groupFilesByFolder([
      { path: "README.md" },
      { path: "internal/server/review_audits.go" },
      { path: "internal/cli/review_worker.go" },
      { path: "internal/server/server.go" },
    ]);
    expect(grouped.map((g) => g.folder)).toEqual(["", "internal/server", "internal/cli"]);
    expect(grouped[1].entries.map((e) => [e.baseName, e.orderIndex])).toEqual([
      ["review_audits.go", 2],
      ["server.go", 4],
    ]);
  });
});
