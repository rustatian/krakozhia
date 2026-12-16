import {
  Fragment,
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
} from "react";
import {
  AlertTriangle,
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  ChevronsUpDown,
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
  type HighlightSegment,
  type LineRangeSelection,
} from "../lib/diffViewUtils";
import { useHighlightedLines, type UITheme } from "../lib/highlight";
import type { SymbolDeclaration } from "../lib/reviewUtils";
import type {
  FileChangeType,
  ReviewCommentThread,
  ReviewFile,
} from "../types";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { MarkdownText } from "./MarkdownText";

export interface DiffFileItem {
  path: string;
  oldPath?: string;
  changeType: FileChangeType;
  language?: string;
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
  side?: "before" | "after" | "file";
  line?: number;
  seq: number;
}

interface GitHubDiffViewProps {
  files: DiffFileItem[];
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  revision: number;
  theme: UITheme;
  diffLayout: DiffLayoutMode;
  showFull: boolean;
  compareMode: boolean;
  threadsByFile: Map<string, ReviewCommentThread[]>;
  findingsByFile: Map<string, GroupedFinding[]>;
  selectedFixIDs: ReadonlySet<number>;
  canToggleFixes: boolean;
  replyingCommentID: number;
  viewedBusy: boolean;
  focusedTarget: DiffFocusTarget | null;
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
  onToggleViewed: (fileID: number, viewed: boolean) => Promise<void>;
  onToggleFixID: (findingID: number) => void;
  onInspectFinding: (findingID: number) => void;
  onJumpToFile: (filePath: string) => void;
}

const EXPAND_STEP = 20;

const CHANGE_BADGE: Record<FileChangeType, { label: string; cls: string }> = {
  added: { label: "Added", cls: "chg-badge--added" },
  modified: { label: "Modified", cls: "chg-badge--modified" },
  deleted: { label: "Deleted", cls: "chg-badge--deleted" },
  renamed: { label: "Renamed", cls: "chg-badge--renamed" },
  context: { label: "Context", cls: "chg-badge--context" },
};

function segmentStyle(seg: HighlightSegment): CSSProperties | undefined {
  if (!seg.color && !seg.fontStyle) {
    return undefined;
  }
  const style: CSSProperties = {};
  if (seg.color) {
    style.color = seg.color;
  }
  if (seg.fontStyle) {
    if ((seg.fontStyle & 1) !== 0) {
      style.fontStyle = "italic";
    }
    if ((seg.fontStyle & 2) !== 0) {
      style.fontWeight = 600;
    }
    const decorations: string[] = [];
    if ((seg.fontStyle & 4) !== 0) {
      decorations.push("underline");
    }
    if ((seg.fontStyle & 8) !== 0) {
      decorations.push("line-through");
    }
    if (decorations.length > 0) {
      style.textDecoration = decorations.join(" ");
    }
  }
  return style;
}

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
      ? "gh-diff-tok-add"
      : row.kind === "del"
        ? "gh-diff-tok-del"
        : "";
  return (
    <>
      {segments.map((seg, i) => (
        <span
          key={i}
          className={seg.highlighted ? hlClass : undefined}
          style={segmentStyle(seg)}
        >
          {seg.text}
        </span>
      ))}
    </>
  );
}

