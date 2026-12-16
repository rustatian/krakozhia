import { structuredPatch } from "diff";
import type {
  FileChangeType,
  ReviewCommentThread,
  ReviewWhyNote,
} from "../types";
import { splitContentLines } from "./reviewUtils";

export type CodeCanvasMode = "original" | "final" | "diff";

export interface LineRangeAnchor {
  start: number;
  end: number;
  anchorOnly: boolean;
}

export interface MiniDiffLine {
  kind: "ctx" | "del" | "add";
  text: string;
}

export interface WalkthroughItem {
  id: string;
  index: number;
  kind: "change" | "annotation";
  changeKind: "added" | "modified" | "deleted" | "note";
  title: string;
  originalRange: LineRangeAnchor;
  finalRange: LineRangeAnchor;
  addedCount: number;
  deletedCount: number;
  diffLines: MiniDiffLine[];
  whyNotes: ReviewWhyNote[];
  threads: ReviewCommentThread[];
}

export interface WalkthroughModel {
  items: WalkthroughItem[];
  fileWhyNotes: ReviewWhyNote[];
  topThreads: ReviewCommentThread[];
}

export interface FileFolderGroup<T extends { path: string }> {
  folder: string;
  entries: Array<{
    file: T;
    baseName: string;
    orderIndex: number;
  }>;
}

export interface OrthogonalConnector {
  startX: number;
  startY: number;
  endX: number;
  endY: number;
  pathD: string;
}

export function resolveEffectiveCodeMode(
  preferred: CodeCanvasMode,
  changeType: FileChangeType,
  beforeContent: string,
  afterContent: string,
): CodeCanvasMode {
  if (changeType === "context") {
    return "final";
  }
  if (preferred === "diff") {
    return "diff";
  }
  if (preferred === "original" && changeType === "added" && !beforeContent) {
    return "final";
  }
  if (preferred === "final" && changeType === "deleted" && !afterContent) {
    return "original";
  }
  return preferred;
}

function clampLine(line: number, maxLine: number): number {
  if (maxLine <= 0) {
    return 1;
  }
  return Math.min(Math.max(1, line), maxLine);
}

