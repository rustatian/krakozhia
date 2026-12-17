import {
  Fragment,
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
} from "react";
import {
  Check,
  ChevronDown,
  ChevronRight,
  ChevronsUpDown,
  Eye,
  EyeOff,
  FileCode2,
  MessageSquare,
  Plus,
} from "lucide-react";
import type { ThemedToken } from "shiki/core";
import {
  buildDiffBlocks,
  buildRawDiffRows,
  buildSplitRows,
  isLineInSelection,
  mergeTokensWithHighlights,
  type DiffGapBlock,
  type DiffLayoutMode,
  type DiffRow,
  type GroupedFinding,
  type LineRangeSelection,
} from "../lib/diffViewUtils";
import { tokenStyle, useHighlightedLines, type UITheme } from "../lib/highlight";
import {
  extractInlineCodeRefs,
  splitContentLines,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
import { normalizeTutorialNoteCategoryLabel } from "../lib/tutorialUtils";
import type {
  FileChangeType,
  ReviewAuditRun,
  ReviewAuditStatus,
  ReviewCommentThread,
  ReviewFile,
  ReviewFindingHumanDecision,
  TutorialNote,
} from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { InlineFindingCard } from "./InlineFindingCard";
import { MarkdownText } from "./MarkdownText";
import { btnGhostSm, btnSecondarySm, tonePill, type SemanticTone } from "./ui";

export interface DiffFileItem {
  path: string;
  oldPath?: string;
  changeType: FileChangeType;
  addedLines: number;
  deletedLines: number;
  beforeContent: string;
  afterContent: string;
  omittedReason?: string;
  fileRecord: ReviewFile | null;
  isUnchangedInCompare: boolean;
}

export interface DiffFocusTarget {
  filePath: string;
  side?: "before" | "after" | "general";
  line?: number;
  seq: number;
}

interface GitHubDiffViewProps {
  files: DiffFileItem[];
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  revision: number;
  revisionLabelPrefix?: string;
  theme: UITheme;
  diffLayout: DiffLayoutMode;
  showFull: boolean;
  plainFileMode?: boolean;
  compareMode: boolean;
  buildMode?: boolean;
  revealedFiles?: ReadonlySet<string>;
  onToggleRevealFile?: (filePath: string) => void;
  threadsByFile: Map<string, ReviewCommentThread[]>;
  findingsByFile: Map<string, GroupedFinding[]>;
  notesByFile?: ReadonlyMap<string, TutorialNote[]>;
  auditStatus?: ReviewAuditStatus;
  runsByReviewer?: ReadonlyMap<string, ReviewAuditRun>;
  canMutateDecision?: boolean;
  decisionBusyIDs?: ReadonlySet<number>;
  decisionsLocked?: boolean;
  replyingCommentID: number;
  viewedBusy?: boolean;
  focusedTarget?: DiffFocusTarget | null;
  onSubmitComment: (
    filePath: string,
    side: "before" | "after",
    startLine: number,
    endLine: number,
    body: string,
  ) => Promise<void>;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleCommentStatus: (
    commentID: number,
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onToggleViewed?: (fileID: number, viewed: boolean) => Promise<void>;
  onSetDecision?: (findingID: number, decision: ReviewFindingHumanDecision) => Promise<void>;
  onAskFinding?: (findingID: number, bodyMD: string) => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
}

const EXPAND_STEP = 20;
const EMPTY_RUNS_MAP: ReadonlyMap<string, ReviewAuditRun> = new Map();
const EMPTY_BUSY_SET: ReadonlySet<number> = new Set();
const EMPTY_THREADS: ReviewCommentThread[] = [];
const EMPTY_FINDINGS: GroupedFinding[] = [];
const EMPTY_NOTES: TutorialNote[] = [];
const NOOP_DECISION = async () => {};
const NOOP_ASK = async () => {};

function InlineTutorialNoteCard({
  note,
  allFiles,
  symbolIndex,
  theme,
  onJumpToFile,
}: {
  note: TutorialNote;
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  theme: UITheme;
  onJumpToFile?: (filePath: string) => void;
}) {
  const refs = useMemo(
    () =>
      extractInlineCodeRefs(note.body_md, allFiles, note.references, {
        currentFilePath: note.file_path,
        symbolIndex,
      }),
    [note.body_md, allFiles, note.references, note.file_path, symbolIndex],
  );
  const lineRange =
    note.start_line > 0
      ? note.end_line > note.start_line
        ? `L${note.start_line}-${note.end_line}`
        : `L${note.start_line}`
      : "File";
  const tone: SemanticTone =
    note.category === "skip_risk"
      ? "rose"
      : note.category === "gotcha"
        ? "amber"
        : note.category === "invariant"
          ? "sky"
          : "emerald";

  return (
    <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-2.5 space-y-1.5">
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <span className={tonePill(tone)}>
          {normalizeTutorialNoteCategoryLabel(note.category)}
        </span>
        <span className="font-mono text-[11px] text-[var(--text-muted)]">{lineRange}</span>
      </div>
      <MarkdownText text={note.body_md} />
      <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
    </div>
  );
}

const CHANGE_BADGE: Record<FileChangeType, { label: string; tone: SemanticTone }> = {
  added: { label: "Added", tone: "emerald" },
  modified: { label: "Modified", tone: "amber" },
  deleted: { label: "Deleted", tone: "rose" },
  renamed: { label: "Renamed", tone: "sky" },
  context: { label: "Context", tone: "neutral" },
};

function RenderedDiffCode({
  row,
  tokens,
}: {
  row: DiffRow;
  tokens: ThemedToken[] | null | undefined;
}) {
  if (!row.text) {
    return <span>{"\u00A0"}</span>;
  }
  const segments = mergeTokensWithHighlights(tokens, row.text, row.intralineSpans);
  const hlClass =
    row.kind === "add"
      ? "diff-tok-add"
      : row.kind === "del"
        ? "diff-tok-del"
        : "";
  return (
    <>
      {segments.map((seg, i) => (
        <span
          key={i}
          className={seg.highlighted ? hlClass : undefined}
          style={
            seg.highlighted
              ? tokenStyle({ fontStyle: seg.fontStyle })
              : tokenStyle(seg)
          }
        >
          {seg.text}
        </span>
      ))}
    </>
  );
}

interface DiffFileCardProps {
  file: DiffFileItem;
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  revision: number;
  revisionLabelPrefix: string;
  theme: UITheme;
  diffLayout: DiffLayoutMode;
  showFull: boolean;
  plainFileMode: boolean;
  compareMode: boolean;
  buildMode: boolean;
  revealed: boolean;
  onToggleReveal?: (filePath: string) => void;
  threads: ReviewCommentThread[];
  findings: GroupedFinding[];
  notes: TutorialNote[];
  auditStatus: ReviewAuditStatus;
  runsByReviewer: ReadonlyMap<string, ReviewAuditRun>;
  canMutateDecision: boolean;
  decisionBusyIDs: ReadonlySet<number>;
  decisionsLocked: boolean;
  replyingCommentID: number;
  viewedBusy: boolean;
  focusSeq: number;
  focusSide?: "before" | "after" | "general";
  focusLineNum?: number;
  onSubmitComment: (
    filePath: string,
    side: "before" | "after",
    startLine: number,
    endLine: number,
    body: string,
  ) => Promise<void>;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleCommentStatus: (
    commentID: number,
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onToggleViewed?: (fileID: number, viewed: boolean) => Promise<void>;
  onSetDecision?: (findingID: number, decision: ReviewFindingHumanDecision) => Promise<void>;
  onAskFinding?: (findingID: number, bodyMD: string) => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
}

const DiffFileCard = memo(function DiffFileCard({
  file,
  allFiles,
  symbolIndex,
  revision,
  revisionLabelPrefix,
  theme,
  diffLayout,
  showFull,
  plainFileMode,
  compareMode,
  buildMode,
  revealed,
  onToggleReveal,
  threads,
  findings,
  notes,
  auditStatus,
  runsByReviewer,
  canMutateDecision,
  decisionBusyIDs,
  decisionsLocked,
  replyingCommentID,
  viewedBusy,
  focusSeq,
  focusSide,
  focusLineNum,
  onSubmitComment,
  onReply,
  onToggleCommentStatus,
  onToggleViewed,
  onSetDecision,
  onAskFinding,
  onJumpToFile,
}: DiffFileCardProps) {
  const [collapsed, setCollapsed] = useState(
    () => file.changeType === "context" || Boolean(file.fileRecord?.viewed),
  );
  const [expandedIndices, setExpandedIndices] = useState<Set<number>>(() => new Set());
  const [draft, setDraft] = useState<LineRangeSelection | null>(null);
  const [draftBody, setDraftBody] = useState("");
  const [submittingComment, setSubmittingComment] = useState(false);
  const [commentError, setCommentError] = useState<string | null>(null);
  const [flashKey, setFlashKey] = useState<string | null>(null);

  const cardRef = useRef<HTMLElement>(null);
  const lastHandledFocusSeqRef = useRef(0);

  const visibleFindings = useMemo(
    () =>
      findings.filter(
        (g) =>
          g.primary.triage_status !== "dismissed" ||
          g.primary.human_decision === "approved",
      ),
    [findings],
  );

  const openThreadCount = useMemo(
    () => threads.filter((t) => t.root.status === "open").length,
    [threads],
  );

  const hideForBuildMode = buildMode && !revealed;

  const skipRiskNotes = useMemo(
    () => notes.filter((n) => n.category === "skip_risk"),
    [notes],
  );

  const rawRows = useMemo(() => {
    if (collapsed || hideForBuildMode || file.omittedReason || file.isUnchangedInCompare) {
      return [];
    }
    if (plainFileMode) {
      if (!file.afterContent) {
        return [];
      }
      return splitContentLines(file.afterContent).map((text, idx) => ({
        key: `plain-${idx + 1}`,
        kind: "ctx" as const,
        beforeLine: null,
        afterLine: idx + 1,
        text,
        intralineSpans: [],
      }));
    }
    return buildRawDiffRows(file.beforeContent, file.afterContent, file.changeType);
  }, [
    collapsed,
    hideForBuildMode,
    plainFileMode,
    file.beforeContent,
    file.afterContent,
    file.changeType,
    file.omittedReason,
    file.isUnchangedInCompare,
  ]);

  const {
    threadsByAnchor,
    unanchoredThreads,
    findingsByAnchor,
    fileFindings,
    notesByAnchor,
    fileNotes,
    pinnedBeforeLines,
    pinnedAfterLines,
  } = useMemo(() => {
    const tMap = new Map<string, ReviewCommentThread[]>();
    const unanchored: ReviewCommentThread[] = [];
    const fMap = new Map<string, GroupedFinding[]>();
    const fileLevelFindings: GroupedFinding[] = [];
    const nMap = new Map<string, TutorialNote[]>();
    const fileLevelNotes: TutorialNote[] = [];
    const pinBefore = new Set<number>();
    const pinAfter = new Set<number>();

    const beforeLineSet = new Set<number>();
    const afterLineSet = new Set<number>();
    for (const r of rawRows) {
      if (r.beforeLine !== null) {
        beforeLineSet.add(r.beforeLine);
      }
      if (r.afterLine !== null) {
        afterLineSet.add(r.afterLine);
      }
    }

    if (focusLineNum && focusLineNum > 0) {
      if (focusSide === "before") {
        pinBefore.add(focusLineNum);
      } else {
        pinAfter.add(focusLineNum);
      }
    }

    for (const thread of threads) {
      const side = thread.root.side;
      const line = thread.root.end_line || thread.root.start_line;
      if (side === "before" && line > 0 && beforeLineSet.has(line)) {
        pinBefore.add(line);
        const key = `before:${line}`;
        const list = tMap.get(key) ?? [];
        list.push(thread);
        tMap.set(key, list);
      } else if (side === "after" && line > 0 && afterLineSet.has(line)) {
        pinAfter.add(line);
        const key = `after:${line}`;
        const list = tMap.get(key) ?? [];
        list.push(thread);
        tMap.set(key, list);
      } else {
        unanchored.push(thread);
      }
    }

    for (const g of visibleFindings) {
      const side = g.primary.side;
      const line = g.primary.end_line || g.primary.start_line;
      if (side === "before" && line > 0 && beforeLineSet.has(line)) {
        pinBefore.add(line);
        const key = `before:${line}`;
        const list = fMap.get(key) ?? [];
        list.push(g);
        fMap.set(key, list);
      } else if (side === "after" && line > 0 && afterLineSet.has(line)) {
        pinAfter.add(line);
        const key = `after:${line}`;
        const list = fMap.get(key) ?? [];
        list.push(g);
        fMap.set(key, list);
      } else {
        fileLevelFindings.push(g);
      }
    }

    for (const note of notes) {
      const line = note.end_line || note.start_line;
      if (line > 0 && afterLineSet.has(line)) {
        pinAfter.add(line);
        const key = `after:${line}`;
        const list = nMap.get(key) ?? [];
        list.push(note);
        nMap.set(key, list);
      } else {
        fileLevelNotes.push(note);
      }
    }

    if (draft) {
      if (draft.side === "before") {
        pinBefore.add(draft.endLine);
      } else {
        pinAfter.add(draft.endLine);
      }
    }

    return {
      threadsByAnchor: tMap,
      unanchoredThreads: unanchored,
      findingsByAnchor: fMap,
      fileFindings: fileLevelFindings,
      notesByAnchor: nMap,
      fileNotes: fileLevelNotes,
      pinnedBeforeLines: pinBefore,
      pinnedAfterLines: pinAfter,
    };
  }, [rawRows, threads, visibleFindings, notes, draft, focusSide, focusLineNum]);

  const blocks = useMemo(
    () =>
      buildDiffBlocks({
        rows: rawRows,
        changeType: plainFileMode ? "context" : file.changeType,
        showFull: showFull || plainFileMode,
        pinnedBeforeLines,
        pinnedAfterLines,
        expandedIndices,
      }),
    [
      rawRows,
      plainFileMode,
      file.changeType,
      showFull,
      pinnedBeforeLines,
      pinnedAfterLines,
      expandedIndices,
    ],
  );

  const beforeTokens = useHighlightedLines(
    collapsed || hideForBuildMode || plainFileMode ? "" : file.beforeContent,
    file.oldPath || file.path,
    theme,
  );
  const afterTokens = useHighlightedLines(
    collapsed || hideForBuildMode ? "" : file.afterContent,
    file.path,
    theme,
  );

  useEffect(() => {
    if (focusSeq <= 0 || focusSeq === lastHandledFocusSeqRef.current) {
      return;
    }
    lastHandledFocusSeqRef.current = focusSeq;
    setCollapsed(false);
    const timer = window.setTimeout(() => {
      const cardEl = cardRef.current;
      if (!cardEl) {
        return;
      }
      if (focusLineNum && focusLineNum > 0 && focusSide !== "general") {
        const side = focusSide === "before" ? "before" : "after";
        const key = `${side}:${focusLineNum}`;
        const rowEl = cardEl.querySelector<HTMLElement>(`[data-anchor-key="${key}"]`);
        if (rowEl) {
          rowEl.scrollIntoView({ behavior: "smooth", block: "center" });
          setFlashKey(key);
          return;
        }
      }
      cardEl.scrollIntoView({ behavior: "smooth", block: "start" });
    }, 40);
    return () => window.clearTimeout(timer);
  }, [focusSeq, focusSide, focusLineNum]);

  useEffect(() => {
    if (!flashKey) {
      return;
    }
    const t = window.setTimeout(() => setFlashKey(null), 1600);
    return () => window.clearTimeout(t);
  }, [flashKey]);

  const expandGap = useCallback((gap: DiffGapBlock, mode: "up" | "down" | "all") => {
    setExpandedIndices((prev) => {
      const next = new Set(prev);
      let start = gap.startIndex;
      let end = gap.endIndex;
      if (mode === "up") {
        start = Math.max(gap.startIndex, gap.endIndex - EXPAND_STEP);
      } else if (mode === "down") {
        end = Math.min(gap.endIndex, gap.startIndex + EXPAND_STEP);
      }
      for (let i = start; i < end; i += 1) {
        next.add(i);
      }
      return next;
    });
  }, []);

  const handleLineCommentClick = useCallback(
    (e: MouseEvent, side: "before" | "after", line: number) => {
      if (compareMode) {
        return;
      }
      setCommentError(null);
      setDraft((prev) => {
        if (e.shiftKey && prev && prev.filePath === file.path && prev.side === side) {
          return {
            filePath: file.path,
            side,
            startLine: Math.min(prev.startLine, line),
            endLine: Math.max(prev.endLine, line),
          };
        }
        if (!prev || prev.side !== side || prev.startLine !== line || prev.endLine !== line) {
          setDraftBody("");
        }
        return {
          filePath: file.path,
          side,
          startLine: line,
          endLine: line,
        };
      });
    },
    [compareMode, file.path],
  );

  async function handleDraftSubmit(body: string) {
    if (!draft) {
      return;
    }
    setSubmittingComment(true);
    setCommentError(null);
    try {
      await onSubmitComment(
        draft.filePath,
        draft.side,
        draft.startLine,
        draft.endLine,
        body,
      );
      setDraft(null);
      setDraftBody("");
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  function renderFindingCards(items: GroupedFinding[]) {
    return items.map((g) => (
      <InlineFindingCard
        key={g.primary.id}
        grouped={g}
        auditStatus={auditStatus}
        runsByReviewer={runsByReviewer}
        canMutateDecision={canMutateDecision}
        decisionBusy={decisionBusyIDs.has(g.primary.id)}
        decisionDisabled={decisionsLocked}
        allFiles={allFiles}
        symbolIndex={symbolIndex}
        theme={theme}
        onSetDecision={onSetDecision ?? NOOP_DECISION}
        onAskFinding={onAskFinding ?? NOOP_ASK}
        onJumpToFile={onJumpToFile}
      />
    ));
  }

  function renderInlineSlot(side: "before" | "after", line: number, colSpan: number) {
    const key = `${side}:${line}`;
    const lineThreads = compareMode ? [] : (threadsByAnchor.get(key) ?? []);
    const lineFindings = compareMode ? [] : (findingsByAnchor.get(key) ?? []);
    const lineNotes = compareMode ? [] : (notesByAnchor.get(key) ?? []);
    const showComposer =
      !compareMode &&
      draft !== null &&
      draft.filePath === file.path &&
      draft.side === side &&
      draft.endLine === line;

    if (
      lineThreads.length === 0 &&
      lineFindings.length === 0 &&
      lineNotes.length === 0 &&
      !showComposer
    ) {
      return null;
    }

    return (
      <tr className="bg-[var(--bg-canvas)] border-y border-[var(--border-subtle)]">
        <td colSpan={colSpan} className="p-3">
          <div className="max-w-4xl space-y-2.5 font-sans">
            {renderFindingCards(lineFindings)}
            {lineNotes.map((n) => (
              <InlineTutorialNoteCard
                key={n.id}
                note={n}
                allFiles={allFiles}
                symbolIndex={symbolIndex}
                theme={theme}
                onJumpToFile={onJumpToFile}
              />
            ))}
            {lineThreads.map((t) => (
              <CommentThreadCard
                key={t.root.id}
                thread={t}
                currentRevision={revision}
                revisionLabelPrefix={revisionLabelPrefix}
                allFiles={allFiles}
                symbolIndex={symbolIndex}
                theme={theme}
                agentReplying={replyingCommentID === t.root.id}
                onReply={onReply}
                onToggleStatus={onToggleCommentStatus}
                onJumpToFile={onJumpToFile}
              />
            ))}
            {showComposer && draft ? (
              <CommentComposer
                label={
                  draft.startLine === draft.endLine
                    ? `${file.path} · ${draft.side} L${draft.startLine}`
                    : `${file.path} · ${draft.side} L${draft.startLine}-${draft.endLine}`
                }
                placeholder="Ask a question about these lines (Shift-click another line to extend range)..."
                submitLabel="Post question"
                submittingLabel="Posting..."
                submitting={submittingComment}
                error={commentError}
                value={draftBody}
                onChange={setDraftBody}
                onSubmit={handleDraftSubmit}
                onCancel={() => {
                  setDraft(null);
                  setDraftBody("");
                  setCommentError(null);
                }}
              />
            ) : null}
          </div>
        </td>
      </tr>
    );
  }

  function renderGapRow(gap: DiffGapBlock, colSpan: number) {
    const showSplitButtons = gap.lineCount > EXPAND_STEP;
    return (
      <tr
        key={gap.id}
        className="border-y border-[var(--border-subtle)] bg-[var(--bg-surface)] text-xs text-[var(--text-muted)]"
      >
        <td colSpan={colSpan} className="px-3 py-1">
          <div className="flex flex-wrap items-center justify-between gap-2 font-sans">
            <span className="inline-flex items-center gap-1.5 font-mono text-[11px] tabular-nums">
              <ChevronsUpDown size={12} />
              <span>
                {gap.lineCount} unchanged {gap.lineCount === 1 ? "line" : "lines"}
              </span>
            </span>
            <div className="flex items-center gap-1.5">
              {showSplitButtons && gap.position !== "top" ? (
                <button
                  type="button"
                  className="rounded px-2 py-0.5 text-[11px] text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                  onClick={() => expandGap(gap, "down")}
                >
                  Expand {EXPAND_STEP} down
                </button>
              ) : null}
              {showSplitButtons && gap.position !== "bottom" ? (
                <button
                  type="button"
                  className="rounded px-2 py-0.5 text-[11px] text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                  onClick={() => expandGap(gap, "up")}
                >
                  Expand {EXPAND_STEP} up
                </button>
              ) : null}
              <button
                type="button"
                className="rounded px-2 py-0.5 text-[11px] font-medium text-[var(--accent-emerald-text)] hover:bg-[var(--bg-elevated)] transition-colors duration-150"
                onClick={() => expandGap(gap, "all")}
              >
                Show all
              </button>
            </div>
          </div>
        </td>
      </tr>
    );
  }

  function renderUnifiedTable() {
    const colSpan = plainFileMode ? 3 : 4;
    return (
      <div className="overflow-x-auto">
        <table className="w-full border-collapse font-mono font-medium text-[12.5px] leading-[1.55]">
          <tbody>
            {blocks.map((block) => {
              if (block.type === "gap") {
                return renderGapRow(block, colSpan);
              }
              return (
                <Fragment key={block.id}>
                  {block.rows.map((row) => {
                    const commentSide: "before" | "after" =
                      row.kind === "del" ? "before" : "after";
                    const commentLine =
                      commentSide === "before" ? row.beforeLine : row.afterLine;
                    const rowSelected =
                      commentLine !== null &&
                      isLineInSelection(draft, file.path, commentSide, commentLine);
                    const anchorKey =
                      commentLine !== null ? `${commentSide}:${commentLine}` : undefined;
                    const isFlashed = anchorKey !== undefined && flashKey === anchorKey;
                    const tokens =
                      row.kind === "del"
                        ? row.beforeLine
                          ? beforeTokens?.[row.beforeLine - 1]
                          : null
                        : row.afterLine
                          ? afterTokens?.[row.afterLine - 1]
                          : null;

                    const rowTint = rowSelected
                      ? "diff-row-selected"
                      : row.kind === "add"
                        ? "diff-row-add"
                        : row.kind === "del"
                          ? "diff-row-del"
                          : "";

                    const gutterBg =
                      row.kind === "add"
                        ? "bg-[var(--diff-add-gutter)]"
                        : row.kind === "del"
                          ? "bg-[var(--diff-del-gutter)]"
                          : "";

                    return (
                      <Fragment key={row.key}>
                        <tr
                          className={[
                            "group",
                            rowTint,
                            isFlashed ? "ring-1 ring-inset ring-emerald-500/70" : "",
                          ].join(" ")}
                          data-anchor-key={anchorKey}
                        >
                          {!plainFileMode ? (
                            <td
                              className={`w-12 select-none px-2 text-right align-top text-[11px] tabular-nums text-[var(--text-secondary)] border-r border-[var(--border-subtle)]/60 ${gutterBg}`}
                            >
                              {row.beforeLine ?? ""}
                            </td>
                          ) : null}
                          <td
                            className={`w-12 select-none px-2 text-right align-top text-[11px] tabular-nums text-[var(--text-secondary)] border-r border-[var(--border-subtle)]/60 ${gutterBg}`}
                          >
                            {row.afterLine ?? ""}
                          </td>
                          <td
                            className={`relative w-6 select-none text-center align-top text-xs ${gutterBg}`}
                          >
                            {!plainFileMode ? (
                              <span
                                className={[
                                  !compareMode && commentLine !== null
                                    ? "transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0"
                                    : "",
                                  row.kind === "add"
                                    ? "text-[var(--diff-add-sign)]"
                                    : row.kind === "del"
                                      ? "text-[var(--diff-del-sign)]"
                                      : "text-transparent",
                                ].join(" ")}
                              >
                                {row.kind === "add" ? "+" : row.kind === "del" ? "-" : " "}
                              </span>
                            ) : null}
                            {!compareMode && commentLine !== null ? (
                              <button
                                type="button"
                                className="absolute inset-0 m-auto inline-flex h-4 w-4 items-center justify-center rounded bg-[var(--accent-emerald)] text-zinc-950 opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity duration-150"
                                title={`Comment on ${commentSide} line ${commentLine} (Shift-click to select range)`}
                                aria-label={`Comment on ${file.path} ${commentSide} line ${commentLine}`}
                                onClick={(e) => handleLineCommentClick(e, commentSide, commentLine)}
                              >
                                <Plus size={11} />
                              </button>
                            ) : null}
                          </td>
                          <td className="px-3 py-0 align-top whitespace-pre text-[var(--text-primary)]">
                            <RenderedDiffCode row={row} tokens={tokens} />
                          </td>
                        </tr>
                        {row.beforeLine !== null &&
                        (row.kind === "del" ||
                          threadsByAnchor.has(`before:${row.beforeLine}`) ||
                          findingsByAnchor.has(`before:${row.beforeLine}`) ||
                          (draft?.side === "before" && draft.endLine === row.beforeLine))
                          ? renderInlineSlot("before", row.beforeLine, colSpan)
                          : null}
                        {row.afterLine !== null
                          ? renderInlineSlot("after", row.afterLine, colSpan)
                          : null}
                      </Fragment>
                    );
                  })}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      </div>
    );
  }

  function renderSplitTable() {
    return (
      <div className="overflow-x-auto">
        <table className="w-full table-fixed border-collapse font-mono font-medium text-[12.5px] leading-[1.55]">
          <colgroup>
            <col className="w-12" />
            <col className="w-6" />
            <col className="w-[calc(50%-4.5rem)]" />
            <col className="w-12" />
            <col className="w-6" />
            <col className="w-[calc(50%-4.5rem)]" />
          </colgroup>
          <tbody>
            {blocks.map((block) => {
              if (block.type === "gap") {
                return renderGapRow(block, 6);
              }
              const splitRows = buildSplitRows(block.rows);
              return (
                <Fragment key={block.id}>
                  {splitRows.map((pair) => {
                    const left = pair.left;
                    const right = pair.right;
                    const leftLine = left?.beforeLine ?? null;
                    const rightLine = right?.afterLine ?? null;
                    const leftSelected =
                      leftLine !== null && isLineInSelection(draft, file.path, "before", leftLine);
                    const rightSelected =
                      rightLine !== null && isLineInSelection(draft, file.path, "after", rightLine);
                    const leftTokens =
                      leftLine !== null ? beforeTokens?.[leftLine - 1] : null;
                    const rightTokens =
                      rightLine !== null ? afterTokens?.[rightLine - 1] : null;

                    const leftBg = leftSelected
                      ? "diff-row-selected"
                      : left?.kind === "del"
                        ? "diff-row-del"
                        : !left
                          ? "bg-[var(--bg-surface)]/50"
                          : "";
                    const rightBg = rightSelected
                      ? "diff-row-selected"
                      : right?.kind === "add"
                        ? "diff-row-add"
                        : !right
                          ? "bg-[var(--bg-surface)]/50"
                          : "";

                    const leftAnchorKey =
                      leftLine !== null ? `before:${leftLine}` : undefined;
                    const rightAnchorKey =
                      rightLine !== null ? `after:${rightLine}` : undefined;
                    const leftFlashed =
                      leftAnchorKey !== undefined && flashKey === leftAnchorKey;
                    const rightFlashed =
                      rightAnchorKey !== undefined && flashKey === rightAnchorKey;
                    const leftFlashCls = leftFlashed
                      ? "ring-1 ring-inset ring-emerald-500/70"
                      : "";
                    const rightFlashCls = rightFlashed
                      ? "ring-1 ring-inset ring-emerald-500/70"
                      : "";

                    return (
                      <Fragment key={pair.key}>
                        <tr className="group">
                          <td
                            data-anchor-key={leftAnchorKey}
                            className={`select-none px-2 text-right align-top text-[11px] tabular-nums text-[var(--text-secondary)] border-r border-[var(--border-subtle)]/60 ${leftBg} ${leftFlashCls}`}
                          >
                            {leftLine ?? ""}
                          </td>
                          <td className={`relative select-none text-center align-top ${leftBg} ${leftFlashCls}`}>
                            {left?.kind === "del" ? (
                              <span
                                className={
                                  !compareMode && leftLine !== null
                                    ? "text-[var(--diff-del-sign)] transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0"
                                    : "text-[var(--diff-del-sign)]"
                                }
                              >
                                -
                              </span>
                            ) : null}
                            {!compareMode && leftLine !== null ? (
                              <button
                                type="button"
                                className="absolute inset-0 m-auto inline-flex h-4 w-4 items-center justify-center rounded bg-[var(--accent-emerald)] text-zinc-950 opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity duration-150"
                                title={`Comment on before line ${leftLine}`}
                                aria-label={`Comment on ${file.path} before line ${leftLine}`}
                                onClick={(e) => handleLineCommentClick(e, "before", leftLine)}
                              >
                                <Plus size={11} />
                              </button>
                            ) : null}
                          </td>
                          <td
                            className={`px-2.5 align-top whitespace-pre-wrap break-all border-r border-[var(--border-subtle)] text-[var(--text-primary)] ${leftBg} ${leftFlashCls}`}
                          >
                            {left ? <RenderedDiffCode row={left} tokens={leftTokens} /> : null}
                          </td>
                          <td
                            data-anchor-key={rightAnchorKey}
                            className={`select-none px-2 text-right align-top text-[11px] tabular-nums text-[var(--text-secondary)] border-r border-[var(--border-subtle)]/60 ${rightBg} ${rightFlashCls}`}
                          >
                            {rightLine ?? ""}
                          </td>
                          <td className={`relative select-none text-center align-top ${rightBg} ${rightFlashCls}`}>
                            {right?.kind === "add" ? (
                              <span
                                className={
                                  !compareMode && rightLine !== null
                                    ? "text-[var(--diff-add-sign)] transition-opacity duration-150 group-hover:opacity-0 group-focus-within:opacity-0"
                                    : "text-[var(--diff-add-sign)]"
                                }
                              >
                                +
                              </span>
                            ) : null}
                            {!compareMode && rightLine !== null ? (
                              <button
                                type="button"
                                className="absolute inset-0 m-auto inline-flex h-4 w-4 items-center justify-center rounded bg-[var(--accent-emerald)] text-zinc-950 opacity-0 group-hover:opacity-100 focus:opacity-100 transition-opacity duration-150"
                                title={`Comment on after line ${rightLine}`}
                                aria-label={`Comment on ${file.path} after line ${rightLine}`}
                                onClick={(e) => handleLineCommentClick(e, "after", rightLine)}
                              >
                                <Plus size={11} />
                              </button>
                            ) : null}
                          </td>
                          <td
                            className={`px-2.5 align-top whitespace-pre-wrap break-all text-[var(--text-primary)] ${rightBg} ${rightFlashCls}`}
                          >
                            {right ? <RenderedDiffCode row={right} tokens={rightTokens} /> : null}
                          </td>
                        </tr>
                        {leftLine !== null ? renderInlineSlot("before", leftLine, 6) : null}
                        {rightLine !== null ? renderInlineSlot("after", rightLine, 6) : null}
                      </Fragment>
                    );
                  })}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      </div>
    );
  }

  const badge = CHANGE_BADGE[file.changeType] ?? CHANGE_BADGE.modified;
  const viewed = Boolean(file.fileRecord?.viewed);

  return (
    <section
      ref={cardRef}
      id={`file-${encodeURIComponent(file.path)}`}
      className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] scroll-mt-24"
    >
      <header
        className={[
          "sticky top-[var(--sticky-topbar-offset)] z-10 flex flex-wrap items-center justify-between gap-2 bg-[var(--bg-surface)] px-3.5 py-2",
          collapsed
            ? "rounded-lg"
            : "rounded-t-lg border-b border-[var(--border-subtle)]",
        ].join(" ")}
      >
        <div className="flex min-w-0 items-center gap-2">
          <button
            type="button"
            className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
            aria-expanded={!collapsed}
            aria-label={collapsed ? `Expand ${file.path}` : `Collapse ${file.path}`}
            onClick={() => setCollapsed((v) => !v)}
          >
            {collapsed ? <ChevronRight size={14} /> : <ChevronDown size={14} />}
          </button>
          <FileCode2 size={14} className="shrink-0 text-[var(--text-muted)]" />
          <span className="truncate font-mono text-[12.5px] font-medium text-[var(--text-primary)]">
            {file.oldPath && file.oldPath !== file.path
              ? `${file.oldPath} → ${file.path}`
              : file.path}
          </span>
          <span className={tonePill(badge.tone)}>{badge.label}</span>
          <span className="font-mono text-xs tabular-nums">
            <span className="text-[var(--accent-emerald-text)]">+{file.addedLines}</span>{" "}
            <span className="text-[var(--accent-rose-text)]">-{file.deletedLines}</span>
          </span>
        </div>

        <div className="flex items-center gap-2 shrink-0">
          {buildMode && onToggleReveal ? (
            <button
              type="button"
              className={btnGhostSm}
              onClick={() => onToggleReveal(file.path)}
            >
              {revealed ? <EyeOff size={12} /> : <Eye size={12} />}
              <span>{revealed ? "Hide solution" : "Reveal solution"}</span>
            </button>
          ) : null}
          {notes.length > 0 ? (
            <span className={tonePill("emerald")}>
              {notes.length} {notes.length === 1 ? "note" : "notes"}
            </span>
          ) : null}
          {visibleFindings.length > 0 ? (
            <span className={tonePill("amber")}>
              {visibleFindings.length} AI {visibleFindings.length === 1 ? "finding" : "findings"}
            </span>
          ) : null}
          {openThreadCount > 0 ? (
            <span className={tonePill("sky")}>
              <MessageSquare size={11} />
              <span>{openThreadCount}</span>
            </span>
          ) : null}
          {!compareMode && file.fileRecord && onToggleViewed ? (
            <button
              type="button"
              disabled={viewedBusy}
              className={[
                "inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-xs font-medium transition-colors duration-150",
                viewed
                  ? "border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] text-[var(--accent-emerald-text)]"
                  : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]",
              ].join(" ")}
              onClick={() => {
                const nextViewed = !viewed;
                void onToggleViewed(file.fileRecord!.id, nextViewed)
                  .then(() => {
                    if (nextViewed) {
                      setCollapsed(true);
                    }
                  })
                  .catch(() => {
                    // Parent displays error; keep card open when viewed toggle fails.
                  });
              }}
            >
              <Check size={12} />
              <span>Viewed</span>
            </button>
          ) : null}
        </div>
      </header>

      {!collapsed ? (
        <div className="overflow-hidden rounded-b-lg">
          {hideForBuildMode ? (
            <div className="divide-y divide-[var(--border-subtle)]">
              {skipRiskNotes.length > 0 ? (
                <div className="bg-[var(--bg-surface)]/50 p-3 space-y-2.5">
                  {skipRiskNotes.map((n) => (
                    <InlineTutorialNoteCard
                      key={n.id}
                      note={n}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      onJumpToFile={onJumpToFile}
                    />
                  ))}
                </div>
              ) : null}
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-6 text-xs text-[var(--text-secondary)]">
                <span>
                  Build mode is on: implement <code className="font-mono text-[var(--text-primary)]">{file.path}</code> before revealing the solution.
                </span>
                {onToggleReveal ? (
                  <button
                    type="button"
                    className={btnSecondarySm}
                    onClick={() => onToggleReveal(file.path)}
                  >
                    <Eye size={12} />
                    <span>Reveal solution</span>
                  </button>
                ) : null}
              </div>
            </div>
          ) : (
            <>
              {!compareMode &&
              (fileFindings.length > 0 || fileNotes.length > 0 || unanchoredThreads.length > 0) ? (
                <div className="border-b border-[var(--border-subtle)] bg-[var(--bg-surface)]/50 p-3 space-y-2.5">
                  {renderFindingCards(fileFindings)}
                  {fileNotes.map((n) => (
                    <InlineTutorialNoteCard
                      key={n.id}
                      note={n}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      onJumpToFile={onJumpToFile}
                    />
                  ))}
                  {unanchoredThreads.map((t) => (
                    <CommentThreadCard
                      key={t.root.id}
                      thread={t}
                      currentRevision={revision}
                      revisionLabelPrefix={revisionLabelPrefix}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      agentReplying={replyingCommentID === t.root.id}
                      onReply={onReply}
                      onToggleStatus={onToggleCommentStatus}
                      onJumpToFile={onJumpToFile}
                    />
                  ))}
                </div>
              ) : null}

              {file.omittedReason ? (
                <div className="px-4 py-6 text-center text-xs text-[var(--text-muted)]">
                  Content omitted: {file.omittedReason}
                </div>
              ) : file.isUnchangedInCompare ? (
                <div className="px-4 py-6 text-center text-xs text-[var(--text-muted)]">
                  No changes in this revision range.
                </div>
              ) : blocks.length === 0 ? (
                <div className="px-4 py-6 text-center text-xs text-[var(--text-muted)]">
                  {plainFileMode && file.changeType === "deleted"
                    ? "File deleted in this step."
                    : "Empty file."}
                </div>
              ) : !plainFileMode && diffLayout === "split" ? (
                renderSplitTable()
              ) : (
                renderUnifiedTable()
              )}
            </>
          )}
        </div>
      ) : null}
    </section>
  );
});

export function GitHubDiffView({
  files,
  allFiles,
  symbolIndex,
  revision,
  revisionLabelPrefix = "Rev",
  theme,
  diffLayout,
  showFull,
  plainFileMode = false,
  compareMode,
  buildMode = false,
  revealedFiles,
  onToggleRevealFile,
  threadsByFile,
  findingsByFile,
  notesByFile,
  auditStatus = "completed",
  runsByReviewer = EMPTY_RUNS_MAP,
  canMutateDecision = false,
  decisionBusyIDs = EMPTY_BUSY_SET,
  decisionsLocked = false,
  replyingCommentID,
  viewedBusy = false,
  focusedTarget = null,
  onSubmitComment,
  onReply,
  onToggleCommentStatus,
  onToggleViewed,
  onSetDecision,
  onAskFinding,
  onJumpToFile,
}: GitHubDiffViewProps) {
  if (files.length === 0) {
    return (
      <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-8 text-center text-[13px] text-[var(--text-secondary)]">
        No files match the active filter.
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {files.map((file) => {
        const isTarget = focusedTarget?.filePath === file.path;
        return (
          <DiffFileCard
            key={`${revision}:${compareMode ? "cmp" : "rev"}:${file.path}`}
            file={file}
            allFiles={allFiles}
            symbolIndex={symbolIndex}
            revision={revision}
            revisionLabelPrefix={revisionLabelPrefix}
            theme={theme}
            diffLayout={diffLayout}
            showFull={showFull}
            plainFileMode={plainFileMode}
            compareMode={compareMode}
            buildMode={buildMode}
            revealed={Boolean(revealedFiles?.has(file.path))}
            onToggleReveal={onToggleRevealFile}
            threads={threadsByFile.get(file.path) ?? EMPTY_THREADS}
            findings={findingsByFile.get(file.path) ?? EMPTY_FINDINGS}
            notes={notesByFile?.get(file.path) ?? EMPTY_NOTES}
            auditStatus={auditStatus}
            runsByReviewer={runsByReviewer}
            canMutateDecision={canMutateDecision}
            decisionBusyIDs={decisionBusyIDs}
            decisionsLocked={decisionsLocked}
            replyingCommentID={replyingCommentID}
            viewedBusy={viewedBusy}
            focusSeq={isTarget ? (focusedTarget?.seq ?? 0) : 0}
            focusSide={isTarget ? focusedTarget?.side : undefined}
            focusLineNum={isTarget ? focusedTarget?.line : undefined}
            onSubmitComment={onSubmitComment}
            onReply={onReply}
            onToggleCommentStatus={onToggleCommentStatus}
            onToggleViewed={onToggleViewed}
            onSetDecision={onSetDecision}
            onAskFinding={onAskFinding}
            onJumpToFile={onJumpToFile}
          />
        );
      })}
    </div>
  );
}
