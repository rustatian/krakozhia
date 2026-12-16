import { Fragment, useMemo, useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Columns2,
  MessageSquarePlus,
  PanelRightClose,
  RotateCcw,
  Send,
} from "lucide-react";
import type { UITheme } from "../lib/highlight";
import {
  extractInlineCodeRefs,
  shouldFoldCommentSectionByDefault,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
import {
  WALKTHROUGH_CHANGE_COLLAPSED_LINES,
  WALKTHROUGH_CHANGE_COLLAPSE_THRESHOLD,
  getActiveRangeForMode,
  getCardThreadsStatusAction,
  getWalkthroughCardChangeView,
  walkthroughDraftKey,
  walkthroughItemAnchor,
  type CardThreadsStatusAction,
  type CodeCanvasMode,
  type WalkthroughItem,
} from "../lib/walkthroughUtils";
import type { ReviewCommentThread, ReviewFile, ReviewWhyNote } from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { CommentSection } from "./CommentSection";
import { CommentThreadCard } from "./CommentThreadCard";
import { MarkdownText } from "./MarkdownText";
import { WhyCard } from "./WhyCard";

export interface DraftSelection {
  filePath: string;
  side: "after" | "before";
  startLine: number;
  endLine: number;
}

interface WalkthroughRailProps {
  scopeKey?: string;
  filePath: string;
  revision: number;
  revisionLabelPrefix?: string;
  whyTagLabel?: string;
  codeMode: CodeCanvasMode;
  items: WalkthroughItem[];
  fileWhyNotes: ReviewWhyNote[];
  topThreads: ReviewCommentThread[];
  activeItemId: string | null;
  peekActiveDiff: boolean;
  compareMode: boolean;
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme: UITheme;
  replyingCommentID: number;
  activeDraft: DraftSelection | null;
  submittingComment: boolean;
  commentError: string | null;
  onSelectItem: (id: string) => void;
  onTogglePeekDiff: () => void;
  onSubmitAnchoredQuestion: (
    side: "after" | "before",
    startLine: number,
    endLine: number,
    body: string,
  ) => Promise<void>;
  onCancelDraft: () => void;
  onSubmitDraft: (body: string) => Promise<void>;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleCommentStatus: (
    commentID: number,
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onToggleCommentsStatus?: (
    commentIDs: number[],
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
  activeCardRef?: (el: HTMLElement | null) => void;
  onHide?: () => void;
  hideTitle?: string;
}

function formatLineRange(start: number, end: number, anchorOnly: boolean): string {
  if (anchorOnly) {
    return `~L${start}`;
  }
  return start === end ? `L${start}` : `L${start}-${end}`;
}

function DiffStatCounts({ added, deleted }: { added: number; deleted: number }) {
  return (
    <>
      {added > 0 ? <span className="stat-add">+{added}</span> : null}
      {added > 0 && deleted > 0 ? " " : null}
      {deleted > 0 ? <span className="stat-del">-{deleted}</span> : null}
    </>
  );
}

function ActiveWhyBlock({
  notes,
  allFiles,
  symbolIndex,
  theme,
  onJumpToFile,
}: {
  notes: ReviewWhyNote[];
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme: UITheme;
  onJumpToFile?: (filePath: string) => void;
}) {
  return (
    <div className="wt-why-list">
      {notes.map((note) => (
        <SingleWhyEntry
          key={note.id}
          note={note}
          allFiles={allFiles}
          symbolIndex={symbolIndex}
          theme={theme}
          onJumpToFile={onJumpToFile}
        />
      ))}
    </div>
  );
}

function SingleWhyEntry({
  note,
  allFiles,
  symbolIndex,
  theme,
  onJumpToFile,
}: {
  note: ReviewWhyNote;
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme: UITheme;
  onJumpToFile?: (filePath: string) => void;
}) {
  const refs = useMemo(
    () =>
      extractInlineCodeRefs(note.body_md, allFiles, note.references, {
        currentFilePath: note.file_path,
        symbolIndex,
      }),
    [note.body_md, note.references, note.file_path, allFiles, symbolIndex],
  );
  return (
    <div className="wt-why-entry">
      {note.category ? <span className="why-category">{note.category}</span> : null}
      <MarkdownText text={note.body_md} className="why-body" />
      <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
    </div>
  );
}

export function WalkthroughRail({
  scopeKey = "",
  filePath,
  revision,
  revisionLabelPrefix,
  whyTagLabel,
  codeMode,
  items,
  fileWhyNotes,
  topThreads,
  activeItemId,
  peekActiveDiff,
  compareMode,
  allFiles,
  symbolIndex,
  theme,
  replyingCommentID,
  activeDraft,
  submittingComment,
  commentError,
  onSelectItem,
  onTogglePeekDiff,
  onSubmitAnchoredQuestion,
  onCancelDraft,
  onSubmitDraft,
  onReply,
  onToggleCommentStatus,
  onToggleCommentsStatus,
  onJumpToFile,
  activeCardRef,
  onHide,
  hideTitle,
}: WalkthroughRailProps) {
  const [inlineDrafts, setInlineDrafts] = useState<Record<string, string>>({});
  const [expandedChanges, setExpandedChanges] = useState<Record<string, boolean>>({});
  const [inlineBusyId, setInlineBusyId] = useState<string | null>(null);
  const [statusBusyItemId, setStatusBusyItemId] = useState<string | null>(null);
  const [inlineError, setInlineError] = useState<{ itemId: string; message: string } | null>(null);
  const [topThreadsFolded, setTopThreadsFolded] = useState<boolean | null>(null);

  async function handleCardThreadsStatus(
    itemID: string,
    action: CardThreadsStatusAction,
  ) {
    if (statusBusyItemId) {
      return;
    }
    setStatusBusyItemId(itemID);
    setInlineError(null);
    try {
      if (onToggleCommentsStatus) {
        await onToggleCommentsStatus(action.targetCommentIDs, action.nextStatus);
      } else {
        for (const id of action.targetCommentIDs) {
          await onToggleCommentStatus(id, action.nextStatus);
        }
      }
    } catch (err) {
      setInlineError({
        itemId: itemID,
        message: err instanceof Error ? err.message : "Failed to update comments",
      });
    } finally {
      setStatusBusyItemId(null);
    }
  }

  async function submitCardQuestion(item: WalkthroughItem) {
    const draftKey = walkthroughDraftKey(scopeKey, revision, filePath, item);
    const raw = (inlineDrafts[draftKey] ?? "").trim();
    if (!raw || inlineBusyId) {
      return;
    }
    const { side, range } = walkthroughItemAnchor(item);
    setInlineBusyId(draftKey);
    setInlineError(null);
    try {
      await onSubmitAnchoredQuestion(side, range.start, range.end, raw);
      setInlineDrafts((prev) => ({ ...prev, [draftKey]: "" }));
    } catch (err) {
      setInlineError({
        itemId: draftKey,
        message: err instanceof Error ? err.message : "Failed to save question",
      });
    } finally {
      setInlineBusyId(null);
    }
  }

  return (
    <div className="wt-rail-inner">
      <div className="wt-rail-header">
        <span className="wt-rail-title">
          Walkthrough ({items.length} {items.length === 1 ? "item" : "items"})
        </span>
        <div className="wt-rail-header-actions">
          {!compareMode && codeMode !== "diff" && activeItemId ? (
            <button
              type="button"
              className={peekActiveDiff ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
              onClick={onTogglePeekDiff}
              title="Show or hide inline diff peek inside the editor"
            >
              <Columns2 size={12} />
              <span>{peekActiveDiff ? "Hide peek" : "Peek diff"}</span>
            </button>
          ) : null}
          {onHide ? (
            <button
              type="button"
              className="sidebar-collapse-btn"
              onClick={onHide}
              aria-label="Hide walkthrough panel"
              title={hideTitle ?? "Hide walkthrough panel"}
            >
              <PanelRightClose size={13} />
              <span>Hide</span>
            </button>
          ) : null}
        </div>
      </div>

      {fileWhyNotes.length > 0 ? (
        <div className="wt-file-notes">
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
            const effectiveFolded =
              topThreadsFolded ?? shouldFoldCommentSectionByDefault(topThreads);
            return (
              <CommentSection
                title="File & prior threads"
                variant="file"
                threads={topThreads}
                folded={effectiveFolded}
                onToggle={() => setTopThreadsFolded(!effectiveFolded)}
              >
                <div className="wt-top-threads">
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

      {activeDraft && activeDraft.filePath === filePath ? (
        <div className="wt-draft-wrap">
          <CommentComposer
            label={
              activeDraft.startLine === activeDraft.endLine
                ? `Ask about ${filePath} L${activeDraft.startLine}`
                : `Ask about ${filePath} L${activeDraft.startLine}-${activeDraft.endLine}`
            }
            placeholder="Ask a question or request a change for these lines..."
            submitLabel="Post question"
            submittingLabel="Posting..."
            submitting={submittingComment}
            error={commentError}
            onSubmit={onSubmitDraft}
            onCancel={onCancelDraft}
          />
        </div>
      ) : null}

      {items.length === 0 ? (
        <div className="wt-empty">
          No diff hunks or line annotations in this file. Select any line in the editor to ask a
          question.
        </div>
      ) : (
        <div className="wt-cards">
          {items.map((item) => {
            const isActive = item.id === activeItemId;
            const range = getActiveRangeForMode(item, codeMode);
            const loc = formatLineRange(range.start, range.end, range.anchorOnly);
            const openQ = item.threads.filter((t) => t.root.status === "open").length;
            const category = item.whyNotes.find((n) => n.category)?.category;

            if (!isActive) {
              return (
                <button
                  key={item.id}
                  type="button"
                  className="wt-card wt-card--collapsed"
                  onClick={() => onSelectItem(item.id)}
                >
                  <div className="wt-card-head">
                    <span className="wt-card-head-left">
                      <ChevronRight size={13} className="wt-chev" />
                      <span className={`wt-index wt-index--${item.changeKind}`}>
                        #{item.index}
                      </span>
                      <span className="wt-card-title">{item.title}</span>
                    </span>
                    <span className="wt-card-meta">
                      <span className="mono">{loc}</span>
                      {openQ > 0 ? <span className="open-count">{openQ}</span> : null}
                    </span>
                  </div>
                  <div className="wt-card-summary-row">
                    <span className="wt-summary-stats mono">
                      <DiffStatCounts added={item.addedCount} deleted={item.deletedCount} />
                      {item.whyNotes.length > 0 ? (
                        <span className="wt-why-pill">{item.whyNotes.length} WHY</span>
                      ) : null}
                    </span>
                    {category ? <span className="why-category">{category}</span> : null}
                  </div>
                </button>
              );
            }

            const changeView = getWalkthroughCardChangeView(item, codeMode);
            const itemKey = walkthroughDraftKey(scopeKey, revision, filePath, item);

            return (
              <article
                key={item.id}
                ref={activeCardRef}
                className="wt-card wt-card--active"
              >
                <header className="wt-card-head wt-card-head--active">
                  <div className="wt-card-head-left">
                    <ChevronDown size={13} className="wt-chev" />
                    <span className={`wt-index wt-index--${item.changeKind}`}>
                      #{item.index}
                    </span>
                    <span className="wt-card-title">{item.title}</span>
                  </div>
                  <span className="wt-card-meta mono">
                    {!changeView ? (
                      <DiffStatCounts added={item.addedCount} deleted={item.deletedCount} />
                    ) : null}
                    <span>{loc}</span>
                    {category ? <span className="why-category">{category}</span> : null}
                  </span>
                </header>

                {changeView ? (
                  <section className="wt-section">
                    <div className="wt-sec-head">
                      <span className="wt-sec-label wt-sec-label--change">
                        {changeView.label}
                      </span>
                      <span className="wt-sec-sub mono">
                        <DiffStatCounts added={item.addedCount} deleted={item.deletedCount} />
                      </span>
                    </div>
                    {changeView.kind === "lines" ? (
                      (() => {
                        const collapsible =
                          changeView.lines.length > WALKTHROUGH_CHANGE_COLLAPSE_THRESHOLD;
                        const expanded = Boolean(expandedChanges[itemKey]);
                        const visibleLines =
                          collapsible && !expanded
                            ? changeView.lines.slice(0, WALKTHROUGH_CHANGE_COLLAPSED_LINES)
                            : changeView.lines;
                        return (
                          <div className="wt-mini-diff mono">
                            <div className="wt-diff-grid">
                              {visibleLines.map((line) => (
                                <Fragment key={`${line.kind}-${line.lineNumber}`}>
                                  <span
                                    className={`wt-diff-gutter wt-diff-cell--${line.kind}`}
                                    aria-hidden="true"
                                  >
                                    <span>{line.lineNumber}</span>
                                    <span className="wt-diff-sign">
                                      {line.kind === "del" ? "-" : "+"}
                                    </span>
                                  </span>
                                  <span className={`wt-diff-code wt-diff-cell--${line.kind}`}>
                                    {line.segments.length > 0
                                      ? line.segments.map((seg, idx) =>
                                          seg.changed ? (
                                            <mark
                                              key={idx}
                                              className={`wt-diff-tok wt-diff-tok--${line.kind}`}
                                            >
                                              {seg.text}
                                            </mark>
                                          ) : (
                                            <span key={idx}>{seg.text}</span>
                                          ),
                                        )
                                      : "\u00a0"}
                                  </span>
                                </Fragment>
                              ))}
                            </div>
                            {collapsible ? (
                              <button
                                type="button"
                                className="wt-diff-expand-btn"
                                onClick={() =>
                                  setExpandedChanges((prev) => ({
                                    ...prev,
                                    [itemKey]: !prev[itemKey],
                                  }))
                                }
                              >
                                {expanded
                                  ? "Show fewer lines"
                                  : `Show all ${changeView.lines.length} lines (${changeView.lines.length - visibleLines.length} more)`}
                              </button>
                            ) : null}
                          </div>
                        );
                      })()
                    ) : (
                      <div className="wt-change-notice mono">{changeView.notice}</div>
                    )}
                  </section>
                ) : null}

                {item.whyNotes.length > 0 ? (
                  <section className="wt-section">
                    <div className="wt-sec-head">
                      <span className="wt-sec-label wt-sec-label--why">
                        {whyTagLabel ?? "Why"}
                      </span>
                    </div>
                    <ActiveWhyBlock
                      notes={item.whyNotes}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      onJumpToFile={onJumpToFile}
                    />
                  </section>
                ) : null}

                {!compareMode
                  ? (() => {
                      const cardStatusAction = getCardThreadsStatusAction(item.threads);
                      return (
                        <section className="wt-section">
                          <div className="wt-sec-head">
                            <span className="wt-sec-label wt-sec-label--qa">
                              Questions ({item.threads.length})
                            </span>
                            <div className="wt-sec-head-right">
                              <span className="wt-sec-sub mono">Anchored to {loc}</span>
                              {cardStatusAction ? (
                                <button
                                  type="button"
                                  className={
                                    cardStatusAction.nextStatus === "resolved"
                                      ? "btn-resolve btn-sm"
                                      : "btn-ghost btn-sm"
                                  }
                                  disabled={statusBusyItemId !== null}
                                  onClick={() =>
                                    void handleCardThreadsStatus(itemKey, cardStatusAction)
                                  }
                                >
                                  {cardStatusAction.nextStatus === "resolved" ? (
                                    <CheckCircle2 size={12} />
                                  ) : (
                                    <RotateCcw size={12} />
                                  )}
                                  <span>{cardStatusAction.label}</span>
                                </button>
                              ) : null}
                            </div>
                          </div>

                          {item.threads.length > 0 ? (
                            <div className="wt-threads-stack">
                              {item.threads.map((thread) => (
                                <CommentThreadCard
                                  key={`${revision}-${thread.root.id}`}
                                  thread={thread}
                                  currentRevision={revision}
                                  revisionLabelPrefix={revisionLabelPrefix}
                                  allFiles={allFiles}
                                  symbolIndex={symbolIndex}
                                  theme={theme}
                                  agentReplying={replyingCommentID === thread.root.id}
                                  hideStatusAction
                                  onReply={onReply}
                                  onToggleStatus={onToggleCommentStatus}
                                  onJumpToFile={onJumpToFile}
                                />
                              ))}
                            </div>
                          ) : null}

                          {inlineError?.itemId === itemKey ? (
                            <div className="inline-error">{inlineError.message}</div>
                          ) : null}

                          <form
                            className="wt-qa-form"
                            onSubmit={(e) => {
                              e.preventDefault();
                              void submitCardQuestion(item);
                            }}
                          >
                            <input
                              type="text"
                              className="wt-qa-input"
                              placeholder={`Ask a question about #${item.index}...`}
                              value={inlineDrafts[itemKey] ?? ""}
                              onChange={(e) =>
                                setInlineDrafts((prev) => ({
                                  ...prev,
                                  [itemKey]: e.target.value,
                                }))
                              }
                              disabled={inlineBusyId === itemKey}
                            />
                            <button
                              type="submit"
                              className="btn-primary btn-sm"
                              disabled={
                                inlineBusyId === itemKey || !(inlineDrafts[itemKey] ?? "").trim()
                              }
                            >
                              {inlineBusyId === itemKey ? (
                                <span>...</span>
                              ) : (
                                <>
                                  <Send size={12} />
                                  <span>Ask</span>
                                </>
                              )}
                            </button>
                          </form>
                        </section>
                      );
                    })()
                  : null}
              </article>
            );
          })}
        </div>
      )}

      {!compareMode && !activeDraft ? (
        <div className="wt-rail-footer">
          <MessageSquarePlus size={12} />
          <span>Tip: Select any lines in the editor to ask outside a change block.</span>
        </div>
      ) : null}
    </div>
  );
}
