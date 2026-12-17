import { diffLines, diffWordsWithSpace } from "diff";
import type { ThemedToken } from "shiki/core";
import type {
  FileChangeType,
  ReviewAuditRun,
  ReviewAuditStatus,
  ReviewFinding,
  ReviewFindingMessage,
  ReviewFindingTriageStatus,
} from "../types";
import { splitContentLines } from "./reviewUtils";

export type DiffLayoutMode = "unified" | "split";

export interface IntralineSpan {
  start: number;
  end: number;
}

export interface DiffRow {
  key: string;
  kind: "ctx" | "del" | "add";
  beforeLine: number | null;
  afterLine: number | null;
  text: string;
  intralineSpans: IntralineSpan[];
}

export interface SplitDiffRow {
  key: string;
  left: DiffRow | null;
  right: DiffRow | null;
}

export interface DiffGapBlock {
  type: "gap";
  id: string;
  startIndex: number;
  endIndex: number; // exclusive index into full rows array
  lineCount: number;
  position: "top" | "middle" | "bottom";
  beforeStart: number | null;
  afterStart: number | null;
}

export interface DiffHunkBlock {
  type: "hunk";
  id: string;
  header: string;
  rows: DiffRow[];
}

export type DiffBlock = DiffGapBlock | DiffHunkBlock;

export interface HighlightSegment {
  text: string;
  color?: string;
  fontStyle?: number;
  highlighted: boolean;
}

export interface GroupedFinding {
  primary: ReviewFinding;
  reviewers: string[];
  duplicates: ReviewFinding[];
}

export interface GroupedFindingMessageEntry {
  message: ReviewFindingMessage;
  finding: ReviewFinding;
}

export interface LineRangeSelection {
  filePath: string;
  side: "before" | "after";
  startLine: number;
  endLine: number;
}

const DEFAULT_CONTEXT_LINES = 3;
const MAX_INTRALINE_LINE_LEN = 600;
const MAX_INTRALINE_BLOCK_LINES = 40;

function splitChangeValue(value: string): string[] {
  if (!value) {
    return [];
  }
  const normalized = value.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  if (normalized.endsWith("\n")) {
    lines.pop();
  }
  return lines;
}

function computeIntralinePair(
  beforeText: string,
  afterText: string,
): { delSpans: IntralineSpan[]; addSpans: IntralineSpan[] } {
  if (
    beforeText.length > MAX_INTRALINE_LINE_LEN ||
    afterText.length > MAX_INTRALINE_LINE_LEN ||
    beforeText === afterText
  ) {
    return { delSpans: [], addSpans: [] };
  }

  const parts = diffWordsWithSpace(beforeText, afterText);
  const delSpans: IntralineSpan[] = [];
  const addSpans: IntralineSpan[] = [];
  let beforePos = 0;
  let afterPos = 0;

  for (const part of parts) {
    const len = part.value.length;
    if (part.removed) {
      delSpans.push({ start: beforePos, end: beforePos + len });
      beforePos += len;
    } else if (part.added) {
      addSpans.push({ start: afterPos, end: afterPos + len });
      afterPos += len;
    } else {
      beforePos += len;
      afterPos += len;
    }
  }
  return { delSpans, addSpans };
}

function attachIntralineHighlights(rows: DiffRow[]): void {
  let i = 0;
  while (i < rows.length) {
    if (rows[i].kind !== "del") {
      i += 1;
      continue;
    }
    const delStart = i;
    while (i < rows.length && rows[i].kind === "del") {
      i += 1;
    }
    const delEnd = i;
    const addStart = i;
    while (i < rows.length && rows[i].kind === "add") {
      i += 1;
    }
    const addEnd = i;

    const delCount = delEnd - delStart;
    const addCount = addEnd - addStart;
    if (
      delCount === 0 ||
      addCount === 0 ||
      delCount > MAX_INTRALINE_BLOCK_LINES ||
      addCount > MAX_INTRALINE_BLOCK_LINES
    ) {
      continue;
    }
    const pairCount = Math.min(delCount, addCount);
    for (let k = 0; k < pairCount; k += 1) {
      const delRow = rows[delStart + k];
      const addRow = rows[addStart + k];
      const { delSpans, addSpans } = computeIntralinePair(delRow.text, addRow.text);
      delRow.intralineSpans = delSpans;
      addRow.intralineSpans = addSpans;
    }
  }
}

