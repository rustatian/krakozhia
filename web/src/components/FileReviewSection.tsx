import { useMemo, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  MessageSquarePlus,
} from "lucide-react";
import {
  parseDiffFromFile,
  type DiffLineAnnotation,
  type FileContents,
  type FileDiffMetadata,
  type LineAnnotation,
  type SelectedLineRange,
} from "@pierre/diffs";
import { File, FileDiff } from "@pierre/diffs/react";
import type {
  FileChangeType,
  ReviewCommentThread,
  ReviewFile,
  ReviewWhyNote,
} from "../types";
import {
  mapSideToPierre,
  mapPierreSideToStore,
  shouldFoldCommentSectionByDefault,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
import { WhyCard } from "./WhyCard";
import { CommentSection } from "./CommentSection";
import { CommentThreadCard } from "./CommentThreadCard";
import { CommentComposer } from "./CommentComposer";

export interface DraftSelection {
  filePath: string;
  side: "after" | "before";
  startLine: number;
  endLine: number;
}

type AnnotationPayload =
  | { kind: "why"; note: ReviewWhyNote }
  | { kind: "thread"; thread: ReviewCommentThread }
  | { kind: "composer"; draft: DraftSelection };

const DIFFS_FONT_CSS = `
pre, code, [data-error-wrapper] {
  font-stretch: 100%;
  font-weight: 400;
}
`;

interface FileReviewSectionProps {
  sectionId: string;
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
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  revision: number;
  compareMode: boolean;
  isUnchangedInCompare: boolean;
  whyNotes: ReviewWhyNote[];
  threads: ReviewCommentThread[];
  replyingCommentID: number;
  showWhy: boolean;
  diffStyle: "unified" | "split";
  globalFullFile: boolean;
  theme: "dark" | "light";
  buildMode?: boolean;
  revisionLabelPrefix?: string;
  whyTagLabel?: string;
  activeDraft: DraftSelection | null;
  submittingComment: boolean;
  commentError: string | null;
  onStartComment: (draft: DraftSelection) => void;
  onCancelComment: () => void;
  onSubmitComment: (body: string) => Promise<void>;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleCommentStatus: (
    commentID: number,
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
  onToggleViewed?: (fileID: number, viewed: boolean) => Promise<void>;
}

const CHANGE_BADGE: Record<FileChangeType, { label: string; cls: string }> = {
  added: { label: "Added", cls: "chg-badge--added" },
  modified: { label: "Modified", cls: "chg-badge--modified" },
  deleted: { label: "Deleted", cls: "chg-badge--deleted" },
  renamed: { label: "Renamed", cls: "chg-badge--renamed" },
  context: { label: "Context", cls: "chg-badge--context" },
};

function countContentLines(text: string): number {
  if (!text) {
    return 0;
  }
  const trimmed = text.endsWith("\n") ? text.slice(0, -1) : text;
  return trimmed.split("\n").length;
}

function buildDiffMetadata(
  path: string,
  oldPath: string | undefined,
  changeType: FileChangeType,
  language: string | undefined,
  beforeContent: string,
  afterContent: string,
  cachePrefix: string,
): { metadata: FileDiffMetadata | null; error: string | null } {
  if (changeType === "context") {
    return { metadata: null, error: null };
  }
  if (beforeContent === afterContent) {
    return { metadata: null, error: null };
  }

  const langOpt = language ? { lang: language } : {};
  const oldFile: FileContents | null =
    changeType === "added"
      ? null
      : {
          name: oldPath || path,
          contents: beforeContent,
          cacheKey: `${cachePrefix}:old:${oldPath || path}`,
          ...langOpt,
        };
  const newFile: FileContents | null =
    changeType === "deleted"
      ? null
      : {
          name: path,
          contents: afterContent,
          cacheKey: `${cachePrefix}:new:${path}`,
          ...langOpt,
        };

  try {
    return {
      metadata: parseDiffFromFile(oldFile, newFile),
      error: null,
    };
  } catch (err) {
    return {
      metadata: null,
      error: err instanceof Error ? err.message : "Failed to parse diff",
    };
  }
}

export function FileReviewSection({
  sectionId,
  path,
  oldPath,
  changeType,
  language,
  addedLines,
  deletedLines,
  beforeContent,
  afterContent,
  omittedReason,
  fileRecord,
  allFiles,
  symbolIndex,
  revision,
  compareMode,
  isUnchangedInCompare,
  whyNotes,
  threads,
  replyingCommentID,
  showWhy,
  diffStyle,
  globalFullFile,
  theme,
  buildMode = false,
  revisionLabelPrefix,
  whyTagLabel,
  activeDraft,
  submittingComment,
  commentError,
  onStartComment,
  onCancelComment,
  onSubmitComment,
  onReply,
  onToggleCommentStatus,
  onJumpToFile,
  onToggleViewed,
}: FileReviewSectionProps) {
  const [collapsed, setCollapsed] = useState(false);
  const [localFullFile, setLocalFullFile] = useState<boolean | null>(null);
  const [viewedBusy, setViewedBusy] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const [topThreadsFolded, setTopThreadsFolded] = useState<boolean | null>(null);

  const isContext = changeType === "context";
  const fullFile = isContext ? true : (localFullFile ?? globalFullFile);

  const afterLineCount = useMemo(() => countContentLines(afterContent), [afterContent]);
  const beforeLineCount = useMemo(() => countContentLines(beforeContent), [beforeContent]);

  const cachePrefix = `${revision}:${compareMode ? "cmp" : "base"}:${path}`;
  const diffResult = useMemo(
    () =>
      buildDiffMetadata(
        path,
        oldPath,
        changeType,
        language,
        beforeContent,
        afterContent,
        cachePrefix,
      ),
    [path, oldPath, changeType, language, beforeContent, afterContent, cachePrefix],
  );

  const hasInlineDiffSurface =
    !omittedReason && (isContext || (diffResult.metadata !== null && !isUnchangedInCompare));

  const fileWhyNotes = useMemo(() => {
    if (!showWhy) {
      return [];
    }
    return hasInlineDiffSurface
      ? whyNotes.filter((n) => n.side === "file")
      : whyNotes;
  }, [showWhy, whyNotes, hasInlineDiffSurface]);

  const lineWhyNotes = useMemo(() => {
    if (!showWhy || !hasInlineDiffSurface) {
      return [];
    }
    return whyNotes.filter((n) => n.side !== "file");
  }, [showWhy, whyNotes, hasInlineDiffSurface]);

  const { inlineThreads, topThreads } = useMemo(() => {
    const inline: ReviewCommentThread[] = [];
    const top: ReviewCommentThread[] = [];
    for (const thread of threads) {
      const r = thread.root;
      if (r.side === "general" || r.revision !== revision || !hasInlineDiffSurface) {
        top.push(thread);
        continue;
      }
      if (isContext) {
        if (r.side === "after" && r.end_line >= 1 && r.end_line <= afterLineCount) {
          inline.push(thread);
        } else {
          top.push(thread);
        }
        continue;
      }
      const maxForSide = r.side === "before" ? beforeLineCount : afterLineCount;
      if (r.end_line >= 1 && r.end_line <= maxForSide) {
        inline.push(thread);
      } else {
        top.push(thread);
      }
    }
    return { inlineThreads: inline, topThreads: top };
  }, [threads, revision, hasInlineDiffSurface, isContext, afterLineCount, beforeLineCount]);

  const diffAnnotations = useMemo<DiffLineAnnotation<AnnotationPayload>[]>(() => {
    const list: DiffLineAnnotation<AnnotationPayload>[] = [];
    for (const note of lineWhyNotes) {
      list.push({
        side: mapSideToPierre(note.side === "before" ? "before" : "after"),
        lineNumber: note.end_line,
        metadata: { kind: "why", note },
      });
    }
    for (const thread of inlineThreads) {
      list.push({
        side: mapSideToPierre(thread.root.side === "before" ? "before" : "after"),
        lineNumber: thread.root.end_line,
        metadata: { kind: "thread", thread },
      });
    }
    if (activeDraft && activeDraft.filePath === path) {
      list.push({
        side: mapSideToPierre(activeDraft.side),
        lineNumber: activeDraft.endLine,
        metadata: { kind: "composer", draft: activeDraft },
      });
    }
    return list;
  }, [lineWhyNotes, inlineThreads, activeDraft, path]);

  const fileAnnotations = useMemo<LineAnnotation<AnnotationPayload>[]>(() => {
    const list: LineAnnotation<AnnotationPayload>[] = [];
    for (const note of lineWhyNotes) {
      if (note.side === "after") {
        list.push({ lineNumber: note.end_line, metadata: { kind: "why", note } });
      }
    }
    for (const thread of inlineThreads) {
      list.push({ lineNumber: thread.root.end_line, metadata: { kind: "thread", thread } });
    }
    if (activeDraft && activeDraft.filePath === path) {
      list.push({
        lineNumber: activeDraft.endLine,
        metadata: { kind: "composer", draft: activeDraft },
      });
    }
    return list;
  }, [lineWhyNotes, inlineThreads, activeDraft, path]);

  const fileContents = useMemo<FileContents>(
    () => ({
      name: path,
      contents: afterContent,
      cacheKey: `file:${cachePrefix}`,
      ...(language ? { lang: language } : {}),
    }),
    [path, afterContent, cachePrefix, language],
  );

  const selectedRange = useMemo<SelectedLineRange | null>(() => {
    if (!activeDraft || activeDraft.filePath !== path) {
      return null;
    }
    return {
      start: activeDraft.startLine,
      end: activeDraft.endLine,
      side: mapSideToPierre(activeDraft.side),
    };
  }, [activeDraft, path]);

  function handleSelectionEnd(range: SelectedLineRange | null, forceAfter: boolean) {
    if (!range || compareMode || omittedReason) {
      return;
    }
    const startLine = Math.min(range.start, range.end);
    const endLine = Math.max(range.start, range.end);
    const side = forceAfter
      ? "after"
      : mapPierreSideToStore(range.endSide ?? range.side ?? "additions");
    onStartComment({
      filePath: path,
      side,
      startLine,
      endLine,
    });
  }

  function renderAnnotationPayload(payload: AnnotationPayload) {
    switch (payload.kind) {
      case "why":
        return (
          <WhyCard
            note={payload.note}
            allFiles={allFiles}
            symbolIndex={symbolIndex}
            theme={theme}
            tagLabel={whyTagLabel}
            onJumpToFile={onJumpToFile}
            onComment={
              compareMode
                ? undefined
                : (n) =>
                    onStartComment({
                      filePath: n.file_path,
                      side: n.side === "before" ? "before" : "after",
                      startLine: n.start_line,
                      endLine: n.end_line,
                    })
            }
          />
        );
      case "thread":
        return (
          <CommentThreadCard
            thread={payload.thread}
            currentRevision={revision}
            revisionLabelPrefix={revisionLabelPrefix}
            allFiles={allFiles}
            symbolIndex={symbolIndex}
            theme={theme}
            agentReplying={replyingCommentID === payload.thread.root.id}
            onReply={onReply}
            onToggleStatus={onToggleCommentStatus}
            onJumpToFile={onJumpToFile}
          />
        );
      case "composer": {
        const d = payload.draft;
        const label =
          d.startLine === d.endLine
            ? `Comment on ${d.filePath} L${d.startLine}`
            : `Comment on ${d.filePath} L${d.startLine}-${d.endLine}`;
        return (
          <CommentComposer
            label={label}
            submitting={submittingComment}
            error={commentError}
            onSubmit={onSubmitComment}
            onCancel={onCancelComment}
          />
        );
      }
    }
  }

  async function handleViewedClick() {
    if (!fileRecord || !onToggleViewed || viewedBusy) {
      return;
    }
    setViewedBusy(true);
    try {
      await onToggleViewed(fileRecord.id, !fileRecord.viewed);
    } finally {
      setViewedBusy(false);
    }
  }

  const badge = CHANGE_BADGE[changeType];
  const displayTitle =
    changeType === "renamed" && oldPath && oldPath !== path
      ? `${oldPath} -> ${path}`
      : path;
  const openCount = threads.filter((t) => t.root.status === "open").length;

  return (
    <section
      id={sectionId}
      className={fileRecord?.viewed ? "file-card file-card--viewed" : "file-card"}
    >
      <header className="file-card-header">
        <div className="file-card-left">
          <button
            type="button"
            className="icon-btn"
            aria-label={collapsed ? `Expand ${path}` : `Collapse ${path}`}
            onClick={() => setCollapsed((c) => !c)}
          >
            {collapsed ? <ChevronRight size={15} /> : <ChevronDown size={15} />}
          </button>
          <span className={`chg-badge ${badge.cls}`}>{badge.label}</span>
          <span className="file-path-title">{displayTitle}</span>
          {!isContext &&
          !isUnchangedInCompare &&
          !(compareMode && omittedReason && addedLines === 0 && deletedLines === 0) ? (
            <span className="file-diffstat">
              <span className="stat-add">+{addedLines}</span>
              <span className="stat-del">-{deletedLines}</span>
            </span>
          ) : null}
          {whyNotes.length > 0 ? (
            <span className="file-meta-pill">{whyNotes.length} WHY</span>
          ) : null}
          {openCount > 0 ? (
            <span className="file-meta-pill file-meta-pill--warn">
              {openCount} open
            </span>
          ) : null}
        </div>

        <div className="file-card-right">
          {buildMode && !omittedReason && !compareMode ? (
            <button
              type="button"
              className="btn-ghost btn-sm"
              onClick={() => setRevealed((v) => !v)}
            >
              {revealed ? <EyeOff size={13} /> : <Eye size={13} />}
              <span>{revealed ? "Hide" : "Reveal"}</span>
            </button>
          ) : null}

          {!isContext && !omittedReason && !compareMode && (!buildMode || revealed) ? (
            <div className="segmented" role="group" aria-label={`View mode for ${path}`}>
              <button
                type="button"
                className={!fullFile ? "segmented-item active" : "segmented-item"}
                onClick={() => setLocalFullFile(false)}
              >
                Diff
              </button>
              <button
                type="button"
                className={fullFile ? "segmented-item active" : "segmented-item"}
                onClick={() => setLocalFullFile(true)}
              >
                Full
              </button>
            </div>
          ) : null}

          {!compareMode && hasInlineDiffSurface && (afterLineCount > 0 || beforeLineCount > 0) ? (
            <button
              type="button"
              className="btn-ghost btn-sm"
              title="Comment on first visible line"
              onClick={() => {
                if (!isContext && !fullFile && diffResult.metadata?.hunks.length) {
                  const h0 = diffResult.metadata.hunks[0];
                  const side = h0.additionCount === 0 ? "before" : "after";
                  const line = Math.max(
                    1,
                    side === "before" ? h0.deletionStart : h0.additionStart,
                  );
                  onStartComment({
                    filePath: path,
                    side,
                    startLine: line,
                    endLine: line,
                  });
                  return;
                }
                const side = afterLineCount > 0 ? "after" : "before";
                onStartComment({
                  filePath: path,
                  side,
                  startLine: 1,
                  endLine: 1,
                });
              }}
            >
              <MessageSquarePlus size={13} />
              <span>Comment</span>
            </button>
          ) : null}

          {fileRecord && onToggleViewed && !compareMode ? (
            <button
              type="button"
              className={fileRecord.viewed ? "viewed-btn viewed-btn--on" : "viewed-btn"}
              onClick={() => void handleViewedClick()}
              disabled={viewedBusy}
            >
              <Check size={13} />
              <span>Viewed</span>
            </button>
          ) : null}
        </div>
      </header>

      {!collapsed ? (
        <div className="file-card-body">
          {fileWhyNotes.length > 0 ? (
            <div className="file-top-stack">
              {fileWhyNotes.map((note) => (
                <WhyCard
                  key={note.id}
                  note={note}
                  allFiles={allFiles}
                  symbolIndex={symbolIndex}
                  theme={theme}
                  tagLabel={whyTagLabel}
                  onJumpToFile={onJumpToFile}
                />
              ))}
            </div>
          ) : null}

          {topThreads.length > 0
            ? (() => {
                const effectiveTopThreadsFolded =
                  topThreadsFolded ?? shouldFoldCommentSectionByDefault(topThreads);
                return (
                  <CommentSection
                    title="File comments"
                    variant="file"
                    threads={topThreads}
                    folded={effectiveTopThreadsFolded}
                    onToggle={() => setTopThreadsFolded(!effectiveTopThreadsFolded)}
                  >
                    <div className="file-top-stack comment-section-file-body">
                      {topThreads.map((thread) => (
                        <CommentThreadCard
                          key={`${revision}-${thread.root.id}`}
                          thread={thread}
                          currentRevision={revision}
                          revisionLabelPrefix={revisionLabelPrefix}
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
                  </CommentSection>
                );
              })()
            : null}

          {isUnchangedInCompare ? (
            <div className="file-empty-notice">
              No changes between the compared revisions.
            </div>
          ) : omittedReason ? (
            <div className="file-empty-notice">
              File content omitted ({omittedReason}).
            </div>
          ) : buildMode && !revealed ? (
            <div className="tut-build-placeholder">
              Build Mode active: implement <code>{path}</code> using the step instructions and hints above, then click Reveal to compare.
            </div>
          ) : isContext ? (
            <File<AnnotationPayload>
              file={fileContents}
              lineAnnotations={fileAnnotations}
              selectedLines={selectedRange}
              renderAnnotation={(annotation) =>
                renderAnnotationPayload(annotation.metadata)
              }
              options={{
                theme: { dark: "pierre-dark", light: "pierre-light" },
                themeType: theme,
                disableFileHeader: true,
                overflow: "scroll",
                unsafeCSS: DIFFS_FONT_CSS,
                enableLineSelection: !compareMode,
                onLineSelectionEnd: (range) => handleSelectionEnd(range, true),
              }}
            />
          ) : diffResult.metadata ? (
            <FileDiff<AnnotationPayload>
              fileDiff={diffResult.metadata}
              lineAnnotations={diffAnnotations}
              selectedLines={selectedRange}
              renderAnnotation={(annotation) =>
                renderAnnotationPayload(annotation.metadata)
              }
              options={{
                theme: { dark: "pierre-dark", light: "pierre-light" },
                themeType: theme,
                diffStyle,
                expandUnchanged: fullFile,
                hunkSeparators: "line-info",
                diffIndicators: "bars",
                disableFileHeader: true,
                overflow: "scroll",
                unsafeCSS: DIFFS_FONT_CSS,
                enableLineSelection: !compareMode,
                onLineSelectionEnd: (range) => handleSelectionEnd(range, false),
              }}
            />
          ) : diffResult.error ? (
            <div className="file-empty-notice">
              Could not render diff: {diffResult.error}
            </div>
          ) : (
            <div className="file-empty-notice">
              {changeType === "renamed"
                ? "File renamed without content changes."
                : "Empty file without diff lines."}
            </div>
          )}
        </div>
      ) : null}
    </section>
  );
}
