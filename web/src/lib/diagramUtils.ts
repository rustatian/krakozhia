import type {
  ReviewDiagram,
  ReviewDiagramEdge,
  ReviewDiagramGroup,
  ReviewDiagramNode,
  ReviewDiagramRole,
  ReviewDiagramTone,
} from "../types";

export interface DiagramChainTrack {
  kind: "chain";
  nodes: ReviewDiagramNode[];
  edges: ReviewDiagramEdge[];
}

export interface DiagramDagTrack {
  kind: "dag";
  layers: ReviewDiagramNode[][];
  edges: ReviewDiagramEdge[];
  nodeLayer: Map<string, number>;
}

export type DiagramTrack = DiagramChainTrack | DiagramDagTrack;

const GROUP_TONES: ReviewDiagramTone[] = ["neutral", "blue", "green", "amber", "purple"];

const KNOWN_ROLES = new Set<ReviewDiagramRole>([
  "default",
  "entry",
  "guard",
  "io",
  "warn",
  "error",
  "shutdown",
]);

function decodeHTMLEntities(text: string): string {
  return text
    .replaceAll("&amp;", "&")
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&quot;", '"')
    .replaceAll("&#39;", "'")
    .replaceAll("&apos;", "'")
    .replaceAll("&nbsp;", " ");
}

function splitLabelAndDetail(raw: string, fallbackId: string): { label: string; detail?: string } {
  let clean = raw.trim();
  if (
    clean.length >= 2 &&
    ((clean.startsWith('"') && clean.endsWith('"')) ||
      (clean.startsWith("'") && clean.endsWith("'")))
  ) {
    clean = clean.slice(1, -1);
  }
  clean = decodeHTMLEntities(clean)
    .replace(/<br\s*\/?>/gi, "\n")
    .replaceAll("\\n", "\n")
    .replace(/<\/?(?:code|b|strong|i|em|span)(?=\s|\/?>)[^>]*>/gi, "");

  const lines = clean
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

  if (lines.length === 0) {
    return { label: fallbackId };
  }
  if (lines.length === 1) {
    return { label: lines[0] };
  }
  return {
    label: lines[0],
    detail: lines.slice(1).join("\n"),
  };
}