export function buildRawDiffRows(
  beforeContent: string,
  afterContent: string,
  changeType: FileChangeType,
): DiffRow[] {
  if (changeType === "context") {
    const lines = splitContentLines(afterContent || beforeContent);
    return lines.map((text, idx) => ({
      key: `ctx-${idx + 1}`,
      kind: "ctx",
      beforeLine: idx + 1,
      afterLine: idx + 1,
      text,
      intralineSpans: [],
    }));
  }

  if (changeType === "added" && !beforeContent) {
    const lines = splitContentLines(afterContent);
    return lines.map((text, idx) => ({
      key: `add-${idx + 1}`,
      kind: "add",
      beforeLine: null,
      afterLine: idx + 1,
      text,
      intralineSpans: [],
    }));
  }

  if (changeType === "deleted" && !afterContent) {
    const lines = splitContentLines(beforeContent);
    return lines.map((text, idx) => ({
      key: `del-${idx + 1}`,
      kind: "del",
      beforeLine: idx + 1,
      afterLine: null,
      text,
      intralineSpans: [],
    }));
  }

  const changes = diffLines(beforeContent, afterContent);
  const rows: DiffRow[] = [];
  let beforeLine = 1;
  let afterLine = 1;

  for (const part of changes) {
    const lines = splitChangeValue(part.value);
    for (const text of lines) {
      if (part.removed) {
        rows.push({
          key: `del-${beforeLine}`,
          kind: "del",
          beforeLine,
          afterLine: null,
          text,
          intralineSpans: [],
        });
        beforeLine += 1;
      } else if (part.added) {
        rows.push({
          key: `add-${afterLine}`,
          kind: "add",
          beforeLine: null,
          afterLine,
          text,
          intralineSpans: [],
        });
        afterLine += 1;
      } else {
        rows.push({
          key: `ctx-${beforeLine}-${afterLine}`,
          kind: "ctx",
          beforeLine,
          afterLine,
          text,
          intralineSpans: [],
        });
        beforeLine += 1;
        afterLine += 1;
      }
    }
  }

  attachIntralineHighlights(rows);
  return rows;
}

function formatHunkHeader(rows: DiffRow[]): string {
  let oldStart = 0;
  let oldCount = 0;
  let newStart = 0;
  let newCount = 0;

  for (const row of rows) {
    if (row.beforeLine !== null) {
      if (oldStart === 0) {
        oldStart = row.beforeLine;
      }
      oldCount += 1;
    }
    if (row.afterLine !== null) {
      if (newStart === 0) {
        newStart = row.afterLine;
      }
      newCount += 1;
    }
  }
  return `@@ -${oldStart},${oldCount} +${newStart},${newCount} @@`;
}

export interface BuildDiffBlocksOptions {
  rows: DiffRow[];
  changeType: FileChangeType;
  contextLines?: number;
  showFull?: boolean;
  pinnedBeforeLines?: ReadonlySet<number>;
  pinnedAfterLines?: ReadonlySet<number>;
  expandedIndices?: ReadonlySet<number>;
}