function summarizeWhyTitle(notes: ReviewWhyNote[], fallback: string): string {
  for (const note of notes) {
    const cleaned = note.body_md
      .replace(/```[\s\S]*?```/g, " ")
      .replace(/`([^`]+)`/g, "$1")
      .replace(/^\s*[-*#>]+\s*/gm, "")
      .replace(/\s+/g, " ")
      .trim();
    if (!cleaned) {
      continue;
    }
    const sentenceEnd = cleaned.search(/[.!?](?:\s|$)/);
    const first = sentenceEnd >= 0 ? cleaned.slice(0, sentenceEnd + 1) : cleaned;
    return first.length > 84 ? `${first.slice(0, 81).trimEnd()}...` : first;
  }
  return fallback;
}

function rangeDistance(aStart: number, aEnd: number, bStart: number, bEnd: number): number {
  if (aEnd < bStart) {
    return bStart - aEnd;
  }
  if (bEnd < aStart) {
    return aStart - bEnd;
  }
  return 0;
}

interface RawHunk {
  id: string;
  changeKind: "added" | "modified" | "deleted";
  originalRange: LineRangeAnchor;
  finalRange: LineRangeAnchor;
  addedCount: number;
  deletedCount: number;
  diffLines: MiniDiffLine[];
  whyNotes: ReviewWhyNote[];
  threads: ReviewCommentThread[];
}

function buildDiffHunks(
  beforeContent: string,
  afterContent: string,
  changeType: FileChangeType,
): RawHunk[] {
  if (changeType === "context" || beforeContent === afterContent) {
    return [];
  }
  const beforeLines = splitContentLines(beforeContent);
  const afterLines = splitContentLines(afterContent);
  const patch = structuredPatch("before", "after", beforeContent, afterContent, "", "", {
    context: 0,
  });

  return patch.hunks.map((h, idx) => {
    const delLines: string[] = [];
    const addLines: string[] = [];
    const diffLines: MiniDiffLine[] = [];

    const preIdx = h.newLines > 0 ? h.newStart - 2 : h.oldStart - 2;
    const preSource = h.newLines > 0 ? afterLines : beforeLines;
    if (preIdx >= 0 && preIdx < preSource.length) {
      diffLines.push({ kind: "ctx", text: preSource[preIdx] });
    }

    for (const rawLine of h.lines) {
      if (rawLine.startsWith("\\ No newline")) {
        continue;
      }
      if (rawLine.startsWith("-")) {
        const text = rawLine.slice(1);
        delLines.push(text);
        diffLines.push({ kind: "del", text });
      } else if (rawLine.startsWith("+")) {
        const text = rawLine.slice(1);
        addLines.push(text);
        diffLines.push({ kind: "add", text });
      }
    }

    const postIdx =
      h.newLines > 0 ? h.newStart + h.newLines - 1 : h.oldStart + h.oldLines - 1;
    const postSource = h.newLines > 0 ? afterLines : beforeLines;
    if (postIdx >= 0 && postIdx < postSource.length) {
      diffLines.push({ kind: "ctx", text: postSource[postIdx] });
    }

    const originalRange: LineRangeAnchor =
      h.oldLines > 0
        ? {
            start: clampLine(h.oldStart, beforeLines.length),
            end: clampLine(h.oldStart + h.oldLines - 1, beforeLines.length),
            anchorOnly: false,
          }
        : {
            start: clampLine(Math.max(1, h.oldStart - 1), beforeLines.length),
            end: clampLine(Math.max(1, h.oldStart - 1), beforeLines.length),
            anchorOnly: true,
          };

    const finalRange: LineRangeAnchor =
      h.newLines > 0
        ? {
            start: clampLine(h.newStart, afterLines.length),
            end: clampLine(h.newStart + h.newLines - 1, afterLines.length),
            anchorOnly: false,
          }
        : {
            start: clampLine(Math.max(1, h.newStart - 1), afterLines.length),
            end: clampLine(Math.max(1, h.newStart - 1), afterLines.length),
            anchorOnly: true,
          };

    let changeKind: RawHunk["changeKind"] = "modified";
    if (delLines.length === 0 && addLines.length > 0) {
      changeKind = "added";
    } else if (addLines.length === 0 && delLines.length > 0) {
      changeKind = "deleted";
    }

    return {
      id: `hunk-${idx + 1}`,
      changeKind,
      originalRange,
      finalRange,
      addedCount: addLines.length,
      deletedCount: delLines.length,
      diffLines,
      whyNotes: [],
      threads: [],
    };
  });
}

function findMatchingHunk(
  hunks: RawHunk[],
  side: "after" | "before",
  startLine: number,
  endLine: number,
): RawHunk | null {
  const s = Math.min(startLine, endLine);
  const e = Math.max(startLine, endLine);
  let best: RawHunk | null = null;
  let bestDist = Number.POSITIVE_INFINITY;

  for (const hunk of hunks) {
    const range = side === "before" ? hunk.originalRange : hunk.finalRange;
    const dist = rangeDistance(s, e, range.start, range.end);
    // Attach to overlapping hunks, or adjacent hunks within 1 line.
    if (dist <= 1 && dist < bestDist) {
      best = hunk;
      bestDist = dist;
    }
  }
  return best;
}

export function buildWalkthroughModel(params: {
  beforeContent: string;
  afterContent: string;
  changeType: FileChangeType;
  revision: number;
  whyNotes: ReviewWhyNote[];
  threads: ReviewCommentThread[];
}): WalkthroughModel {
  const { beforeContent, afterContent, changeType, revision, whyNotes, threads } = params;
  const beforeLineCount = splitContentLines(beforeContent).length;
  const afterLineCount = splitContentLines(afterContent).length;

  const hunks = buildDiffHunks(beforeContent, afterContent, changeType);
  const fileWhyNotes: ReviewWhyNote[] = [];
  const orphanWhyNotes: ReviewWhyNote[] = [];
  const topThreads: ReviewCommentThread[] = [];
  const orphanThreads: ReviewCommentThread[] = [];

  for (const note of whyNotes) {
    if (note.side === "file" || note.start_line <= 0) {
      fileWhyNotes.push(note);
      continue;
    }
    const targetSide = note.side === "before" ? "before" : "after";
    const matched = findMatchingHunk(hunks, targetSide, note.start_line, note.end_line);
    if (matched) {
      matched.whyNotes.push(note);
    } else {
      orphanWhyNotes.push(note);
    }
  }

  for (const thread of threads) {
    const r = thread.root;
    if (r.side === "general" || r.revision !== revision || r.start_line <= 0) {
      topThreads.push(thread);
      continue;
    }
    const maxLine = r.side === "before" ? beforeLineCount : afterLineCount;
    if (r.end_line < 1 || (maxLine > 0 && r.end_line > maxLine)) {
      topThreads.push(thread);
      continue;
    }
    const matched = findMatchingHunk(hunks, r.side, r.start_line, r.end_line);
    if (matched) {
      matched.threads.push(thread);
    } else {
      orphanThreads.push(thread);
    }
  }

  const standaloneAnnotations: Array<{
    sortLine: number;
    item: Omit<WalkthroughItem, "index">;
  }> = [];

  for (const note of orphanWhyNotes) {
    const start = Math.max(1, note.start_line);
    const end = Math.max(start, note.end_line);
    const range: LineRangeAnchor = { start, end, anchorOnly: false };
    standaloneAnnotations.push({
      sortLine: start,
      item: {
        id: `why-${note.id}`,
        kind: "annotation",
        changeKind: "note",
        title: summarizeWhyTitle([note], `Note L${start}`),
        originalRange:
          note.side === "before"
            ? range
            : { start: clampLine(start, beforeLineCount), end: clampLine(end, beforeLineCount), anchorOnly: beforeLineCount === 0 },
        finalRange:
          note.side === "after"
            ? range
            : { start: clampLine(start, afterLineCount), end: clampLine(end, afterLineCount), anchorOnly: afterLineCount === 0 },
        addedCount: 0,
        deletedCount: 0,
        diffLines: [],
        whyNotes: [note],
        threads: [],
      },
    });
  }

  for (const thread of orphanThreads) {
    const r = thread.root;
    const start = Math.max(1, r.start_line);
    const end = Math.max(start, r.end_line);
    const existing = standaloneAnnotations.find(
      (entry) =>
        rangeDistance(start, end, entry.item.finalRange.start, entry.item.finalRange.end) === 0,
    );
    if (existing) {
      existing.item.threads.push(thread);
      continue;
    }
    const range: LineRangeAnchor = { start, end, anchorOnly: false };
    const snippetTitle = r.body.replace(/\s+/g, " ").trim();
    const shortTitle =
      snippetTitle.length > 72 ? `${snippetTitle.slice(0, 69).trimEnd()}...` : snippetTitle;
    standaloneAnnotations.push({
      sortLine: start,
      item: {
        id: `thread-${r.id}`,
        kind: "annotation",
        changeKind: "note",
        title: shortTitle || `Question on L${start}`,
        originalRange:
          r.side === "before"
            ? range
            : { start: clampLine(start, beforeLineCount), end: clampLine(end, beforeLineCount), anchorOnly: beforeLineCount === 0 },
        finalRange:
          r.side === "after"
            ? range
            : { start: clampLine(start, afterLineCount), end: clampLine(end, afterLineCount), anchorOnly: afterLineCount === 0 },
        addedCount: 0,
        deletedCount: 0,
        diffLines: [],
        whyNotes: [],
        threads: [thread],
      },
    });
  }

  const combined: Array<{ sortLine: number; item: Omit<WalkthroughItem, "index"> }> = [
    ...hunks.map((h) => {
      const rangeLabel =
        h.finalRange.start === h.finalRange.end
          ? `Line ${h.finalRange.start}`
          : `Lines ${h.finalRange.start}-${h.finalRange.end}`;
      const statsLabel =
        h.addedCount > 0 && h.deletedCount > 0
          ? `(+${h.addedCount} -${h.deletedCount})`
          : h.addedCount > 0
            ? `(+${h.addedCount})`
            : `(-${h.deletedCount})`;
      return {
        sortLine: h.finalRange.start,
        item: {
          id: h.id,
          kind: "change" as const,
          changeKind: h.changeKind,
          title: summarizeWhyTitle(h.whyNotes, `${rangeLabel} ${statsLabel}`),
          originalRange: h.originalRange,
          finalRange: h.finalRange,
          addedCount: h.addedCount,
          deletedCount: h.deletedCount,
          diffLines: h.diffLines,
          whyNotes: h.whyNotes,
          threads: h.threads,
        },
      };
    }),
    ...standaloneAnnotations,
  ];

  combined.sort((a, b) => a.sortLine - b.sortLine);

  return {
    items: combined.map((entry, idx) => ({
      ...entry.item,
      index: idx + 1,
    })),
    fileWhyNotes,
    topThreads,
  };
}

export function groupFilesByFolder<T extends { path: string }>(
  files: T[],
): FileFolderGroup<T>[] {
  const byFolder = new Map<string, FileFolderGroup<T>>();
  const ordered: FileFolderGroup<T>[] = [];

  files.forEach((file, idx) => {
    const slash = file.path.lastIndexOf("/");
    const folder = slash >= 0 ? file.path.slice(0, slash) : "";
    const baseName = slash >= 0 ? file.path.slice(slash + 1) : file.path;
    let group = byFolder.get(folder);
    if (!group) {
      group = { folder, entries: [] };
      byFolder.set(folder, group);
      ordered.push(group);
    }
    group.entries.push({ file, baseName, orderIndex: idx + 1 });
  });

  return ordered;
}

export function computeOrthogonalConnector(
  anchor: { right: number; midY: number },
  card: { left: number; anchorY: number },
): OrthogonalConnector | null {
  const gap = card.left - anchor.right;
  if (gap < 12) {
    return null;
  }
  const startX = Math.round(anchor.right);
  const startY = Math.round(anchor.midY);
  const endX = Math.round(card.left);
  const endY = Math.round(card.anchorY);
  const midX = Math.round(startX + gap * 0.43);
  const arrowTipX = endX - 6;
  return {
    startX,
    startY,
    endX,
    endY,
    pathD: `M ${startX} ${startY} L ${midX} ${startY} L ${midX} ${endY} L ${arrowTipX} ${endY}`,
  };
}

export function getActiveRangeForMode(
  item: WalkthroughItem,
  mode: CodeCanvasMode,
): LineRangeAnchor {
  return mode === "original" ? item.originalRange : item.finalRange;
}

export interface WalkthroughCardDiffLine {
  kind: "del" | "add";
  text: string;
}

export type WalkthroughCardChangeView =
  | {
      kind: "lines";
      label: "Change" | "Previous";
      lines: WalkthroughCardDiffLine[];
    }
  | {
      kind: "notice";
      label: "Change";
      notice: string;
    };

/** Selects the complementary change lines or summary notice for an active walkthrough card. */
export function getWalkthroughCardChangeView(
  item: Pick<WalkthroughItem, "diffLines" | "addedCount" | "deletedCount">,
  codeMode: CodeCanvasMode,
): WalkthroughCardChangeView | null {
  if (codeMode === "diff" || item.diffLines.length === 0) {
    return null;
  }
  const isOriginal = codeMode === "original";
  const targetKind = isOriginal ? "add" : "del";
  const lines = item.diffLines.filter(
    (d): d is WalkthroughCardDiffLine => d.kind === targetKind,
  );
  if (lines.length > 0) {
    return {
      kind: "lines",
      label: isOriginal ? "Change" : "Previous",
      lines,
    };
  }
  const oppositeCount = isOriginal ? item.deletedCount : item.addedCount;
  if (oppositeCount <= 0) {
    return null;
  }
  const verb = isOriginal ? "removed" : "added";
  return {
    kind: "notice",
    label: "Change",
    notice:
      oppositeCount === 1
        ? `1 line ${verb}`
        : `${oppositeCount} lines ${verb}`,
  };
}

export const WALKTHROUGH_RAIL_MIN_WIDTH = 320;
export const WALKTHROUGH_EDITOR_MIN_WIDTH = 320;

export function clampWalkthroughRailWidth(width: number, stageWidth: number): number {
  if (!Number.isFinite(width)) {
    return WALKTHROUGH_RAIL_MIN_WIDTH;
  }
  const rounded = Math.round(width);
  if (stageWidth <= 0) {
    return Math.max(WALKTHROUGH_RAIL_MIN_WIDTH, rounded);
  }
  const maxWidth = Math.max(
    WALKTHROUGH_RAIL_MIN_WIDTH,
    Math.floor(stageWidth - WALKTHROUGH_EDITOR_MIN_WIDTH),
  );
  return Math.min(maxWidth, Math.max(WALKTHROUGH_RAIL_MIN_WIDTH, rounded));
}

export function parseSavedWalkthroughRailWidth(raw: string | null): number | null {
  if (!raw) {
    return null;
  }
  const parsed = Number(raw);
  if (!Number.isFinite(parsed) || parsed < WALKTHROUGH_RAIL_MIN_WIDTH) {
    return null;
  }
  return Math.round(parsed);
}

export function computeRailScrollTop(params: {
  railTop: number;
  railHeight: number;
  railScrollTop: number;
  cardTop: number;
  cardHeight: number;
  padding?: number;
}): number | null {
  const { railTop, railHeight, railScrollTop, cardTop, cardHeight, padding = 12 } = params;
  if (railHeight <= 0) {
    return null;
  }
  const cardOffsetTop = railScrollTop + (cardTop - railTop);
  const cardOffsetBottom = cardOffsetTop + cardHeight;
  const visibleTop = railScrollTop + padding;
  const visibleBottom = railScrollTop + railHeight - padding;

  if (cardHeight <= railHeight - padding * 2) {
    if (cardOffsetTop >= visibleTop && cardOffsetBottom <= visibleBottom) {
      return null;
    }
    if (cardOffsetTop >= visibleTop && cardOffsetTop <= visibleBottom) {
      return Math.max(0, Math.round(cardOffsetBottom - railHeight + padding));
    }
    const maxOffset = Math.max(padding, railHeight - cardHeight - padding);
    const desiredOffset = Math.min(maxOffset, Math.max(padding, Math.round(railHeight * 0.16)));
    return Math.max(0, Math.round(cardOffsetTop - desiredOffset));
  }

  if (cardOffsetTop >= railScrollTop && cardOffsetTop <= visibleTop + 24) {
    return null;
  }
  return Math.max(0, Math.round(cardOffsetTop - padding));
}

export interface CardThreadsStatusAction {
  nextStatus: "resolved" | "open";
  targetCommentIDs: number[];
  label: "Resolve" | "Reopen";
}

/** Returns the single header Resolve or Reopen action for threads anchored to one walkthrough card. */
export function getCardThreadsStatusAction(
  threads: Pick<ReviewCommentThread, "root">[],
): CardThreadsStatusAction | null {
  if (threads.length === 0) {
    return null;
  }
  const unresolvedIDs = threads
    .filter((t) => t.root.status !== "resolved")
    .map((t) => t.root.id);
  if (unresolvedIDs.length > 0) {
    return {
      nextStatus: "resolved",
      targetCommentIDs: unresolvedIDs,
      label: "Resolve",
    };
  }
  return {
    nextStatus: "open",
    targetCommentIDs: threads.map((t) => t.root.id),
    label: "Reopen",
  };
}

export interface DiffModelSnapshot {
  filePath: string;
  langId: string;
  beforeContent: string;
  afterContent: string;
}

/** Returns true when Monaco diff models must be replaced for the next snapshot. */
export function shouldReplaceDiffModels(
  prev: DiffModelSnapshot | null,
  next: DiffModelSnapshot,
): boolean {
  if (!prev) {
    return true;
  }
  return (
    prev.filePath !== next.filePath ||
    prev.langId !== next.langId ||
    prev.beforeContent !== next.beforeContent ||
    prev.afterContent !== next.afterContent
  );
}

/** Resolves the comment anchor side and line range for a walkthrough item. */
export function walkthroughItemAnchor(
  item: Pick<WalkthroughItem, "changeKind" | "originalRange" | "finalRange">,
): { side: "after" | "before"; range: LineRangeAnchor } {
  if (item.changeKind === "deleted" && !item.originalRange.anchorOnly) {
    return { side: "before", range: item.originalRange };
  }
  return { side: "after", range: item.finalRange };
}

/** Builds a collision-free draft key scoped to review/tutorial, revision, file, side, and anchor. */
export function walkthroughDraftKey(
  scopeKey: string,
  revision: number,
  filePath: string,
  item: Pick<WalkthroughItem, "id" | "changeKind" | "originalRange" | "finalRange">,
): string {
  const { side, range } = walkthroughItemAnchor(item);
  return `${scopeKey}:${revision}:${filePath}:${side}:${range.start}-${range.end}:${item.id}`;
}
