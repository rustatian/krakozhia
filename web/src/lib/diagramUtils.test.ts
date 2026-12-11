import { describe, expect, it } from "vitest";
import type {
  ReviewDiagram,
  ReviewDiagramEdge,
  ReviewDiagramNode,
  ReviewFile,
  ReviewWhyNote,
} from "../types";
import {
  computeTrackColumnGap,
  hasIntermediateNodeBetween,
  inferDiagramNodeDetail,
  layoutDiagramTracks,
  normalizeReviewDiagram,
  parseMermaidFlowchart,
  resolveEdgeLabelOverlaps,
} from "./diagramUtils";
import type { ResolvedCodeReference } from "./reviewUtils";

describe("parseMermaidFlowchart", () => {
  it("parses multi-subgraph flowcharts with quoted labels, line breaks, and long chains", () => {
    const src = `
flowchart LR
  subgraph rapira php (Classic CLI)
    SIG["SIGINT / SIGTERM / SIGQUIT /<br/>SIGHUP"] --> EXIT["exit(128 + sig)"]
    CLI["Engine::start_cli()<br/>(expected_threads=2, timed=false)"] --> SPAWN["Workers::spawn() rapira-main"] --> EXEC["rapira_cli_execute_script()<br/>(blocking)"]
  end
  subgraph rapira serve (Plugin Host)
    INIT["Engine::init_runtime_context()"] --> CALL["Plugin calls spawn_php_thread()"] --> CHECK["Check runtime_context and shared<br/>timer safety"] --> GUARD["Workers::spawn_handle() acquires<br/>ActiveGuard"] --> RUN["run_php_cycles(): startup, disable<br/>timeout, run_script, shutdown"] --> FATAL["rapira_error_cb records shutdown<br/>fatal errors"] --> DRAIN["Engine::begin_drain() rejects new<br/>spawns"] --> DROP["Engine::drop() calls wait_all_done()<br/>before process shutdown"]
  end
`;
    const parsed = parseMermaidFlowchart(src);
    expect(parsed).not.toBeNull();
    expect(parsed?.direction).toBe("lr");
    expect(parsed?.groups?.map((g) => g.title)).toEqual([
      "rapira php (Classic CLI)",
      "rapira serve (Plugin Host)",
    ]);
    expect(parsed?.nodes.length).toBe(13);
    expect(parsed?.edges?.length).toBe(10);

    const cliNode = parsed?.nodes.find((n) => n.id === "CLI");
    expect(cliNode).toMatchObject({
      label: "Engine::start_cli()",
      detail: "(expected_threads=2, timed=false)",
    });

    const sigNode = parsed?.nodes.find((n) => n.id === "SIG");
    expect(sigNode).toMatchObject({
      label: "SIGINT / SIGTERM / SIGQUIT /",
      detail: "SIGHUP",
    });
  });

  it("parses diamond guards, & fan-out, dashed and labeled edges, and skips Mermaid style directives", () => {
    const src = `
%% lifecycle flow
flowchart TD
  classDef guard fill:#123
  Start(["Start"]) --> Gate{Ready?}
  Gate -->|yes| A & B
  A -. async .-> Done[(Saved)]
  B -- ok --> Done
  style Start stroke:#333
  linkStyle 0 stroke-width:2px
`;
    const parsed = parseMermaidFlowchart(src);
    expect(parsed?.direction).toBe("tb");
    expect(parsed?.nodes.find((n) => n.id === "Gate")).toMatchObject({
      label: "Ready?",
      role: "guard",
    });
    expect(parsed?.nodes.find((n) => n.id === "Done")).toMatchObject({
      label: "Saved",
      role: "io",
    });
    expect(parsed?.edges).toEqual([
      { from: "Start", to: "Gate", label: undefined, style: "solid" },
      { from: "Gate", to: "A", label: "yes", style: "solid" },
      { from: "Gate", to: "B", label: "yes", style: "solid" },
      { from: "A", to: "Done", label: "async", style: "dashed" },
      { from: "B", to: "Done", label: "ok", style: "solid" },
    ]);
  });

  it("returns null for non-flowchart diagrams such as sequenceDiagram", () => {
    expect(
      parseMermaidFlowchart("sequenceDiagram\n  Alice->>Bob: Hi\n"),
    ).toBeNull();
    expect(parseMermaidFlowchart("   ")).toBeNull();
  });

  it("handles no-space arrows, apostrophes, Rust generics, hyphens/dots in edge labels, and style-* node IDs", () => {
    const src = `
flowchart LR
  %% don't break on apostrophes or inline "quotes"
  style-check[User's Cow<'static, str> & Vec<i32>]-->|can't skip|svc-1
  svc-1-. v1.2 .->v1.3 --- v2.0
  v2.0 -- pre-push -->done-box
`;
    const parsed = parseMermaidFlowchart(src);
    expect(parsed).not.toBeNull();
    expect(parsed?.nodes.map((n) => n.id)).toEqual([
      "style-check",
      "svc-1",
      "v1.3",
      "v2.0",
      "done-box",
    ]);
    expect(parsed?.nodes[0].label).toBe("User's Cow<'static, str> & Vec<i32>");
    expect(parsed?.edges).toEqual([
      { from: "style-check", to: "svc-1", label: "can't skip", style: "solid" },
      { from: "svc-1", to: "v1.3", label: "v1.2", style: "dashed" },
      { from: "v1.3", to: "v2.0", label: undefined, style: "solid" },
      { from: "v2.0", to: "done-box", label: "pre-push", style: "solid" },
    ]);
  });

  it.each<{
    name: string;
    source: string;
    assertParsed: (parsed: ReviewDiagram | null) => void;
  }>([
    {
      name: "unescapes double backslashes in bracketed subgraph title",
      source: `flowchart LR\n  subgraph Bridge["Temporal\\\\Internal\\\\Bridge (PHP to CoreRuntime)"]\n    A["Step"]\n  end`,
      assertParsed: (parsed) => {
        expect(parsed?.groups?.map((g) => g.title)).toEqual([
          "Temporal\\Internal\\Bridge (PHP to CoreRuntime)",
        ]);
      },
    },
    {
      name: "normalizes quadruple backslashes in bracketed subgraph title",
      source: `flowchart LR\n  subgraph Bridge["Temporal\\\\\\\\Internal\\\\\\\\Bridge (rapira serve)"]\n    A["Step"]\n  end`,
      assertParsed: (parsed) => {
        expect(parsed?.groups?.map((g) => g.title)).toEqual([
          "Temporal\\Internal\\Bridge (rapira serve)",
        ]);
      },
    },
    {
      name: "unescapes escaped quotes and newline inside quoted node label",
      source: `flowchart LR\n  A["say \\"hi\\"\\nnext"]`,
      assertParsed: (parsed) => {
        expect(parsed?.nodes[0]).toMatchObject({
          label: 'say "hi"',
          detail: "next",
        });
      },
    },
    {
      name: "preserves backslash before n when backslash itself is escaped in quoted node label",
      source: `flowchart LR\n  A["C:\\\\new\\\\test"]`,
      assertParsed: (parsed) => {
        expect(parsed?.nodes[0]).toMatchObject({
          label: "C:\\new\\test",
          detail: undefined,
        });
      },
    },
    {
      name: "unescapes unbracketed quoted and bare subgraph titles",
      source: `flowchart LR\n  subgraph "Temporal\\\\Internal\\\\Bridge"\n    A["One"]\n  end\n  subgraph Temporal\\\\Internal\\\\Worker\n    B["Two"]\n  end`,
      assertParsed: (parsed) => {
        expect(parsed?.groups?.map((g) => g.title)).toEqual([
          "Temporal\\Internal\\Bridge",
          "Temporal\\Internal\\Worker",
        ]);
      },
    },
    {
      name: "normalizes escaped namespaces in inline and pipe edge labels",
      source: `flowchart LR\n  A -- Temporal\\\\Internal\\\\Bridge --> B\n  B -->|Temporal\\\\\\\\Internal\\\\\\\\Bridge| C`,
      assertParsed: (parsed) => {
        expect(parsed?.edges).toEqual([
          { from: "A", to: "B", label: "Temporal\\Internal\\Bridge", style: "solid" },
          { from: "B", to: "C", label: "Temporal\\Internal\\Bridge", style: "solid" },
        ]);
      },
    },
  ])("$name", ({ source, assertParsed }) => {
    assertParsed(parseMermaidFlowchart(source));
  });
});

