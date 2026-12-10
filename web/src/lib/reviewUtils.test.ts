import { describe, expect, it } from "vitest";
import {
  buildCrossFileSymbolIndex,
  buildWalkthroughItems,
  countCommentsByFile,
  extractInlineCodeRefs,
  mapPierreSideToStore,
  mapSideToPierre,
  normalizeCodeReferenceSnippet,
  orderReviewFiles,
  pairInterRevisionFiles,
  splitAutoCodeTokens,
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