export function buildDiffBlocks(opts: BuildDiffBlocksOptions): DiffBlock[] {
  const {
    rows,
    changeType,
    contextLines = DEFAULT_CONTEXT_LINES,
    showFull = false,
    pinnedBeforeLines,
    pinnedAfterLines,
    expandedIndices,
  } = opts;

  if (rows.length === 0) {
    return [];
  }

  if (showFull || changeType === "context" || changeType === "added" || changeType === "deleted") {
    return [
      {
        type: "hunk",
        id: "hunk-0",
        header: changeType === "context" ? "" : formatHunkHeader(rows),
        rows,
      },
    ];
  }

  const visible = new Uint8Array(rows.length);
  let hasChange = false;

  for (let i = 0; i < rows.length; i += 1) {
    const r = rows[i];
    const isChanged = r.kind !== "ctx";
    const isPinned =
      (r.beforeLine !== null && Boolean(pinnedBeforeLines?.has(r.beforeLine))) ||
      (r.afterLine !== null && Boolean(pinnedAfterLines?.has(r.afterLine)));

    if (isChanged) {
      hasChange = true;
    }
    if (isChanged || isPinned) {
      const from = Math.max(0, i - contextLines);
      const to = Math.min(rows.length - 1, i + contextLines);
      for (let j = from; j <= to; j += 1) {
        visible[j] = 1;
      }
    }
    if (expandedIndices?.has(i)) {
      visible[i] = 1;
    }
  }

  if (!hasChange && !pinnedBeforeLines?.size && !pinnedAfterLines?.size) {
    return [
      {
        type: "hunk",
        id: "hunk-0",
        header: "",
        rows,
      },
    ];
  }

  // Merge tiny 1-2 line gaps directly into neighboring hunks so expand bars only hide real space.
  let idx = 0;
  while (idx < rows.length) {
    if (visible[idx]) {
      idx += 1;
      continue;
    }
    const start = idx;
    while (idx < rows.length && !visible[idx]) {
      idx += 1;
    }
    if (idx - start <= 2 && start > 0 && idx < rows.length) {
      for (let k = start; k < idx; k += 1) {
        visible[k] = 1;
      }
    }
  }

  const blocks: DiffBlock[] = [];
  let cursor = 0;
  let hunkSeq = 0;

  while (cursor < rows.length) {
    if (visible[cursor]) {
      const start = cursor;
      while (cursor < rows.length && visible[cursor]) {
        cursor += 1;
      }
      const slice = rows.slice(start, cursor);
      blocks.push({
        type: "hunk",
        id: `hunk-${hunkSeq}`,
        header: formatHunkHeader(slice),
        rows: slice,
      });
      hunkSeq += 1;
    } else {
      const start = cursor;
      while (cursor < rows.length && !visible[cursor]) {
        cursor += 1;
      }
      const position: DiffGapBlock["position"] =
        start === 0 ? "top" : cursor === rows.length ? "bottom" : "middle";
      blocks.push({
        type: "gap",
        id: `gap-${start}-${cursor}`,
        startIndex: start,
        endIndex: cursor,
        lineCount: cursor - start,
        position,
        beforeStart: rows[start]?.beforeLine ?? null,
        afterStart: rows[start]?.afterLine ?? null,
      });
    }
  }

  return blocks;
}

export function buildSplitRows(rows: DiffRow[]): SplitDiffRow[] {
  const out: SplitDiffRow[] = [];
  let i = 0;
  while (i < rows.length) {
    const row = rows[i];
    if (row.kind === "ctx") {
      out.push({ key: row.key, left: row, right: row });
      i += 1;
      continue;
    }

    const dels: DiffRow[] = [];
    while (i < rows.length && rows[i].kind === "del") {
      dels.push(rows[i]);
      i += 1;
    }
    const adds: DiffRow[] = [];
    while (i < rows.length && rows[i].kind === "add") {
      adds.push(rows[i]);
      i += 1;
    }
    const maxLen = Math.max(dels.length, adds.length);
    for (let k = 0; k < maxLen; k += 1) {
      const left = dels[k] ?? null;
      const right = adds[k] ?? null;
      out.push({
        key: `${left?.key ?? "empty"}-${right?.key ?? "empty"}-${k}`,
        left,
        right,
      });
    }
  }
  return out;
}

export function mergeTokensWithHighlights(
  tokens: ThemedToken[] | null | undefined,
  text: string,
  spans: IntralineSpan[],
): HighlightSegment[] {
  if (!text) {
    return [];
  }
  const baseTokens: Array<{ text: string; color?: string; fontStyle?: number }> =
    tokens && tokens.length > 0
      ? tokens.map((t) => ({ text: t.content, color: t.color, fontStyle: t.fontStyle }))
      : [{ text }];

  if (spans.length === 0) {
    return baseTokens.map((t) => ({ ...t, highlighted: false }));
  }

  const out: HighlightSegment[] = [];
  let offset = 0;

  for (const tok of baseTokens) {
    const tokStart = offset;
    const tokEnd = offset + tok.text.length;
    offset = tokEnd;

    let pos = tokStart;
    for (const span of spans) {
      if (span.end <= pos || span.start >= tokEnd) {
        continue;
      }
      const hlStart = Math.max(pos, span.start);
      const hlEnd = Math.min(tokEnd, span.end);
      if (hlStart > pos) {
        out.push({
          text: tok.text.slice(pos - tokStart, hlStart - tokStart),
          color: tok.color,
          fontStyle: tok.fontStyle,
          highlighted: false,
        });
      }
      if (hlEnd > hlStart) {
        out.push({
          text: tok.text.slice(hlStart - tokStart, hlEnd - tokStart),
          color: tok.color,
          fontStyle: tok.fontStyle,
          highlighted: true,
        });
      }
      pos = hlEnd;
    }
    if (pos < tokEnd) {
      out.push({
        text: tok.text.slice(pos - tokStart),
        color: tok.color,
        fontStyle: tok.fontStyle,
        highlighted: false,
      });
    }
  }

  return out;
}