describe("normalizeReviewDiagram", () => {
  it.each<{
    name: string;
    input: ReviewDiagram;
    want: ReviewDiagram;
  }>([
    {
      name: "normalizes rev 6 group title, title, subtitle, node labels/details, and edge labels while preserving quoted strings",
      input: {
        title: "Temporal\\\\\\\\Internal\\\\\\\\Bridge Architecture",
        subtitle: "Registers `\\\\RuntimeException` and `Temporal\\\\Internal\\\\Bridge\\\\Runtime`",
        direction: "lr",
        groups: [
          {
            id: "bridge",
            title: "Temporal\\\\\\\\Internal\\\\\\\\Bridge Runtime Lifecycle (rapira serve)",
            tone: "green",
          },
        ],
        nodes: [
          {
            id: "n1",
            group: "bridge",
            label: "Temporal\\\\Internal\\\\Bridge\\\\Runtime",
            detail: 'Throws `\\\\Error` and preserves "Temporal\\\\Internal\\\\Bridge".',
            role: "entry",
          },
          {
            id: "n2",
            group: "bridge",
            label: "Done",
          },
        ],
        edges: [
          { from: "n1", to: "n2", label: "returns \\\\RuntimeException", style: "dashed" },
          { from: "n2", to: "n1" },
        ],
      },
      want: {
        title: "Temporal\\Internal\\Bridge Architecture",
        subtitle: "Registers `\\RuntimeException` and `Temporal\\Internal\\Bridge\\Runtime`",
        direction: "lr",
        groups: [
          {
            id: "bridge",
            title: "Temporal\\Internal\\Bridge Runtime Lifecycle (rapira serve)",
            tone: "green",
          },
        ],
        nodes: [
          {
            id: "n1",
            group: "bridge",
            label: "Temporal\\Internal\\Bridge\\Runtime",
            detail: 'Throws `\\Error` and preserves "Temporal\\\\Internal\\\\Bridge".',
            role: "entry",
          },
          {
            id: "n2",
            group: "bridge",
            label: "Done",
            detail: undefined,
          },
        ],
        edges: [
          { from: "n1", to: "n2", label: "returns \\RuntimeException", style: "dashed" },
          { from: "n2", to: "n1", label: undefined },
        ],
      },
    },
  ])("$name", ({ input, want }) => {
    expect(normalizeReviewDiagram(input)).toEqual(want);
  });
});

