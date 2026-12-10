import { describe, expect, it } from "vitest";
import type { ReviewDiagramEdge, ReviewDiagramNode } from "../types";
import { layoutDiagramTracks, parseMermaidFlowchart } from "./diagramUtils";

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