function splitMermaidStatements(source: string): string[] {
  const statements: string[] = [];
  let current = "";
  let inDoubleQuote = false;
  let bracketDepth = 0;
  let parenDepth = 0;
  let braceDepth = 0;

  const flush = () => {
    const trimmed = current.trim();
    if (trimmed) {
      statements.push(trimmed);
    }
    current = "";
  };

  for (let i = 0; i < source.length; i += 1) {
    const ch = source[i];
    if (ch === "\r") {
      continue;
    }

    if (inDoubleQuote) {
      current += ch;
      if (ch === "\\" && i + 1 < source.length) {
        current += source[i + 1];
        i += 1;
        continue;
      }
      if (ch === '"') {
        inDoubleQuote = false;
      }
      continue;
    }

    if (ch === "%" && source[i + 1] === "%") {
      while (i + 1 < source.length && source[i + 1] !== "\n") {
        i += 1;
      }
      continue;
    }

    if (ch === "\n") {
      if (bracketDepth === 0 && parenDepth === 0 && braceDepth === 0) {
        flush();
      } else {
        current += "\n";
      }
      continue;
    }

    if (ch === ";" && bracketDepth === 0 && parenDepth === 0 && braceDepth === 0) {
      // Preserve `;` inside HTML entities (`&amp;`, `&#39;`).
      const tail = current.slice(Math.max(0, current.length - 8));
      if (/&(?:#\d+|#x[0-9a-fA-F]+|[A-Za-z]+)$/.test(tail)) {
        current += ch;
        continue;
      }
      flush();
      continue;
    }

    if (ch === '"') {
      inDoubleQuote = true;
    } else if (ch === "[") {
      bracketDepth += 1;
    } else if (ch === "]" && bracketDepth > 0) {
      bracketDepth -= 1;
    } else if (ch === "(") {
      parenDepth += 1;
    } else if (ch === ")" && parenDepth > 0) {
      parenDepth -= 1;
    } else if (ch === "{") {
      braceDepth += 1;
    } else if (ch === "}" && braceDepth > 0) {
      braceDepth -= 1;
    }
    current += ch;
  }

  flush();
  return statements;
}

interface ParsedOperand {
  id: string;
  explicitDef: boolean;
  label?: string;
  detail?: string;
  role?: ReviewDiagramRole;
}

function readBalancedWrapper(
  stmt: string,
  startPos: number,
): { raw: string; nextPos: number; role?: ReviewDiagramRole } | null {
  const twoChar = stmt.slice(startPos, startPos + 2);
  let open = "";
  let close = "";
  let role: ReviewDiagramRole | undefined;

  if (twoChar === "([" || twoChar === "[(" || twoChar === "((" || twoChar === "[[" || twoChar === "{{") {
    open = twoChar;
    if (twoChar === "([") close = "])";
    else if (twoChar === "[(") {
      close = ")]";
      role = "io";
    } else if (twoChar === "((") close = "))";
    else if (twoChar === "[[") close = "]]";
    else {
      close = "}}";
      role = "guard";
    }
  } else if (stmt[startPos] === "[" || stmt[startPos] === "(" || stmt[startPos] === "{") {
    open = stmt[startPos];
    close = open === "[" ? "]" : open === "(" ? ")" : "}";
    if (open === "{") {
      role = "guard";
    }
  } else {
    return null;
  }

  const openCh = open[0];
  const closeCh = close[close.length - 1];
  let depth = open.length === 2 ? 0 : 1;
  let i = startPos + open.length;
  let inDoubleQuote = false;

  if (open.length === 2) {
    // Wait for exact 2-char closing delimiter at depth 0 inside the outer wrapper.
    while (i < stmt.length) {
      const ch = stmt[i];
      if (inDoubleQuote) {
        if (ch === "\\" && i + 1 < stmt.length) {
          i += 2;
          continue;
        }
        if (ch === '"') {
          inDoubleQuote = false;
        }
        i += 1;
        continue;
      }
      if (ch === '"') {
        inDoubleQuote = true;
        i += 1;
        continue;
      }
      if (depth === 0 && stmt.slice(i, i + 2) === close) {
        return {
          raw: stmt.slice(startPos + 2, i),
          nextPos: i + 2,
          role,
        };
      }
      if (ch === openCh) {
        depth += 1;
      } else if (ch === closeCh && depth > 0) {
        depth -= 1;
      }
      i += 1;
    }
    return null;
  }

  while (i < stmt.length) {
    const ch = stmt[i];
    if (inDoubleQuote) {
      if (ch === "\\" && i + 1 < stmt.length) {
        i += 2;
        continue;
      }
      if (ch === '"') {
        inDoubleQuote = false;
      }
      i += 1;
      continue;
    }
    if (ch === '"') {
      inDoubleQuote = true;
      i += 1;
      continue;
    }
    if (ch === openCh) {
      depth += 1;
    } else if (ch === closeCh) {
      depth -= 1;
      if (depth === 0) {
        let inner = stmt.slice(startPos + 1, i);
        // Strip trapezoid/parallelogram decorators `[/.../]`, `[\...\]`.
        if (
          open === "[" &&
          inner.length >= 2 &&
          ((inner.startsWith("/") && inner.endsWith("/")) ||
            (inner.startsWith("\\") && inner.endsWith("\\")))
        ) {
          inner = inner.slice(1, -1);
        }
        return { raw: inner, nextPos: i + 1, role };
      }
    }
    i += 1;
  }
  return null;
}

function readOperand(stmt: string, pos: number): { operand: ParsedOperand; nextPos: number } | null {
  while (pos < stmt.length && /\s/.test(stmt[pos])) {
    pos += 1;
  }
  const idMatch = /^([A-Za-z0-9_]+(?:[.-][A-Za-z0-9_]+)*)/.exec(stmt.slice(pos));
  if (!idMatch) {
    return null;
  }
  const id = idMatch[1];
  pos += id.length;

  let explicitDef = false;
  let label: string | undefined;
  let detail: string | undefined;
  let role: ReviewDiagramRole | undefined;

  const wrapper = readBalancedWrapper(stmt, pos);
  if (wrapper) {
    explicitDef = true;
    pos = wrapper.nextPos;
    const split = splitLabelAndDetail(wrapper.raw, id);
    label = split.label;
    detail = split.detail;
    role = wrapper.role;
  }

  const classMatch = /^:::([A-Za-z0-9_-]+)/.exec(stmt.slice(pos));
  if (classMatch) {
    pos += classMatch[0].length;
    const cls = classMatch[1].toLowerCase() as ReviewDiagramRole;
    if (!role && KNOWN_ROLES.has(cls)) {
      role = cls;
    }
  }

  return {
    operand: { id, explicitDef, label, detail, role },
    nextPos: pos,
  };
}

interface ParsedConnector {
  style: "solid" | "dashed";
  label?: string;
  nextPos: number;
}

function readEdgeConnector(stmt: string, pos: number): ParsedConnector | null {
  while (pos < stmt.length && /\s/.test(stmt[pos])) {
    pos += 1;
  }
  const rest = stmt.slice(pos);

  // Dashed with inline label: `-. label .->` or `-. label .-`
  let m = /^-\.\s+([^\n]+?)\s+\.-+>?/.exec(rest);
  let consumed = 0;
  let style: "solid" | "dashed" = "solid";
  let label: string | undefined;

  if (m) {
    style = "dashed";
    label = m[1].trim();
    consumed = m[0].length;
  } else if ((m = /^--\s+([^\n]+?)\s+--+[>ox]?/.exec(rest))) {
    style = "solid";
    label = m[1].trim();
    consumed = m[0].length;
  } else if ((m = /^==\s+([^\n]+?)\s+==+>?/.exec(rest))) {
    style = "solid";
    label = m[1].trim();
    consumed = m[0].length;
  } else if ((m = /^<-\.+->|^-\.+->|^-\.+-/.exec(rest))) {
    style = "dashed";
    consumed = m[0].length;
  } else if ((m = /^<--+>|^--+>|^===+>|^---+|^===+/.exec(rest))) {
    style = "solid";
    consumed = m[0].length;
  } else {
    return null;
  }

  pos += consumed;
  while (pos < stmt.length && /\s/.test(stmt[pos])) {
    pos += 1;
  }

  if (stmt[pos] === "|") {
    const closePipe = stmt.indexOf("|", pos + 1);
    if (closePipe > pos + 1) {
      const pipeLabel = splitLabelAndDetail(stmt.slice(pos + 1, closePipe), "").label;
      if (pipeLabel) {
        label = pipeLabel;
      }
      pos = closePipe + 1;
    }
  }

  return { style, label, nextPos: pos };
}

function slugifyGroupID(title: string, used: Set<string>, index: number): string {
  const base = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
  let candidate = base || `group-${index}`;
  let suffix = 2;
  while (used.has(candidate)) {
    candidate = `${base || "group"}-${suffix}`;
    suffix += 1;
  }
  return candidate;
}

function parseSubgraphHeader(
  rawHeader: string,
  usedIDs: Set<string>,
  groupIndex: number,
): ReviewDiagramGroup {
  const header = rawHeader.trim();
  const explicitMatch = /^([A-Za-z0-9_.-]+)\s*\[(.+)\]$/.exec(header);
  if (explicitMatch) {
    let id = explicitMatch[1];
    if (usedIDs.has(id)) {
      id = slugifyGroupID(id, usedIDs, groupIndex);
    }
    usedIDs.add(id);
    const title = splitLabelAndDetail(explicitMatch[2], id).label;
    return {
      id,
      title,
      tone: GROUP_TONES[(groupIndex - 1) % GROUP_TONES.length],
    };
  }

  let title = header;
  if (
    title.length >= 2 &&
    ((title.startsWith('"') && title.endsWith('"')) ||
      (title.startsWith("'") && title.endsWith("'")))
  ) {
    title = title.slice(1, -1).trim();
  }
  title = decodeHTMLEntities(title);
  const id = slugifyGroupID(title, usedIDs, groupIndex);
  usedIDs.add(id);
  return {
    id,
    title: title || id,
    tone: GROUP_TONES[(groupIndex - 1) % GROUP_TONES.length],
  };
}

export function parseMermaidFlowchart(source: string): ReviewDiagram | null {
  const trimmedSource = source.trim();
  if (!trimmedSource) {
    return null;
  }

  const statements = splitMermaidStatements(trimmedSource);
  let headerIdx = -1;
  let direction: "lr" | "tb" = "lr";

  for (let i = 0; i < statements.length; i += 1) {
    const stmt = statements[i];
    if (stmt.startsWith("%%")) {
      continue;
    }
    const headerMatch = /^(?:flowchart|graph)(?:\s+(LR|RL|TD|TB))?\s*$/i.exec(stmt);
    if (!headerMatch) {
      return null;
    }
    const rawDir = (headerMatch[1] ?? "LR").toUpperCase();
    direction = rawDir === "TD" || rawDir === "TB" ? "tb" : "lr";
    headerIdx = i;
    break;
  }

  if (headerIdx < 0) {
    return null;
  }

  const groups: ReviewDiagramGroup[] = [];
  const usedGroupIDs = new Set<string>();
  const groupStack: string[] = [];

  const nodes: ReviewDiagramNode[] = [];
  const nodeMap = new Map<string, ReviewDiagramNode>();
  const edges: ReviewDiagramEdge[] = [];

  const ensureNode = (op: ParsedOperand) => {
    const activeGroup = groupStack[groupStack.length - 1];
    const existing = nodeMap.get(op.id);
    if (existing) {
      if (op.explicitDef && op.label) {
        existing.label = op.label;
        existing.detail = op.detail;
      }
      if (op.role && (!existing.role || existing.role === "default")) {
        existing.role = op.role;
      }
      if (op.explicitDef && !existing.group && activeGroup) {
        existing.group = activeGroup;
      }
      return existing;
    }
    const created: ReviewDiagramNode = {
      id: op.id,
      group: activeGroup,
      label: op.label ?? op.id,
      detail: op.detail,
      role: op.role,
    };
    nodeMap.set(op.id, created);
    nodes.push(created);
    return created;
  };

  for (let i = headerIdx + 1; i < statements.length; i += 1) {
    const stmt = statements[i];
    if (!stmt || stmt.startsWith("%%")) {
      continue;
    }
    if (/^(?:classDef|class|style|linkStyle|click|direction)(?:\s|$)/i.test(stmt)) {
      continue;
    }
    if (/^subgraph\b/i.test(stmt)) {
      const rest = stmt.slice("subgraph".length).trim();
      const grp = parseSubgraphHeader(rest, usedGroupIDs, groups.length + 1);
      groups.push(grp);
      groupStack.push(grp.id);
      continue;
    }
    if (/^end$/i.test(stmt)) {
      groupStack.pop();
      continue;
    }

    let pos = 0;
    const readOperandGroup = (): ParsedOperand[] | null => {
      const list: ParsedOperand[] = [];
      const first = readOperand(stmt, pos);
      if (!first) {
        return null;
      }
      list.push(first.operand);
      pos = first.nextPos;

      while (pos < stmt.length) {
        let probe = pos;
        while (probe < stmt.length && /\s/.test(stmt[probe])) {
          probe += 1;
        }
        if (stmt[probe] !== "&") {
          break;
        }
        const nextOp = readOperand(stmt, probe + 1);
        if (!nextOp) {
          break;
        }
        list.push(nextOp.operand);
        pos = nextOp.nextPos;
      }
      return list;
    };

    let leftOps = readOperandGroup();
    if (!leftOps || leftOps.length === 0) {
      continue;
    }
    for (const op of leftOps) {
      ensureNode(op);
    }

    while (pos < stmt.length) {
      const conn = readEdgeConnector(stmt, pos);
      if (!conn) {
        break;
      }
      pos = conn.nextPos;
      const rightOps = readOperandGroup();
      if (!rightOps || rightOps.length === 0) {
        break;
      }
      for (const op of rightOps) {
        ensureNode(op);
      }
      for (const src of leftOps) {
        for (const dst of rightOps) {
          edges.push({
            from: src.id,
            to: dst.id,
            label: conn.label,
            style: conn.style,
          });
        }
      }
      leftOps = rightOps;
    }
  }

  if (nodes.length === 0) {
    return null;
  }

  return {
    direction,
    groups: groups.length > 0 ? groups : undefined,
    nodes,
    edges: edges.length > 0 ? edges : undefined,
  };
}

export function layoutDiagramTracks(
  nodes: ReviewDiagramNode[],
  edges: ReviewDiagramEdge[],
): DiagramTrack[] {
  if (nodes.length === 0) {
    return [];
  }

  const nodeMap = new Map<string, ReviewDiagramNode>();
  const nodeOrder = new Map<string, number>();
  nodes.forEach((n, idx) => {
    nodeMap.set(n.id, n);
    nodeOrder.set(n.id, idx);
  });

  const outgoing = new Map<string, ReviewDiagramEdge[]>();
  const incoming = new Map<string, ReviewDiagramEdge[]>();
  const undirected = new Map<string, Set<string>>();

  for (const n of nodes) {
    outgoing.set(n.id, []);
    incoming.set(n.id, []);
    undirected.set(n.id, new Set());
  }

  const validEdges: ReviewDiagramEdge[] = [];
  for (const e of edges) {
    if (!nodeMap.has(e.from) || !nodeMap.has(e.to)) {
      continue;
    }
    validEdges.push(e);
    outgoing.get(e.from)?.push(e);
    incoming.get(e.to)?.push(e);
    if (e.from !== e.to) {
      undirected.get(e.from)?.add(e.to);
      undirected.get(e.to)?.add(e.from);
    }
  }

  const visitedComp = new Set<string>();
  const tracks: DiagramTrack[] = [];

  for (const startNode of nodes) {
    if (visitedComp.has(startNode.id)) {
      continue;
    }
    const queue = [startNode.id];
    const compIDs = new Set<string>([startNode.id]);
    visitedComp.add(startNode.id);

    for (let q = 0; q < queue.length; q += 1) {
      const cur = queue[q];
      for (const nextId of undirected.get(cur) ?? []) {
        if (!visitedComp.has(nextId)) {
          visitedComp.add(nextId);
          compIDs.add(nextId);
          queue.push(nextId);
        }
      }
    }

    const compNodes = [...compIDs]
      .map((id) => nodeMap.get(id)!)
      .sort((a, b) => (nodeOrder.get(a.id) ?? 0) - (nodeOrder.get(b.id) ?? 0));
    const compEdges = validEdges.filter((e) => compIDs.has(e.from) && compIDs.has(e.to));

    // Single node or unbranching acyclic linear chain.
    const canBeChain = compNodes.every((n) => {
      const inUnique = new Set(
        (incoming.get(n.id) ?? []).filter((e) => e.from !== n.id).map((e) => e.from),
      );
      const outUnique = new Set(
        (outgoing.get(n.id) ?? []).filter((e) => e.to !== n.id).map((e) => e.to),
      );
      return inUnique.size <= 1 && outUnique.size <= 1;
    });

    if (canBeChain) {
      if (compNodes.length === 1) {
        tracks.push({ kind: "chain", nodes: compNodes, edges: compEdges });
        continue;
      }
      const heads = compNodes.filter(
        (n) => (incoming.get(n.id) ?? []).filter((e) => e.from !== n.id).length === 0,
      );
      if (heads.length === 1) {
        const ordered: ReviewDiagramNode[] = [];
        const seenChain = new Set<string>();
        let cursorId: string | undefined = heads[0].id;
        while (cursorId && !seenChain.has(cursorId)) {
          const curNode: ReviewDiagramNode | undefined = nodeMap.get(cursorId);
          if (!curNode) {
            break;
          }
          seenChain.add(cursorId);
          ordered.push(curNode);
          const outList: ReviewDiagramEdge[] = outgoing.get(cursorId) ?? [];
          let nextId: string | undefined;
          for (const edge of outList) {
            if (edge.to !== cursorId) {
              nextId = edge.to;
              break;
            }
          }
          cursorId = nextId;
        }
        if (ordered.length === compNodes.length) {
          tracks.push({ kind: "chain", nodes: ordered, edges: compEdges });
          continue;
        }
      }
    }

    // Cycle-safe topological layering for branching DAGs / graphs.
    const inDeg = new Map<string, number>();
    for (const n of compNodes) {
      const uniqueIn = new Set(
        (incoming.get(n.id) ?? []).filter((e) => e.from !== n.id).map((e) => e.from),
      );
      inDeg.set(n.id, uniqueIn.size);
    }

    const topoOrder: ReviewDiagramNode[] = [];
    const remaining = new Set(compNodes.map((n) => n.id));
    const ready: ReviewDiagramNode[] = compNodes.filter((n) => (inDeg.get(n.id) ?? 0) === 0);

    while (remaining.size > 0) {
      if (ready.length === 0) {
        // Break cycle by picking remaining node with smallest in-degree, then input order.
        let pick: ReviewDiagramNode | null = null;
        let pickDeg = Number.MAX_SAFE_INTEGER;
        for (const n of compNodes) {
          if (!remaining.has(n.id)) {
            continue;
          }
          const d = inDeg.get(n.id) ?? 0;
          if (d < pickDeg) {
            pickDeg = d;
            pick = n;
          }
        }
        if (pick) {
          ready.push(pick);
        }
      }

      ready.sort((a, b) => (nodeOrder.get(a.id) ?? 0) - (nodeOrder.get(b.id) ?? 0));
      const cur = ready.shift()!;
      if (!remaining.has(cur.id)) {
        continue;
      }
      remaining.delete(cur.id);
      topoOrder.push(cur);

      const seenOut = new Set<string>();
      for (const e of outgoing.get(cur.id) ?? []) {
        if (!remaining.has(e.to) || seenOut.has(e.to)) {
          continue;
        }
        seenOut.add(e.to);
        const nextDeg = Math.max(0, (inDeg.get(e.to) ?? 0) - 1);
        inDeg.set(e.to, nextDeg);
        if (nextDeg === 0) {
          ready.push(nodeMap.get(e.to)!);
        }
      }
    }

    const topoIdx = new Map<string, number>();
    topoOrder.forEach((n, idx) => topoIdx.set(n.id, idx));

    const nodeLayer = new Map<string, number>();
    for (const n of topoOrder) {
      nodeLayer.set(n.id, 0);
    }
    for (const n of topoOrder) {
      const curLayer = nodeLayer.get(n.id) ?? 0;
      const curTopo = topoIdx.get(n.id) ?? 0;
      for (const e of outgoing.get(n.id) ?? []) {
        const targetTopo = topoIdx.get(e.to) ?? 0;
        if (targetTopo > curTopo) {
          const prevTargetLayer = nodeLayer.get(e.to) ?? 0;
          if (curLayer + 1 > prevTargetLayer) {
            nodeLayer.set(e.to, curLayer + 1);
          }
        }
      }
    }

    const maxLayer = Math.max(0, ...nodeLayer.values());
    const layers: ReviewDiagramNode[][] = Array.from({ length: maxLayer + 1 }, () => []);
    for (const n of compNodes) {
      layers[nodeLayer.get(n.id) ?? 0].push(n);
    }

    tracks.push({
      kind: "dag",
      layers: layers.filter((layer) => layer.length > 0),
      edges: compEdges,
      nodeLayer,
    });
  }

  return tracks;
}