describe("layoutDiagramTracks", () => {
  it("keeps disconnected linear chains separate and ordered start-to-end", () => {
    const nodes: ReviewDiagramNode[] = [
      { id: "sig", label: "Signal" },
      { id: "exit", label: "exit(128 + sig)" },
      { id: "start", label: "Engine::start_cli()" },
      { id: "run", label: "rapira_cli_execute_script()" },
      { id: "mid", label: "Workers::spawn()" },
    ];
    const edges: ReviewDiagramEdge[] = [
      { from: "sig", to: "exit" },
      { from: "start", to: "mid" },
      { from: "mid", to: "run" },
    ];
    const tracks = layoutDiagramTracks(nodes, edges);
    expect(tracks).toHaveLength(2);
    expect(tracks[0]).toMatchObject({ kind: "chain" });
    if (tracks[0].kind === "chain") {
      expect(tracks[0].nodes.map((n) => n.id)).toEqual(["sig", "exit"]);
    }
    expect(tracks[1]).toMatchObject({ kind: "chain" });
    if (tracks[1].kind === "chain") {
      expect(tracks[1].nodes.map((n) => n.id)).toEqual(["start", "mid", "run"]);
    }
  });

  it("layers diamond DAGs and breaks cycles cleanly without dropping nodes", () => {
    const nodes: ReviewDiagramNode[] = [
      { id: "entry", label: "Entry" },
      { id: "left", label: "Left" },
      { id: "right", label: "Right" },
      { id: "merge", label: "Merge" },
    ];
    const edges: ReviewDiagramEdge[] = [
      { from: "entry", to: "left" },
      { from: "entry", to: "right" },
      { from: "left", to: "merge" },
      { from: "right", to: "merge" },
      { from: "merge", to: "entry" },
    ];
    const tracks = layoutDiagramTracks(nodes, edges);
    expect(tracks).toHaveLength(1);
    const dag = tracks[0];
    expect(dag.kind).toBe("dag");
    if (dag.kind === "dag") {
      expect(dag.layers.map((l) => l.map((n) => n.id))).toEqual([
        ["entry"],
        ["left", "right"],
        ["merge"],
      ]);
    }
  });
});

