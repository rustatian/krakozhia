import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { ArrowRight } from "lucide-react";
import {
  extractInlineCodeRefs,
  type ResolvedCodeReference,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
import {
  computeTrackColumnGap,
  hasIntermediateNodeBetween,
  inferDiagramNodeDetail,
  layoutDiagramTracks,
  normalizeReviewDiagram,
  parseMermaidFlowchart,
  resolveEdgeLabelOverlaps,
} from "../lib/diagramUtils";
import type {
  ReviewDiagram,
  ReviewDiagramEdge,
  ReviewDiagramGroup,
  ReviewDiagramNode,
  ReviewDiagramRole,
  ReviewFile,
  ReviewWhyNote,
} from "../types";
import { CodeReferenceChip, CodeReferenceDrawer } from "./CodeReferenceChips";
import { InlineCodeText } from "./MarkdownText";

interface ReviewDiagramProps {
  diagram?: ReviewDiagram | null;
  mermaidFallback?: string;
  allFiles: ReviewFile[];
  whyNotes?: ReviewWhyNote[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}

interface ComputedEdgePath {
  key: string;
  from: string;
  to: string;
  d: string;
  midX: number;
  midY: number;
  maxWidth?: number;
  label?: string;
  dashed: boolean;
}

interface ExpandedState {
  laneId: string;
  nodeId: string;
  refKey: string;
}

const UNGROUPED_LANE_ID = "__ungrouped__";
const MAX_NODE_AUTO_REFS = 4;

const ROLE_LABELS: Partial<Record<ReviewDiagramRole, string>> = {
  entry: "Entry",
  guard: "Guard",
  io: "I/O",
  warn: "Warning",
  error: "Error",
  shutdown: "Teardown",
};

interface RelativeRect {
  left: number;
  right: number;
  top: number;
  bottom: number;
  width: number;
  height: number;
}

function measureRelativeRect(
  el: HTMLElement,
  containerRect: DOMRect,
  scrollLeft: number,
  scrollTop: number,
): RelativeRect {
  const r = el.getBoundingClientRect();
  const left = r.left - containerRect.left + scrollLeft;
  const top = r.top - containerRect.top + scrollTop;
  return {
    left,
    right: left + r.width,
    top,
    bottom: top + r.height,
    width: r.width,
    height: r.height,
  };
}

function computeEdgeGeometry(
  a: RelativeRect,
  b: RelativeRect,
  edge: ReviewDiagramEdge,
  index: number,
  laneNodeRects: ReadonlyMap<string, RelativeRect>,
): ComputedEdgePath {
  const cxA = a.left + a.width / 2;
  const cyA = a.top + a.height / 2;
  const cxB = b.left + b.width / 2;
  const cyB = b.top + b.height / 2;

  let d = "";
  let midX = (cxA + cxB) / 2;
  let midY = (cyA + cyB) / 2;
  let maxWidth: number | undefined;

  if (b.left >= a.right - 2 && !(b.top > a.bottom - 2 && cxB < a.left - 8)) {
    const dx = b.left - a.right;
    if (
      hasIntermediateNodeBetween(edge.from, edge.to, a, b, laneNodeRects) &&
      Math.abs(cyA - cyB) < Math.max(a.height, b.height) * 0.65
    ) {
      // Skip-layer LR forward edge: arc gently above intermediate boxes cleanly inside top padding.
      const x1 = cxA;
      const y1 = a.top;
      const x2 = cxB;
      const y2 = b.top;
      const arcY = Math.max(6, Math.min(y1, y2) - 22);
      d = `M ${x1} ${y1} C ${x1} ${arcY}, ${x2} ${arcY}, ${x2} ${y2}`;
      midX = (x1 + x2) / 2;
      midY = (y1 + arcY * 3) / 4;
      maxWidth = Math.max(120, Math.floor(Math.abs(x2 - x1) - 16));
    } else {
      // Horizontal neighbor or LR DAG column fan-out/fan-in.
      const x1 = a.right;
      const y1 = cyA;
      const x2 = b.left;
      const y2 = cyB;
      midX = (x1 + x2) / 2;
      midY = (y1 + y2) / 2;
      maxWidth = Math.max(40, Math.floor(dx - 18));
      if (Math.abs(y1 - y2) <= 2) {
        d = `M ${x1} ${y1} L ${x2} ${y2}`;
      } else {
        const cp = Math.max(20, dx * 0.48);
        d = `M ${x1} ${y1} C ${x1 + cp} ${y1}, ${x2 - cp} ${y2}, ${x2} ${y2}`;
      }
    }
  } else if (b.top > a.bottom - 2 && cxB < a.left - 8) {
    // Wrapped chain row: route down into inter-row gap, left along corridor, then down to next row.
    const x1 = cxA;
    const y1 = a.bottom;
    const x2 = cxB;
    const y2 = b.top;
    const corridorY = (y1 + y2) / 2;
    const r = Math.min(8, Math.abs(y2 - y1) / 3, Math.abs(x1 - x2) / 4);
    d = `M ${x1} ${y1} V ${corridorY - r} Q ${x1} ${corridorY} ${x1 - r} ${corridorY} H ${x2 + r} Q ${x2} ${corridorY} ${x2} ${corridorY + r} V ${y2}`;
    midX = (x1 + x2) / 2;
    midY = corridorY;
    maxWidth = Math.max(120, Math.floor(Math.min(a.width, b.width) - 16));
  } else if (b.top >= a.bottom - 2) {
    // Downward step (TB direction, stacked mobile cards, or lower DAG layer).
    const x1 = cxA;
    const y1 = a.bottom;
    const x2 = cxB;
    const y2 = b.top;
    midX = (x1 + x2) / 2;
    midY = (y1 + y2) / 2;
    maxWidth = Math.max(120, Math.floor(Math.min(a.width, b.width) - 16));
    if (Math.abs(x1 - x2) <= 2) {
      d = `M ${x1} ${y1} L ${x2} ${y2}`;
    } else {
      const cp = Math.max(16, (y2 - y1) * 0.48);
      d = `M ${x1} ${y1} C ${x1} ${y1 + cp}, ${x2} ${y2 - cp}, ${x2} ${y2}`;
    }
  } else if (b.bottom <= a.top + 2 && Math.abs(cxA - cxB) < Math.max(a.width, b.width) * 0.65) {
    // TB back-edge (cycle returning upward): arc around the right side outside intermediate boxes.
    const x1 = a.right;
    const y1 = cyA;
    const x2 = b.right;
    const y2 = cyB;
    const arcX = Math.max(x1, x2) + 28;
    d = `M ${x1} ${y1} C ${arcX} ${y1}, ${arcX} ${y2}, ${x2} ${y2}`;
    midX = (Math.max(x1, x2) + arcX * 3) / 4;
    midY = (y1 + y2) / 2;
    maxWidth = 180;
  } else if (b.right <= a.left + 2) {
    // LR back-edge (cycle returning left): arc cleanly above both boxes inside top padding.
    const x1 = cxA;
    const y1 = a.top;
    const x2 = cxB;
    const y2 = b.top;
    const arcY = Math.max(6, Math.min(y1, y2) - 22);
    d = `M ${x1} ${y1} C ${x1} ${arcY}, ${x2} ${arcY}, ${x2} ${y2}`;
    midX = (x1 + x2) / 2;
    midY = (y1 + arcY * 3) / 4;
    maxWidth = Math.max(120, Math.floor(Math.abs(x2 - x1) - 16));
  } else {
    // Remaining upward diagonal edge.
    const x1 = cxA;
    const y1 = a.top;
    const x2 = cxB;
    const y2 = b.bottom;
    const dy = Math.max(20, Math.abs(y1 - y2) * 0.45);
    d = `M ${x1} ${y1} C ${x1} ${y1 - dy}, ${x2} ${y2 + dy}, ${x2} ${y2}`;
    midX = (x1 + x2) / 2;
    midY = (y1 + y2) / 2;
    maxWidth = 180;
  }

  return {
    key: `${edge.from}->${edge.to}#${index}`,
    from: edge.from,
    to: edge.to,
    d,
    midX,
    midY,
    maxWidth,
    label: edge.label,
    dashed: edge.style === "dashed",
  };
}

interface DiagramSvgLayerProps {
  paths: ComputedEdgePath[];
  width: number;
  height: number;
  markerDefaultId: string;
  markerActiveId: string;
  highlightNodeId: string | null;
  className?: string;
}

function DiagramSvgLayer({
  paths,
  width,
  height,
  markerDefaultId,
  markerActiveId,
  highlightNodeId,
  className,
}: DiagramSvgLayerProps) {
  if (paths.length === 0 || width <= 0 || height <= 0) {
    return null;
  }
  const labeledPaths = paths.filter((edge) => edge.label);
  return (
    <>
      <svg
        className={className ? `diagram-edges-svg ${className}` : "diagram-edges-svg"}
        width={width}
        height={height}
        viewBox={`0 0 ${width} ${height}`}
        aria-hidden="true"
      >
        <defs>
          <marker
            id={markerDefaultId}
            viewBox="0 0 8 7"
            refX="7"
            refY="3.5"
            markerWidth="7"
            markerHeight="7"
            orient="auto"
          >
            <path d="M 0 0.7 L 7 3.5 L 0 6.3 z" className="diagram-edge-head" />
          </marker>
          <marker
            id={markerActiveId}
            viewBox="0 0 8 7"
            refX="7"
            refY="3.5"
            markerWidth="7"
            markerHeight="7"
            orient="auto"
          >
            <path d="M 0 0.7 L 7 3.5 L 0 6.3 z" className="diagram-edge-head diagram-edge-head--active" />
          </marker>
        </defs>
        {paths.map((edge) => {
          const active =
            highlightNodeId !== null &&
            (edge.from === highlightNodeId || edge.to === highlightNodeId);
          return (
            <path
              key={edge.key}
              d={edge.d}
              className={
                active ? "diagram-edge-path diagram-edge-path--active" : "diagram-edge-path"
              }
              strokeDasharray={edge.dashed ? "5 4" : undefined}
              markerEnd={`url(#${active ? markerActiveId : markerDefaultId})`}
            />
          );
        })}
      </svg>
      {labeledPaths.length > 0 ? (
        <div
          className="diagram-edge-label-layer"
          style={{ width, height }}
          aria-hidden="true"
        >
          {labeledPaths.map((edge) => {
            const active =
              highlightNodeId !== null &&
              (edge.from === highlightNodeId || edge.to === highlightNodeId);
            return (
              <span
                key={`lbl-${edge.key}`}
                style={{ left: edge.midX, top: edge.midY, maxWidth: edge.maxWidth }}
                className={
                  active ? "diagram-edge-label diagram-edge-label--active" : "diagram-edge-label"
                }
              >
                {edge.label}
              </span>
            );
          })}
        </div>
      ) : null}
    </>
  );
}

export function ReviewDiagram({
  diagram,
  mermaidFallback,
  allFiles,
  whyNotes,
  symbolIndex,
  theme = "dark",
  onJumpToFile,
}: ReviewDiagramProps) {
  const reactId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const [expanded, setExpanded] = useState<ExpandedState | null>(null);
  const [hoveredNodeId, setHoveredNodeId] = useState<string | null>(null);

  const effectiveDiagram = useMemo<ReviewDiagram | null>(() => {
    if (diagram && diagram.nodes.length > 0) {
      return normalizeReviewDiagram(diagram);
    }
    if (mermaidFallback) {
      return parseMermaidFlowchart(mermaidFallback);
    }
    return null;
  }, [diagram, mermaidFallback]);

  const { nodeRefsById, nodeDetailById } = useMemo(() => {
    const refsMap = new Map<string, ResolvedCodeReference[]>();
    const detailMap = new Map<string, string>();
    if (!effectiveDiagram) {
      return { nodeRefsById: refsMap, nodeDetailById: detailMap };
    }
    for (const node of effectiveDiagram.nodes) {
      const nodeText = node.detail ? `${node.label}\n${node.detail}` : node.label;
      const resolved = extractInlineCodeRefs(nodeText, allFiles, node.references, {
        symbolIndex,
        maxAutoCrossFileRefs: MAX_NODE_AUTO_REFS,
      });
      if (resolved.length > 0) {
        refsMap.set(node.id, resolved);
      }
      const resolvedDetail =
        node.detail?.trim() || inferDiagramNodeDetail(resolved, allFiles, whyNotes);
      if (resolvedDetail) {
        detailMap.set(node.id, resolvedDetail);
      }
    }
    return { nodeRefsById: refsMap, nodeDetailById: detailMap };
  }, [effectiveDiagram, allFiles, whyNotes, symbolIndex]);

  const lanes = useMemo(() => {
    if (!effectiveDiagram) {
      return [];
    }
    const groups: ReviewDiagramGroup[] = effectiveDiagram.groups ?? [];
    const nodeGroupMap = new Map<string, string>();
    const byGroup = new Map<string, ReviewDiagramNode[]>();

    for (const g of groups) {
      byGroup.set(g.id, []);
    }
    const ungrouped: ReviewDiagramNode[] = [];
    for (const n of effectiveDiagram.nodes) {
      if (n.group && byGroup.has(n.group)) {
        byGroup.get(n.group)!.push(n);
        nodeGroupMap.set(n.id, n.group);
      } else {
        ungrouped.push(n);
        nodeGroupMap.set(n.id, UNGROUPED_LANE_ID);
      }
    }

    const edges = effectiveDiagram.edges ?? [];
    const result: Array<{
      id: string;
      key: string;
      title: string;
      tone: string;
      explicit: boolean;
      tracks: ReturnType<typeof layoutDiagramTracks>;
      edges: ReviewDiagramEdge[];
    }> = [];

    for (const g of groups) {
      const gNodes = byGroup.get(g.id) ?? [];
      if (gNodes.length === 0) {
        continue;
      }
      const gEdges = edges.filter(
        (e) => nodeGroupMap.get(e.from) === g.id && nodeGroupMap.get(e.to) === g.id,
      );
      result.push({
        id: g.id,
        key: `grp:${g.id}`,
        title: g.title,
        tone: g.tone || "neutral",
        explicit: true,
        tracks: layoutDiagramTracks(gNodes, gEdges),
        edges: gEdges,
      });
    }

    if (ungrouped.length > 0) {
      const uEdges = edges.filter(
        (e) =>
          nodeGroupMap.get(e.from) === UNGROUPED_LANE_ID &&
          nodeGroupMap.get(e.to) === UNGROUPED_LANE_ID,
      );
      result.push({
        id: UNGROUPED_LANE_ID,
        key: "ungrouped",
        title: groups.length > 0 ? "Other steps" : "",
        tone: "neutral",
        explicit: groups.length > 0,
        tracks: layoutDiagramTracks(ungrouped, uEdges),
        edges: uEdges,
      });
    }

    return result;
  }, [effectiveDiagram]);

  const crossHandoffsByNode = useMemo(() => {
    const map = new Map<
      string,
      Array<{ edge: ReviewDiagramEdge; targetNode: ReviewDiagramNode; targetGroupTitle?: string }>
    >();
    if (!effectiveDiagram?.edges) {
      return map;
    }
    const groupTitleById = new Map(
      (effectiveDiagram.groups ?? []).map((g) => [g.id, g.title] as const),
    );
    const nodeById = new Map(effectiveDiagram.nodes.map((n) => [n.id, n] as const));
    for (const edge of effectiveDiagram.edges) {
      const fromNode = nodeById.get(edge.from);
      const toNode = nodeById.get(edge.to);
      if (!fromNode || !toNode) {
        continue;
      }
      const fromGrp = fromNode.group || UNGROUPED_LANE_ID;
      const toGrp = toNode.group || UNGROUPED_LANE_ID;
      if (fromGrp === toGrp) {
        continue;
      }
      const list = map.get(fromNode.id) ?? [];
      list.push({
        edge,
        targetNode: toNode,
        targetGroupTitle: toNode.group ? groupTitleById.get(toNode.group) : undefined,
      });
      map.set(fromNode.id, list);
    }
    return map;
  }, [effectiveDiagram]);

  const laneRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const tracksRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const nodeElRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  const [edgeLayout, setEdgeLayout] = useState<
    Record<string, { width: number; height: number; paths: ComputedEdgePath[] }>
  >({});
  const [focusedNodeId, setFocusedNodeId] = useState<string | null>(null);

  useEffect(() => {
    setExpanded(null);
    setFocusedNodeId(null);
    setHoveredNodeId(null);
  }, [diagram, mermaidFallback]);

  const highlightNodeId = hoveredNodeId ?? focusedNodeId ?? expanded?.nodeId ?? null;

  const focusNode = useCallback((targetId: string) => {
    setFocusedNodeId(targetId);
    const targetEl = nodeElRefs.current.get(targetId);
    targetEl?.scrollIntoView({ behavior: "smooth", block: "center" });
  }, []);

  const measureEdges = useCallback(() => {
    const nextLanes: Record<string, { width: number; height: number; paths: ComputedEdgePath[] }> = {};
    for (const lane of lanes) {
      const container = laneRefs.current.get(lane.key);
      if (!container) {
        continue;
      }
      const cRect = container.getBoundingClientRect();
      const sLeft = container.scrollLeft;
      const sTop = container.scrollTop;
      const laneNodeRects = new Map<string, RelativeRect>();
      for (const track of lane.tracks) {
        const trackNodes = track.kind === "chain" ? track.nodes : track.layers.flat();
        for (const n of trackNodes) {
          const el = nodeElRefs.current.get(n.id);
          if (el) {
            laneNodeRects.set(n.id, measureRelativeRect(el, cRect, sLeft, sTop));
          }
        }
      }
      const rawPaths: ComputedEdgePath[] = [];
      lane.edges.forEach((edge, idx) => {
        const aRect = laneNodeRects.get(edge.from);
        const bRect = laneNodeRects.get(edge.to);
        if (!aRect || !bRect) {
          return;
        }
        rawPaths.push(computeEdgeGeometry(aRect, bRect, edge, idx, laneNodeRects));
      });
      // Measure in-flow .diagram-tracks so absolute SVG overlays do not pin scrollWidth across resizes.
      const tracksEl = tracksRefs.current.get(lane.key);
      const cs = getComputedStyle(container);
      const padRight = Number.parseFloat(cs.paddingRight) || 0;
      const padBottom = Number.parseFloat(cs.paddingBottom) || 0;
      const width = tracksEl
        ? Math.max(
            container.clientWidth,
            Math.ceil(tracksEl.offsetLeft + tracksEl.scrollWidth + padRight),
          )
        : container.clientWidth;
      const height = tracksEl
        ? Math.max(
            container.clientHeight,
            Math.ceil(tracksEl.offsetTop + tracksEl.scrollHeight + padBottom),
          )
        : container.clientHeight;
      nextLanes[lane.key] = {
        width,
        height,
        paths: resolveEdgeLabelOverlaps(rawPaths, height),
      };
    }

    setEdgeLayout(nextLanes);
  }, [lanes]);

  useLayoutEffect(() => {
    if (!effectiveDiagram) {
      return;
    }
    const frame = requestAnimationFrame(measureEdges);
    const observer = new ResizeObserver(() => {
      measureEdges();
    });
    for (const el of laneRefs.current.values()) {
      observer.observe(el);
    }
    for (const el of tracksRefs.current.values()) {
      observer.observe(el);
    }
    for (const el of nodeElRefs.current.values()) {
      observer.observe(el);
    }
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [effectiveDiagram, expanded, measureEdges]);

  if (!effectiveDiagram) {
    if (!mermaidFallback?.trim()) {
      return null;
    }
    return (
      <div className="diagram-root">
        <div className="diagram-raw-fallback">
          <div className="diagram-raw-label">Diagram source</div>
          <pre className="md-code-block">
            <code>{mermaidFallback}</code>
          </pre>
        </div>
      </div>
    );
  }

  const direction = effectiveDiagram.direction === "tb" ? "tb" : "lr";

  const renderNodeCard = (node: ReviewDiagramNode, laneId: string) => {
    const refs = nodeRefsById.get(node.id) ?? [];
    const detailText = nodeDetailById.get(node.id);
    const handoffs = crossHandoffsByNode.get(node.id) ?? [];
    const role = node.role && node.role !== "default" ? node.role : "";
    const roleLabel = role ? ROLE_LABELS[role as ReviewDiagramRole] ?? role : "";
    const isExpandedNode = expanded?.nodeId === node.id || focusedNodeId === node.id;

    return (
      <div
        key={node.id}
        ref={(el) => {
          if (el) {
            nodeElRefs.current.set(node.id, el);
          } else {
            nodeElRefs.current.delete(node.id);
          }
        }}
        data-node-id={node.id}
        className={[
          "diagram-node",
          role ? `diagram-node--${role}` : "",
          isExpandedNode ? "diagram-node--active" : "",
        ]
          .filter(Boolean)
          .join(" ")}
        onMouseEnter={() => setHoveredNodeId(node.id)}
        onMouseLeave={() => setHoveredNodeId((prev) => (prev === node.id ? null : prev))}
      >
        {roleLabel ? (
          <div className="diagram-node-top">
            <span className={`diagram-role-badge diagram-role-badge--${role}`}>
              {roleLabel}
            </span>
          </div>
        ) : null}
        <div className="diagram-node-label">
          <InlineCodeText text={node.label} />
        </div>
        {detailText ? (
          <div className="diagram-node-detail">
            <InlineCodeText text={detailText} />
          </div>
        ) : null}
        {handoffs.length > 0 ? (
          <div className="diagram-handoffs">
            {handoffs.map((h, hIdx) => (
              <button
                key={`${h.edge.from}->${h.edge.to}#${hIdx}`}
                type="button"
                className="diagram-handoff-chip"
                onClick={() => focusNode(h.targetNode.id)}
                title={
                  h.targetGroupTitle
                    ? `Jump to ${h.targetGroupTitle}: ${h.targetNode.label}`
                    : `Jump to ${h.targetNode.label}`
                }
              >
                <ArrowRight size={11} />
                {h.edge.label ? (
                  <span className="diagram-handoff-edge">{h.edge.label}</span>
                ) : null}
                <span className="diagram-handoff-target">{h.targetNode.label}</span>
              </button>
            ))}
          </div>
        ) : null}
        {refs.length > 0 ? (
          <div className="diagram-node-refs">
            {refs.map((ref) => (
              <CodeReferenceChip
                key={ref.key}
                refItem={ref}
                compact
                isOpen={
                  expanded?.laneId === laneId &&
                  expanded?.nodeId === node.id &&
                  expanded?.refKey === ref.key
                }
                onToggle={() =>
                  setExpanded((prev) =>
                    prev?.laneId === laneId &&
                    prev?.nodeId === node.id &&
                    prev?.refKey === ref.key
                      ? null
                      : { laneId, nodeId: node.id, refKey: ref.key },
                  )
                }
              />
            ))}
          </div>
        ) : null}
      </div>
    );
  };

  return (
    <div className="diagram-root">
      {effectiveDiagram.title || effectiveDiagram.subtitle ? (
        <div className="diagram-head">
          {effectiveDiagram.title ? (
            <div className="diagram-title">{effectiveDiagram.title}</div>
          ) : null}
          {effectiveDiagram.subtitle ? (
            <div className="diagram-subtitle">
              <InlineCodeText text={effectiveDiagram.subtitle} />
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="diagram-stage">
        {lanes.map((lane, laneIdx) => {
          const laneSvg = edgeLayout[lane.key];
          const activeRef =
            expanded?.laneId === lane.key
              ? (nodeRefsById.get(expanded.nodeId) ?? []).find(
                  (r) => r.key === expanded.refKey,
                ) ?? null
              : null;

          return (
            <section
              key={lane.key}
              className={`diagram-lane diagram-lane--${lane.tone}`}
              aria-label={lane.title || "Flow diagram"}
            >
              {lane.explicit && lane.title ? (
                <div className="diagram-lane-header">
                  <span className="diagram-lane-title">{lane.title}</span>
                </div>
              ) : null}

              <div
                ref={(el) => {
                  if (el) {
                    laneRefs.current.set(lane.key, el);
                  } else {
                    laneRefs.current.delete(lane.key);
                  }
                }}
                className="diagram-lane-canvas"
              >
                {laneSvg ? (
                  <DiagramSvgLayer
                    paths={laneSvg.paths}
                    width={laneSvg.width}
                    height={laneSvg.height}
                    markerDefaultId={`${reactId}-lane-${laneIdx}-def`}
                    markerActiveId={`${reactId}-lane-${laneIdx}-act`}
                    highlightNodeId={highlightNodeId}
                  />
                ) : null}

                <div
                  ref={(el) => {
                    if (el) {
                      tracksRefs.current.set(lane.key, el);
                    } else {
                      tracksRefs.current.delete(lane.key);
                    }
                  }}
                  className="diagram-tracks"
                >
                  {lane.tracks.map((track, tIdx) => {
                    if (track.kind === "chain") {
                      const cols =
                        direction === "tb" ? 1 : Math.min(3, Math.max(1, track.nodes.length));
                      const colGap =
                        direction === "lr"
                          ? computeTrackColumnGap(track.edges, cols, 44)
                          : undefined;
                      const hasLabeledEdge = track.edges.some((e) => Boolean(e.label?.trim()));
                      const chainStyle =
                        colGap || hasLabeledEdge
                          ? {
                              ...(colGap ? { columnGap: colGap } : {}),
                              ...(hasLabeledEdge ? { rowGap: "46px" } : {}),
                            }
                          : undefined;
                      return (
                        <div
                          key={`${lane.key}-t-${tIdx}`}
                          className={`diagram-chain diagram-chain--cols-${cols}`}
                          style={chainStyle}
                        >
                          {track.nodes.map((node) => renderNodeCard(node, lane.key))}
                        </div>
                      );
                    }
                    const colGap =
                      direction === "lr"
                        ? computeTrackColumnGap(track.edges, track.layers.length, 80)
                        : undefined;
                    return (
                      <div
                        key={`${lane.key}-t-${tIdx}`}
                        className={`diagram-dag diagram-dag--${direction}`}
                        style={colGap ? { columnGap: colGap } : undefined}
                      >
                        {track.layers.map((layerNodes, lIdx) => (
                          <div key={`${lane.key}-l-${lIdx}`} className="diagram-dag-layer">
                            {layerNodes.map((node) => renderNodeCard(node, lane.key))}
                          </div>
                        ))}
                      </div>
                    );
                  })}
                </div>
              </div>

              {activeRef ? (
                <div className="diagram-drawer-slot">
                  <CodeReferenceDrawer
                    activeRef={activeRef}
                    theme={theme}
                    onJumpToFile={onJumpToFile}
                  />
                </div>
              ) : null}
            </section>
          );
        })}
      </div>
    </div>
  );
}