function InlineFindingCard({
  grouped,
  checked,
  canToggle,
  onToggleFixID,
  onInspectFinding,
}: {
  grouped: GroupedFinding;
  checked: boolean;
  canToggle: boolean;
  onToggleFixID: (findingID: number) => void;
  onInspectFinding: (findingID: number) => void;
}) {
  const { primary, reviewers } = grouped;
  const lineLabel =
    primary.side === "file" || primary.start_line <= 0
      ? "File"
      : primary.start_line === primary.end_line
        ? `L${primary.start_line}`
        : `L${primary.start_line}-${primary.end_line}`;

  return (
    <div
      className={`gh-inline-finding gh-inline-finding--${primary.severity}`}
      data-finding-id={primary.id}
    >
      <div className="gh-inline-finding-head">
        <div className="gh-inline-finding-meta">
          {canToggle ? (
            <label className="audit-check-wrap" title="Include in approved fixes">
              <input
                type="checkbox"
                checked={checked}
                onChange={() => onToggleFixID(primary.id)}
              />
            </label>
          ) : null}
          <span className={`audit-sev-pill audit-sev-pill--${primary.severity}`}>
            <AlertTriangle size={11} />
            <span>{primary.severity}</span>
          </span>
          <span className="audit-meta-pill">{primary.likelihood} likelihood</span>
          <span className="audit-meta-pill">{primary.category}</span>
          {reviewers.map((rev) => (
            <span key={rev} className={`audit-reviewer-chip audit-reviewer-chip--${rev}`}>
              <Bot size={11} />
              <span>{rev}</span>
            </span>
          ))}
          <span className="thread-anchor">{lineLabel}</span>
          {primary.fixed_in_revision && primary.fixed_in_revision > 0 ? (
            <span className="audit-fixed-pill">Fixed in Rev {primary.fixed_in_revision}</span>
          ) : primary.human_decision === "approved" ? (
            <span className="audit-approved-pill">Fix approved</span>
          ) : null}
        </div>
        <button
          type="button"
          className="btn-ghost btn-sm"
          onClick={() => onInspectFinding(primary.id)}
        >
          Inspect in AI Review
        </button>
      </div>
      <div className="gh-inline-finding-title">{primary.title}</div>
      <MarkdownText text={primary.body_md} className="gh-inline-finding-body" />
      {primary.main_agent_note ? (
        <div className="gh-inline-finding-note">
          <strong>Main agent:</strong> {primary.main_agent_note}
        </div>
      ) : null}
    </div>
  );
}

interface DiffFileCardProps {
  file: DiffFileItem;
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  revision: number;
  theme: UITheme;
  diffLayout: DiffLayoutMode;
  showFull: boolean;
  compareMode: boolean;
  threads: ReviewCommentThread[];
  findings: GroupedFinding[];
  selectedFixIDs: ReadonlySet<number>;
  canToggleFixes: boolean;
  replyingCommentID: number;
  viewedBusy: boolean;
  focusLine: { side?: "before" | "after" | "file"; line?: number; seq: number } | null;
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
  onToggleViewed: (fileID: number, viewed: boolean) => Promise<void>;
  onToggleFixID: (findingID: number) => void;
  onInspectFinding: (findingID: number) => void;
  onJumpToFile: (filePath: string) => void;
}