describe("inferDiagramNodeDetail", () => {
  const mkFile = (
    filePath: string,
    after_content: string,
    change_type: ReviewFile["change_type"] = "modified",
    before_content = "",
  ): ReviewFile => ({
    id: 1,
    review_id: "rev_1",
    revision: 1,
    path: filePath,
    change_type,
    added_lines: 10,
    deleted_lines: 0,
    before_content,
    after_content,
    unified_diff: "",
    viewed: false,
  });

  const mkRef = (
    filePath: string,
    line: number,
    opts?: { startLine?: number; endLine?: number; inReview?: boolean },
  ): ResolvedCodeReference => ({
    key: `xsym-${filePath}-${line}`,
    filePath,
    startLine: opts?.startLine ?? line,
    endLine: opts?.endLine ?? line + 1,
    highlightStart: line,
    highlightEnd: line,
    snippet: "",
    inReview: opts?.inReview ?? true,
  });

  const mkNote = (
    filePath: string,
    side: ReviewWhyNote["side"],
    startLine: number,
    endLine: number,
    body_md: string,
  ): ReviewWhyNote => ({
    id: 1,
    review_id: "rev_1",
    revision: 1,
    file_path: filePath,
    side,
    start_line: startLine,
    end_line: endLine,
    order_index: 1,
    body_md,
    created_at: "2026-12-10T00:00:00Z",
  });

  it.each<{
    name: string;
    refs: ResolvedCodeReference[];
    files: ReviewFile[];
    whyNotes?: ReviewWhyNote[];
    expected: string | undefined;
  }>([
    {
      name: "extracts up to two sentences from Rust /// doc comments above attributes",
      refs: [mkRef("crates/sapi/src/engine.rs", 4)],
      files: [
        mkFile(
          "crates/sapi/src/engine.rs",
          [
            "/// Initializes the shared Tokio runtime context once for plugins.",
            "/// Must run before spawning any ZTS worker threads. Extra third sentence is trimmed.",
            "#[inline]",
            "pub fn init_runtime_context() {}",
          ].join("\n"),
        ),
      ],
      expected:
        "Initializes the shared Tokio runtime context once for plugins. Must run before spawning any ZTS worker threads.",
    },
    {
      name: "uses highlightStart instead of context-padded startLine when locating doc comments",
      refs: [mkRef("crates/sapi/src/engine.rs", 4, { startLine: 2, endLine: 5 })],
      files: [
        mkFile(
          "crates/sapi/src/engine.rs",
          [
            "/// Wrong comment for earlier helper.",
            "pub fn earlier_helper() {}",
            "/// Acquires the active worker guard handle.",
            "pub fn spawn_handle() {}",
          ].join("\n"),
        ),
      ],
      expected: "Acquires the active worker guard handle.",
    },
    {
      name: "extracts C/Go /** ... */ block comments while skipping @param lines",
      refs: [mkRef("crates/sapi/module.c", 5)],
      files: [
        mkFile(
          "crates/sapi/module.c",
          [
            "/**",
            " * Captures fatal Zend errors during shutdown callbacks.",
            " * @param type Zend error level",
            " */",
            "void rapira_error_cb(int type) {}",
          ].join("\n"),
        ),
      ],
      expected: "Captures fatal Zend errors during shutdown callbacks.",
    },
    {
      name: "ignores trailing inline /* ... */ comment on preceding code line",
      refs: [mkRef("crates/sapi/module.c", 2)],
      files: [
        mkFile(
          "crates/sapi/module.c",
          ["static int ready = 0; /* guarded */", "void rapira_error_cb(int type) {}"].join("\n"),
        ),
      ],
      expected: undefined,
    },
    {
      name: "ignores multi-line inline /* ... */ comment starting on preceding code line",
      refs: [mkRef("crates/sapi/module.c", 3)],
      files: [
        mkFile(
          "crates/sapi/module.c",
          [
            "static int ready = 0; /* guarded",
            " * across lines */",
            "void rapira_error_cb(int type) {}",
          ].join("\n"),
        ),
      ],
      expected: undefined,
    },
    {
      name: "extracts Python triple-quoted docstrings",
      refs: [mkRef("worker.py", 1)],
      files: [
        mkFile(
          "worker.py",
          [
            "def run_job():",
            '    """Poll queue items and execute PHP request cycles."""',
            "    pass",
          ].join("\n"),
        ),
      ],
      expected: "Poll queue items and execute PHP request cycles.",
    },
    {
      name: "skips boilerplate TODO/SAFETY comments and falls back to WHY note stripping markdown",
      refs: [mkRef("crates/sapi/src/spawn.rs", 2)],
      files: [
        mkFile(
          "crates/sapi/src/spawn.rs",
          ["// TODO: rename this later", "pub fn spawn_php_thread() {}"].join("\n"),
        ),
      ],
      whyNotes: [
        mkNote(
          "crates/sapi/src/spawn.rs",
          "after",
          1,
          3,
          "Spawns an [untimed thread](https://example.com) (e.g. for v1.2 queues). Ensures teardown waits cleanly. Third sentence ignored.",
        ),
      ],
      expected: "Spawns an untimed thread (e.g. for v1.2 queues). Ensures teardown waits cleanly.",
    },
    {
      name: "returns undefined for bare boilerplate SAFETY comment without WHY notes",
      refs: [mkRef("crates/sapi/src/spawn.rs", 2)],
      files: [
        mkFile(
          "crates/sapi/src/spawn.rs",
          ["// SAFETY: caller holds lock", "pub fn unsafe_helper() {}"].join("\n"),
        ),
      ],
      expected: undefined,
    },
    {
      name: "does not match before-side WHY note onto after-side ref in modified file",
      refs: [mkRef("crates/sapi/src/spawn.rs", 1)],
      files: [mkFile("crates/sapi/src/spawn.rs", "pub fn replacement() {}")],
      whyNotes: [mkNote("crates/sapi/src/spawn.rs", "before", 1, 2, "Explains deleted code.")],
      expected: undefined,
    },
    {
      name: "matches before-side WHY note for deleted file and skips doc extraction when out-of-review",
      refs: [mkRef("old.rs", 1, { inReview: false })],
      files: [mkFile("old.rs", "", "deleted", "// Ignored when out of review\npub fn old_fn() {}")],
      whyNotes: [mkNote("old.rs", "before", 1, 2, "Removed obsolete hook.")],
      expected: "Removed obsolete hook.",
    },
    {
      name: "normalizes over-escaped namespace backslashes in WHY note fallback",
      refs: [mkRef("crates/plugins/temporal/src/runtime.rs", 1)],
      files: [mkFile("crates/plugins/temporal/src/runtime.rs", "pub fn register() {}")],
      whyNotes: [
        mkNote(
          "crates/plugins/temporal/src/runtime.rs",
          "after",
          1,
          2,
          "Registers `Temporal\\\\Internal\\\\Bridge` and `\\\\RuntimeException`.",
        ),
      ],
      expected: "Registers `Temporal\\Internal\\Bridge` and `\\RuntimeException`.",
    },
    {
      name: "truncates overlong single-sentence summary cleanly at word boundary",
      refs: [mkRef("crates/sapi/src/long.rs", 2)],
      files: [
        mkFile(
          "crates/sapi/src/long.rs",
          [
            `/// ${"Initializes worker queues and validates configuration invariants ".repeat(5).trim()}!`,
            "pub fn long_fn() {}",
          ].join("\n"),
        ),
      ],
      expected:
        "Initializes worker queues and validates configuration invariants Initializes worker queues and validates configuration invariants Initializes worker queues and validates configuration invariants Initializes worker...",
    },
  ])("$name", ({ refs, files, whyNotes, expected }) => {
    expect(inferDiagramNodeDetail(refs, files, whyNotes)).toBe(expected);
  });
});