export function groupFindingsByDuplicate(findings: ReviewFinding[]): GroupedFinding[] {
  const byID = new Map<number, ReviewFinding>();
  for (const f of findings) {
    byID.set(f.id, f);
  }

  const duplicatesByPrimary = new Map<number, ReviewFinding[]>();
  const primaries: ReviewFinding[] = [];

  for (const f of findings) {
    if (f.duplicate_of_id && byID.has(f.duplicate_of_id) && f.duplicate_of_id !== f.id) {
      const list = duplicatesByPrimary.get(f.duplicate_of_id) ?? [];
      list.push(f);
      duplicatesByPrimary.set(f.duplicate_of_id, list);
    } else {
      primaries.push(f);
    }
  }

  return primaries.map((primary) => {
    const duplicates = duplicatesByPrimary.get(primary.id) ?? [];
    const reviewerSet = new Set<string>([primary.reviewer]);
    for (const dup of duplicates) {
      reviewerSet.add(dup.reviewer);
    }
    return {
      primary,
      reviewers: [...reviewerSet],
      duplicates,
    };
  });
}

export function isLineInSelection(
  selection: LineRangeSelection | null,
  filePath: string,
  side: "before" | "after",
  line: number | null,
): boolean {
  if (!selection || line === null) {
    return false;
  }
  return (
    selection.filePath === filePath &&
    selection.side === side &&
    line >= selection.startLine &&
    line <= selection.endLine
  );
}

function isTerminalAuditStatus(status: ReviewAuditStatus | undefined): boolean {
  return (
    !status ||
    status === "cancelled" ||
    status === "failed" ||
    status === "completed"
  );
}

export function canAskAuditFinding(
  auditStatus: ReviewAuditStatus | undefined,
  runs: readonly ReviewAuditRun[] | undefined,
  reviewer: string,
): boolean {
  if (isTerminalAuditStatus(auditStatus)) {
    return false;
  }
  return Boolean(
    runs?.some((run) => run.reviewer === reviewer && run.status === "completed"),
  );
}

export function collectGroupedFindingMessages(
  grouped: GroupedFinding,
): GroupedFindingMessageEntry[] {
  const entries: GroupedFindingMessageEntry[] = [];
  for (const finding of [grouped.primary, ...grouped.duplicates]) {
    for (const message of finding.messages ?? []) {
      entries.push({ message, finding });
    }
  }
  entries.sort((a, b) => a.message.id - b.message.id);
  return entries;
}

export function isFindingMessageAwaitingReply(
  auditStatus: ReviewAuditStatus | undefined,
  triageStatus: ReviewFindingTriageStatus | undefined,
  messages: readonly ReviewFindingMessage[] | undefined,
  message: ReviewFindingMessage,
): boolean {
  if (isTerminalAuditStatus(auditStatus) || message.author === "reviewer") {
    return false;
  }
  if (
    message.author === "main_agent" &&
    (triageStatus !== "disputed" ||
      (auditStatus !== "rebuttal_running" && auditStatus !== "reviewing"))
  ) {
    return false;
  }

  const list = messages ?? [];
  const prompts: ReviewFindingMessage[] = [];
  const replies: ReviewFindingMessage[] = [];
  for (const candidate of list) {
    if (candidate.author === "reviewer") {
      replies.push(candidate);
    } else {
      prompts.push(candidate);
    }
  }
  prompts.sort((a, b) => a.id - b.id);
  replies.sort((a, b) => a.id - b.id);

  const answeredIDs = new Set<number>();
  const unlinkedReplies: ReviewFindingMessage[] = [];
  for (const reply of replies) {
    if (reply.reply_to_message_id) {
      answeredIDs.add(reply.reply_to_message_id);
    } else {
      unlinkedReplies.push(reply);
    }
  }

  if (answeredIDs.has(message.id)) {
    return false;
  }

  for (const reply of unlinkedReplies) {
    const match = prompts.find(
      (prompt) => !answeredIDs.has(prompt.id) && prompt.id < reply.id,
    );
    if (match) {
      answeredIDs.add(match.id);
    }
  }

  return !answeredIDs.has(message.id);
}