const DiffFileCard = memo(function DiffFileCard({
  file,
  allFiles,
  symbolIndex,
  revision,
  theme,
  diffLayout,
  showFull,
  compareMode,
  threads,
  findings,
  selectedFixIDs,
  canToggleFixes,
  replyingCommentID,
  viewedBusy,
  focusLine,
  onSubmitComment,
  onReply,
  onToggleCommentStatus,
  onToggleViewed,
  onToggleFixID,
  onInspectFinding,
  onJumpToFile,
}: DiffFileCardProps) {
  const [collapsed, setCollapsed] = useState(
    () => file.changeType === "context" || Boolean(file.fileRecord?.viewed),
  );
  const [expandedIndices, setExpandedIndices] = useState<Set<number>>(() => new Set());
  const [draft, setDraft] = useState<LineRangeSelection | null>(null);
  const [submittingComment, setSubmittingComment] = useState(false);
  const [commentError, setCommentError] = useState<string | null>(null);
  const [flashKey, setFlashKey] = useState<string | null>(null);

  const cardRef = useRef<HTMLElement>(null);

  const visibleFindings = useMemo(
    () =>
      findings.filter(
        (g) =>
          g.primary.triage_status !== "dismissed" ||
          g.primary.human_decision === "approved" ||
          selectedFixIDs.has(g.primary.id),
      ),
    [findings, selectedFixIDs],
  );

  const openThreadCount = useMemo(
    () => threads.filter((t) => t.root.status === "open").length,
    [threads],
  );

  const rawRows = useMemo(() => {
    if (collapsed || file.omittedReason || file.isUnchangedInCompare) {
      return [];
    }
    return buildRawDiffRows(file.beforeContent, file.afterContent, file.changeType);
  }, [collapsed, file.beforeContent, file.afterContent, file.changeType, file.omittedReason, file.isUnchangedInCompare]);

  const {
    threadsByAnchor,
    unanchoredThreads,
    findingsByAnchor,
    fileFindings,
    pinnedBeforeLines,
    pinnedAfterLines,
  } = useMemo(() => {
    const tMap = new Map<string, ReviewCommentThread[]>();
    const unanchored: ReviewCommentThread[] = [];
    const fMap = new Map<string, GroupedFinding[]>();
    const fileLevelFindings: GroupedFinding[] = [];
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

    if (focusLine?.line && focusLine.line > 0) {
      if (focusLine.side === "before") {
        pinBefore.add(focusLine.line);
      } else {
        pinAfter.add(focusLine.line);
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
      pinnedBeforeLines: pinBefore,
      pinnedAfterLines: pinAfter,
    };
  }, [rawRows, threads, visibleFindings, draft, focusLine]);

  const blocks = useMemo(
    () =>
      buildDiffBlocks({
        rows: rawRows,
        changeType: file.changeType,
        showFull,
        pinnedBeforeLines,
        pinnedAfterLines,
        expandedIndices,
      }),
    [rawRows, file.changeType, showFull, pinnedBeforeLines, pinnedAfterLines, expandedIndices],
  );

  const beforeTokens = useHighlightedLines(
    collapsed ? "" : file.beforeContent,
    file.oldPath || file.path,
    theme,
  );
  const afterTokens = useHighlightedLines(
    collapsed ? "" : file.afterContent,
    file.path,
    theme,
  );

  // Expand and scroll smoothly when targeted from the sidebar or AI Review drawer.
  useEffect(() => {
    if (!focusLine) {
      return;
    }
    setCollapsed(false);
    const timer = window.setTimeout(() => {
      const cardEl = cardRef.current;
      if (!cardEl) {
        return;
      }
      if (focusLine.line && focusLine.line > 0 && focusLine.side !== "file") {
        const side = focusLine.side === "before" ? "before" : "after";
        const key = `${side}:${focusLine.line}`;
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
  }, [focusLine]);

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
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  function renderInlineSlot(
    side: "before" | "after",
    line: number,
    colSpan: number,
  ) {
    const key = `${side}:${line}`;
    const lineThreads = compareMode ? [] : (threadsByAnchor.get(key) ?? []);
    const lineFindings = compareMode ? [] : (findingsByAnchor.get(key) ?? []);
    const showComposer =
      !compareMode &&
      draft !== null &&
      draft.filePath === file.path &&
      draft.side === side &&
      draft.endLine === line;

    if (lineThreads.length === 0 && lineFindings.length === 0 && !showComposer) {
      return null;
    }

    return (
      <tr className="gh-diff-inline-row">
        <td colSpan={colSpan} className="gh-diff-inline-cell">
          <div className="gh-diff-inline-stack">
            {lineFindings.map((g) => (
              <InlineFindingCard
                key={g.primary.id}
                grouped={g}
                checked={selectedFixIDs.has(g.primary.id)}
                canToggle={canToggleFixes}
                onToggleFixID={onToggleFixID}
                onInspectFinding={onInspectFinding}
              />
            ))}
            {lineThreads.map((thread) => (
              <CommentThreadCard
                key={`${revision}-${thread.root.id}`}
                thread={thread}
                currentRevision={revision}
                allFiles={allFiles}
                symbolIndex={symbolIndex}
                theme={theme}
                agentReplying={replyingCommentID === thread.root.id}
                onReply={onReply}
                onToggleStatus={onToggleCommentStatus}
                onJumpToFile={onJumpToFile}
              />
            ))}
            {showComposer && draft ? (
              <CommentComposer
                label={
                  draft.startLine === draft.endLine
                    ? `Question on ${file.path} (${draft.side} L${draft.startLine})`
                    : `Question on ${file.path} (${draft.side} L${draft.startLine}-${draft.endLine})`
                }
                placeholder="Ask a question or request a change... (Shift+click another line to select a range)"
                submitLabel="Post question"
                submitting={submittingComment}
                error={commentError}
                onSubmit={handleDraftSubmit}
                onCancel={() => {
                  setDraft(null);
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
    const canStep = gap.lineCount > EXPAND_STEP;
    return (
      <tr key={gap.id} className="gh-diff-gap-row">
        <td colSpan={colSpan} className="gh-diff-gap-cell">
          <div className="gh-diff-gap-actions">
            <ChevronsUpDown size={13} className="gh-diff-gap-icon" />
            <span className="gh-diff-gap-label">
              {gap.lineCount} unchanged {gap.lineCount === 1 ? "line" : "lines"}
            </span>
            {canStep && gap.position !== "top" ? (
              <button
                type="button"
                className="gh-gap-btn"
                onClick={() => expandGap(gap, "down")}
              >
                Expand down {EXPAND_STEP}
              </button>
            ) : null}
            {canStep && gap.position !== "bottom" ? (
              <button
                type="button"
                className="gh-gap-btn"
                onClick={() => expandGap(gap, "up")}
              >
                Expand up {EXPAND_STEP}
              </button>
            ) : null}
            <button
              type="button"
              className="gh-gap-btn"
              onClick={() => expandGap(gap, "all")}
            >
              Show all {gap.lineCount}
            </button>
          </div>
        </td>
      </tr>
    );
  }

  const badge = CHANGE_BADGE[file.changeType];
  const displayPath =
    file.changeType === "renamed" && file.oldPath && file.oldPath !== file.path
      ? `${file.oldPath} -> ${file.path}`
      : file.path;

  return (
    <section
      ref={cardRef}
      className="gh-file-card"
      data-file-path={file.path}
    >
      <header className="gh-file-header">
        <div className="gh-file-header-left">
          <button
            type="button"
            className="gh-file-collapse-btn"
            aria-expanded={!collapsed}
            aria-label={collapsed ? `Expand ${file.path}` : `Collapse ${file.path}`}
            onClick={() => setCollapsed((v) => !v)}
          >
            {collapsed ? <ChevronRight size={15} /> : <ChevronDown size={15} />}
          </button>
          <FileCode2 size={14} className="gh-file-icon" />
          <span className="gh-file-path mono" title={displayPath}>
            {displayPath}
          </span>
          <span className={`chg-badge ${badge.cls}`}>{badge.label}</span>
          {file.changeType !== "context" && !file.isUnchangedInCompare ? (
            <span className="file-diffstat">
              <span className="stat-add">+{file.addedLines}</span>
              <span className="stat-del">-{file.deletedLines}</span>
            </span>
          ) : null}
        </div>

        <div className="gh-file-header-right">
          {!compareMode && visibleFindings.length > 0 ? (
            <span className="gh-file-finding-badge" title="AI review findings on this file">
              <Bot size={12} />
              <span>{visibleFindings.length}</span>
            </span>
          ) : null}
          {!compareMode && openThreadCount > 0 ? (
            <span className="gh-file-comment-badge" title="Open questions on this file">
              <MessageSquare size={12} />
              <span>{openThreadCount}</span>
            </span>
          ) : null}
          {file.fileRecord && file.changeType !== "context" && !compareMode ? (
            <button
              type="button"
              className={
                file.fileRecord.viewed ? "viewed-btn viewed-btn--on" : "viewed-btn"
              }
              disabled={viewedBusy}
              onClick={() => {
                const nextViewed = !file.fileRecord!.viewed;
                void onToggleViewed(file.fileRecord!.id, nextViewed);
                if (nextViewed) {
                  setCollapsed(true);
                }
              }}
            >
              <Check size={13} />
              <span>Viewed</span>
            </button>
          ) : null}
        </div>
      </header>

      {!collapsed ? (
        <div className="gh-file-body">
          {!compareMode && (fileFindings.length > 0 || unanchoredThreads.length > 0) ? (
            <div className="gh-file-top-annotations">
              {fileFindings.map((g) => (
                <InlineFindingCard
                  key={g.primary.id}
                  grouped={g}
                  checked={selectedFixIDs.has(g.primary.id)}
                  canToggle={canToggleFixes}
                  onToggleFixID={onToggleFixID}
                  onInspectFinding={onInspectFinding}
                />
              ))}
              {unanchoredThreads.map((thread) => (
                <CommentThreadCard
                  key={`${revision}-${thread.root.id}`}
                  thread={thread}
                  currentRevision={revision}
                  allFiles={allFiles}
                  symbolIndex={symbolIndex}
                  theme={theme}
                  agentReplying={replyingCommentID === thread.root.id}
                  onReply={onReply}
                  onToggleStatus={onToggleCommentStatus}
                  onJumpToFile={onJumpToFile}
                />
              ))}
            </div>
          ) : null}

          {file.isUnchangedInCompare ? (
            <div className="gh-file-empty">
              No changes in this file between the compared revisions.
            </div>
          ) : file.omittedReason ? (
            <div className="gh-file-empty">
              File content omitted ({file.omittedReason}).
            </div>
          ) : blocks.length === 0 ? (
            <div className="gh-file-empty">Empty file.</div>
          ) : diffLayout === "unified" ? (
            <div className="gh-diff-scroll">
              <table className="gh-diff-table gh-diff-table--unified">
                <colgroup>
                  <col className="gh-col-num" />
                  <col className="gh-col-num" />
                  <col className="gh-col-sign" />
                  <col className="gh-col-code" />
                </colgroup>
                <tbody>
                  {blocks.map((block) => {
                    if (block.type === "gap") {
                      return renderGapRow(block, 4);
                    }
                    return (
                      <Fragment key={block.id}>
                        {block.header ? (
                          <tr className="gh-diff-hunk-row">
                            <td className="gh-diff-hunk-gutter" colSpan={2}>
                              ...
                            </td>
                            <td className="gh-diff-hunk-header" colSpan={2}>
                              {block.header}
                            </td>
                          </tr>
                        ) : null}
                        {block.rows.map((row) => {
                          const targetSide: "before" | "after" =
                            row.kind === "del" ? "before" : "after";
                          const targetLine =
                            targetSide === "before" ? row.beforeLine : row.afterLine;
                          const anchorKey =
                            targetLine !== null ? `${targetSide}:${targetLine}` : undefined;
                          const selected = isLineInSelection(
                            draft,
                            file.path,
                            targetSide,
                            targetLine,
                          );
                          const isFlashed =
                            anchorKey !== undefined && flashKey === anchorKey;
                          const lineTokens =
                            row.kind === "del"
                              ? row.beforeLine
                                ? beforeTokens?.[row.beforeLine - 1]
                                : null
                              : row.afterLine
                                ? afterTokens?.[row.afterLine - 1]
                                : null;

                          const rowCls = [
                            "gh-diff-row",
                            `gh-diff-row--${row.kind}`,
                            selected ? "gh-diff-row--selected" : "",
                            isFlashed ? "gh-diff-row--flash" : "",
                          ]
                            .filter(Boolean)
                            .join(" ");

                          return (
                            <Fragment key={row.key}>
                              <tr className={rowCls} data-anchor-key={anchorKey}>
                                <td className="gh-diff-num">
                                  {row.beforeLine ?? ""}
                                </td>
                                <td className="gh-diff-num gh-diff-num--action">
                                  {!compareMode && targetLine !== null ? (
                                    <button
                                      type="button"
                                      className="gh-add-comment-btn"
                                      aria-label={`Comment on line ${targetLine}`}
                                      title="Add question on this line (Shift+click for range)"
                                      onClick={(e) =>
                                        handleLineCommentClick(e, targetSide, targetLine)
                                      }
                                    >
                                      <Plus size={12} />
                                    </button>
                                  ) : null}
                                  <span>{row.afterLine ?? ""}</span>
                                </td>
                                <td className="gh-diff-sign">
                                  {row.kind === "add"
                                    ? "+"
                                    : row.kind === "del"
                                      ? "-"
                                      : " "}
                                </td>
                                <td className="gh-diff-code">
                                  <RenderedDiffCode row={row} tokens={lineTokens} />
                                </td>
                              </tr>
                              {row.beforeLine !== null && row.kind === "del"
                                ? renderInlineSlot("before", row.beforeLine, 4)
                                : null}
                              {row.afterLine !== null && row.kind !== "del"
                                ? renderInlineSlot("after", row.afterLine, 4)
                                : null}
                              {row.kind === "ctx" && row.beforeLine !== null
                                ? renderInlineSlot("before", row.beforeLine, 4)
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
          ) : (
            <div className="gh-diff-scroll">
              <table className="gh-diff-table gh-diff-table--split">
                <colgroup>
                  <col className="gh-col-num" />
                  <col className="gh-col-split-code" />
                  <col className="gh-col-num" />
                  <col className="gh-col-split-code" />
                </colgroup>
                <tbody>
                  {blocks.map((block) => {
                    if (block.type === "gap") {
                      return renderGapRow(block, 4);
                    }
                    const splitRows = buildSplitRows(block.rows);
                    return (
                      <Fragment key={block.id}>
                        {block.header ? (
                          <tr className="gh-diff-hunk-row">
                            <td className="gh-diff-hunk-gutter">...</td>
                            <td className="gh-diff-hunk-header" colSpan={3}>
                              {block.header}
                            </td>
                          </tr>
                        ) : null}
                        {splitRows.map((sr) => {
                          const left = sr.left;
                          const right = sr.right;
                          const leftLine = left?.beforeLine ?? null;
                          const rightLine = right?.afterLine ?? null;
                          const leftSelected = isLineInSelection(
                            draft,
                            file.path,
                            "before",
                            leftLine,
                          );
                          const rightSelected = isLineInSelection(
                            draft,
                            file.path,
                            "after",
                            rightLine,
                          );
                          const leftKey =
                            leftLine !== null ? `before:${leftLine}` : undefined;
                          const rightKey =
                            rightLine !== null ? `after:${rightLine}` : undefined;
                          const leftTokens =
                            leftLine !== null ? beforeTokens?.[leftLine - 1] : null;
                          const rightTokens =
                            rightLine !== null ? afterTokens?.[rightLine - 1] : null;

                          return (
                            <Fragment key={sr.key}>
                              <tr className="gh-diff-row">
                                <td
                                  className={[
                                    "gh-diff-num gh-diff-num--action",
                                    left ? `gh-diff-cell--${left.kind}` : "gh-diff-cell--empty",
                                    leftSelected ? "gh-diff-cell--selected" : "",
                                    leftKey && flashKey === leftKey ? "gh-diff-cell--flash" : "",
                                  ]
                                    .filter(Boolean)
                                    .join(" ")}
                                  data-anchor-key={leftKey}
                                >
                                  {!compareMode && leftLine !== null ? (
                                    <button
                                      type="button"
                                      className="gh-add-comment-btn"
                                      aria-label={`Comment on before line ${leftLine}`}
                                      title="Add question on before line (Shift+click for range)"
                                      onClick={(e) =>
                                        handleLineCommentClick(e, "before", leftLine)
                                      }
                                    >
                                      <Plus size={12} />
                                    </button>
                                  ) : null}
                                  <span>{leftLine ?? ""}</span>
                                </td>
                                <td
                                  className={[
                                    "gh-diff-code gh-diff-code--split-left",
                                    left ? `gh-diff-cell--${left.kind}` : "gh-diff-cell--empty",
                                    leftSelected ? "gh-diff-cell--selected" : "",
                                    leftKey && flashKey === leftKey ? "gh-diff-cell--flash" : "",
                                  ]
                                    .filter(Boolean)
                                    .join(" ")}
                                >
                                  {left ? (
                                    <RenderedDiffCode row={left} tokens={leftTokens} />
                                  ) : (
                                    "\u00A0"
                                  )}
                                </td>
                                <td
                                  className={[
                                    "gh-diff-num gh-diff-num--action",
                                    right ? `gh-diff-cell--${right.kind}` : "gh-diff-cell--empty",
                                    rightSelected ? "gh-diff-cell--selected" : "",
                                    rightKey && flashKey === rightKey ? "gh-diff-cell--flash" : "",
                                  ]
                                    .filter(Boolean)
                                    .join(" ")}
                                  data-anchor-key={rightKey}
                                >
                                  {!compareMode && rightLine !== null ? (
                                    <button
                                      type="button"
                                      className="gh-add-comment-btn"
                                      aria-label={`Comment on after line ${rightLine}`}
                                      title="Add question on after line (Shift+click for range)"
                                      onClick={(e) =>
                                        handleLineCommentClick(e, "after", rightLine)
                                      }
                                    >
                                      <Plus size={12} />
                                    </button>
                                  ) : null}
                                  <span>{rightLine ?? ""}</span>
                                </td>
                                <td
                                  className={[
                                    "gh-diff-code",
                                    right ? `gh-diff-cell--${right.kind}` : "gh-diff-cell--empty",
                                    rightSelected ? "gh-diff-cell--selected" : "",
                                    rightKey && flashKey === rightKey ? "gh-diff-cell--flash" : "",
                                  ]
                                    .filter(Boolean)
                                    .join(" ")}
                                >
                                  {right ? (
                                    <RenderedDiffCode row={right} tokens={rightTokens} />
                                  ) : (
                                    "\u00A0"
                                  )}
                                </td>
                              </tr>
                              {leftLine !== null
                                ? renderInlineSlot("before", leftLine, 4)
                                : null}
                              {rightLine !== null
                                ? renderInlineSlot("after", rightLine, 4)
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
  theme,
  diffLayout,
  showFull,
  compareMode,
  threadsByFile,
  findingsByFile,
  selectedFixIDs,
  canToggleFixes,
  replyingCommentID,
  viewedBusy,
  focusedTarget,
  onSubmitComment,
  onReply,
  onToggleCommentStatus,
  onToggleViewed,
  onToggleFixID,
  onInspectFinding,
  onJumpToFile,
}: GitHubDiffViewProps) {
  if (files.length === 0) {
    return <div className="empty-state">No files in this review revision.</div>;
  }

  return (
    <div className="gh-diff-feed">
      {files.map((file) => {
        const focusLine =
          focusedTarget && focusedTarget.filePath === file.path
            ? {
                side: focusedTarget.side,
                line: focusedTarget.line,
                seq: focusedTarget.seq,
              }
            : null;
        return (
          <DiffFileCard
            key={`${revision}-${file.path}`}
            file={file}
            allFiles={allFiles}
            symbolIndex={symbolIndex}
            revision={revision}
            theme={theme}
            diffLayout={diffLayout}
            showFull={showFull}
            compareMode={compareMode}
            threads={threadsByFile.get(file.path) ?? []}
            findings={findingsByFile.get(file.path) ?? []}
            selectedFixIDs={selectedFixIDs}
            canToggleFixes={canToggleFixes}
            replyingCommentID={replyingCommentID}
            viewedBusy={viewedBusy}
            focusLine={focusLine}
            onSubmitComment={onSubmitComment}
            onReply={onReply}
            onToggleCommentStatus={onToggleCommentStatus}
            onToggleViewed={onToggleViewed}
            onToggleFixID={onToggleFixID}
            onInspectFinding={onInspectFinding}
            onJumpToFile={onJumpToFile}
          />
        );
      })}
    </div>
  );
}