describe("computeTrackColumnGap", () => {
  it.each<{
    name: string;
    edges: ReviewDiagramEdge[];
    colCount: number;
    baseGap: number;
    expected: string | undefined;
  }>([
    {
      name: "returns undefined for single-column tracks",
      edges: [{ from: "a", to: "b", label: "validates StatsdTagFormat" }],
      colCount: 1,
      baseGap: 44,
      expected: undefined,
    },
    {
      name: "returns undefined when edges have no labels",
      edges: [{ from: "a", to: "b" }, { from: "b", to: "c", label: "   " }],
      colCount: 2,
      baseGap: 44,
      expected: undefined,
    },
    {
      name: "returns undefined when short label fits within base gap",
      edges: [{ from: "a", to: "b", label: "ok" }],
      colCount: 2,
      baseGap: 80,
      expected: undefined,
    },
    {
      name: "clamps 2-column chain gap for validates StatsdTagFormat",
      edges: [{ from: "init_cfg", to: "init_metrics", label: "validates StatsdTagFormat" }],
      colCount: 2,
      baseGap: 44,
      expected: "clamp(140px, 28%, 196px)",
    },
    {
      name: "sizes 2-column chain gap for wraps tally.Scope",
      edges: [{ from: "new_scope", to: "handler", label: "wraps tally.Scope" }],
      colCount: 2,
      baseGap: 44,
      expected: "clamp(140px, 28%, 151px)",
    },
    {
      name: "sizes 2-layer LR DAG gap for flushes BufferedSender",
      edges: [
        { from: "legacy_mode", to: "udp_send", label: "Statter calls" },
        { from: "tagged_mode", to: "udp_send", label: "Statter(..., tags...)" },
        { from: "close_client", to: "udp_send", label: "flushes BufferedSender" },
      ],
      colCount: 2,
      baseGap: 80,
      expected: "clamp(140px, 28%, 183px)",
    },
    {
      name: "caps 3-column chain gap at 156px and 17%",
      edges: [{ from: "a", to: "b", label: "validates StatsdTagFormat" }],
      colCount: 3,
      baseGap: 44,
      expected: "clamp(112px, 17%, 156px)",
    },
  ])("$name", ({ edges, colCount, baseGap, expected }) => {
    expect(computeTrackColumnGap(edges, colCount, baseGap)).toBe(expected);
  });
});

describe("resolveEdgeLabelOverlaps", () => {
  it.each<{
    name: string;
    paths: Array<{ key: string; midX: number; midY: number; label?: string }>;
    canvasHeight: number;
    check: (resolved: Array<{ key: string; midX: number; midY: number; label?: string }>) => void;
  }>([
    {
      name: "keeps non-overlapping and unlabeled paths unchanged",
      paths: [
        { key: "e1", midX: 100, midY: 60, label: "first" },
        { key: "e2", midX: 100, midY: 120, label: "second" },
        { key: "e3", midX: 100, midY: 122 },
      ],
      canvasHeight: 200,
      check: (resolved) => {
        expect(resolved.map((p) => p.midY)).toEqual([60, 120, 122]);
      },
    },
    {
      name: "separates vertically colliding labels with similar X within canvas bounds",
      paths: [
        { key: "e1", midX: 200, midY: 100, label: "first" },
        { key: "e2", midX: 210, midY: 104, label: "second" },
      ],
      canvasHeight: 220,
      check: (resolved) => {
        expect(resolved[1].midY - resolved[0].midY).toBeGreaterThanOrEqual(26);
        expect(resolved[0].midY).toBeGreaterThanOrEqual(12);
        expect(resolved[1].midY).toBeLessThanOrEqual(208);
      },
    },
    {
      name: "clamps separated labels inside tight top/bottom bounds",
      paths: [
        { key: "e1", midX: 150, midY: 12, label: "top" },
        { key: "e2", midX: 155, midY: 16, label: "near-top" },
      ],
      canvasHeight: 100,
      check: (resolved) => {
        expect(resolved[0].midY).toBeGreaterThanOrEqual(12);
        expect(resolved[1].midY).toBeLessThanOrEqual(88);
        expect(resolved[1].midY).toBeGreaterThan(resolved[0].midY);
      },
    },
  ])("$name", ({ paths, canvasHeight, check }) => {
    const snapshot = paths.map((p) => ({ ...p }));
    const resolved = resolveEdgeLabelOverlaps(paths, canvasHeight);
    expect(paths).toEqual(snapshot);
    check(resolved);
  });
});

describe("hasIntermediateNodeBetween", () => {
  it.each<{
    name: string;
    fromId: string;
    toId: string;
    rects: Array<[string, { left: number; right: number; top: number; bottom: number }]>;
    expected: boolean;
  }>([
    {
      name: "returns false for adjacent 2-column nodes with wide 196px gap and no intermediate box",
      fromId: "a",
      toId: "b",
      rects: [
        ["a", { left: 10, right: 310, top: 40, bottom: 200 }],
        ["b", { left: 506, right: 806, top: 40, bottom: 200 }],
      ],
      expected: false,
    },
    {
      name: "returns false when unrelated node in separate lower track shares horizontal center without vertical overlap",
      fromId: "a",
      toId: "b",
      rects: [
        ["a", { left: 10, right: 310, top: 40, bottom: 200 }],
        ["b", { left: 506, right: 806, top: 40, bottom: 200 }],
        ["c", { left: 10, right: 806, top: 240, bottom: 360 }],
      ],
      expected: false,
    },
    {
      name: "returns true for 3-column skip-layer edge when middle node sits between source and target",
      fromId: "a",
      toId: "c",
      rects: [
        ["a", { left: 10, right: 210, top: 40, bottom: 180 }],
        ["b", { left: 260, right: 460, top: 50, bottom: 170 }],
        ["c", { left: 510, right: 710, top: 40, bottom: 180 }],
      ],
      expected: true,
    },
    {
      name: "returns false when only source and target exist",
      fromId: "a",
      toId: "b",
      rects: [
        ["a", { left: 10, right: 210, top: 40, bottom: 180 }],
        ["b", { left: 510, right: 710, top: 40, bottom: 180 }],
      ],
      expected: false,
    },
  ])("$name", ({ fromId, toId, rects, expected }) => {
    const map = new Map(rects);
    expect(
      hasIntermediateNodeBetween(fromId, toId, map.get(fromId)!, map.get(toId)!, map),
    ).toBe(expected);
  });
});
