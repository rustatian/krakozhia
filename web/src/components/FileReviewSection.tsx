import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Check,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  PanelRightClose,
  PanelRightOpen,
} from "lucide-react";
import type { UITheme } from "../lib/highlight";
import type { SymbolDeclaration } from "../lib/reviewUtils";
import { useWalkthroughRailLayout } from "../lib/useWalkthroughRailLayout";
import {
  buildWalkthroughModel,
  computeOrthogonalConnector,
  resolveEffectiveCodeMode,
  type CodeCanvasMode,
  type OrthogonalConnector,
} from "../lib/walkthroughUtils";
import type {
  FileChangeType,
  ReviewCommentThread,
  ReviewFile,
  ReviewWhyNote,
} from "../types";
import { MonacoCodeStage, type EditorAnchorMetrics } from "./MonacoCodeStage";
import { WalkthroughRail, type DraftSelection } from "./WalkthroughRail";

export type { DraftSelection };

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
  theme: UITheme;
  buildMode?: boolean;
  revisionLabelPrefix?: string;
  whyTagLabel?: string;
  activeDraft: DraftSelection | null;
  submittingComment: boolean;
  commentError: string | null;
  onStartComment: (draft: DraftSelection) => void;
  onCancelComment: () => void;
  onSubmitComment: (body: string) => Promise<void>;
  onSubmitAnchoredQuestion?: (
    filePath: string,
    side: "after" | "before",
    startLine: number,
    endLine: number,
    body: string,
  ) => Promise<void>;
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
  onSubmitAnchoredQuestion,
  onReply,
  onToggleCommentStatus,
  onJumpToFile,
  onToggleViewed,
}: FileReviewSectionProps) {
  const [collapsed, setCollapsed] = useState(false);
  const [localMode, setLocalMode] = useState<CodeCanvasMode>(
    globalFullFile ? "final" : "original",
  );
  const [viewedBusy, setViewedBusy] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const [peekActiveDiff, setPeekActiveDiff] = useState(false);
  const [anchorMetrics, setAnchorMetrics] = useState<EditorAnchorMetrics | null>(null);
  const [connector, setConnector] = useState<OrthogonalConnector | null>(null);

  const stageRef = useRef<HTMLDivElement>(null);
  const editorPaneRef = useRef<HTMLDivElement>(null);
  const railScrollRef = useRef<HTMLDivElement>(null);
  const activeCardElRef = useRef<HTMLElement | null>(null);

  const {
    railWidth,
    railCollapsed,
    resizingRail,
    setRailCollapsed,
    toggleRailCollapsed,
    resizerProps,
    scrollCardIntoView,
  } = useWalkthroughRailLayout({
    stageRef,
    railRef: railScrollRef,
    persistCollapsed: false,
  });

  useEffect(() => {
    setLocalMode(globalFullFile ? "final" : "original");
  }, [globalFullFile]);

  const effectiveMode = resolveEffectiveCodeMode(
    localMode,
    changeType,
    beforeContent,
    afterContent,
  );

  const model = useMemo(
    () =>
      buildWalkthroughModel({
        beforeContent,
        afterContent,
        changeType,
        revision,
        whyNotes: showWhy ? whyNotes : [],
        threads,
      }),
    [beforeContent, afterContent, changeType, revision, showWhy, whyNotes, threads],
  );

  const [activeItemId, setActiveItemId] = useState<string | null>(
    () => model.items[0]?.id ?? null,
  );
  const [activeItemScrollSeq, setActiveItemScrollSeq] = useState(0);

  const selectWalkthroughItem = useCallback((id: string) => {
    setActiveItemId(id);
    setActiveItemScrollSeq((n) => n + 1);
  }, []);

  useEffect(() => {
    if (!model.items.some((it) => it.id === activeItemId)) {
      setActiveItemId(model.items[0]?.id ?? null);
    }
  }, [model.items, activeItemId]);

  const recomputeConnector = useCallback(() => {
    const stageEl = stageRef.current;
    const editorEl = editorPaneRef.current;
    const cardEl = activeCardElRef.current;
    if (
      railCollapsed ||
      !stageEl ||
      !editorEl ||
      !cardEl ||
      !anchorMetrics ||
      !anchorMetrics.visible ||
      effectiveMode === "diff"
    ) {
      setConnector(null);
      return;
    }
    const stageRect = stageEl.getBoundingClientRect();
    const editorRect = editorEl.getBoundingClientRect();
    const cardRect = cardEl.getBoundingClientRect();
    if (
      cardRect.bottom < stageRect.top + 8 ||
      cardRect.top > stageRect.bottom - 8
    ) {
      setConnector(null);
      return;
    }
    const next = computeOrthogonalConnector(
      {
        right: editorRect.right - stageRect.left - 8,
        midY: editorRect.top - stageRect.top + anchorMetrics.midY,
      },
      {
        left: cardRect.left - stageRect.left,
        anchorY: cardRect.top - stageRect.top + Math.min(26, cardRect.height / 2),
      },
    );
    setConnector(next);
  }, [anchorMetrics, effectiveMode, railCollapsed]);

  useLayoutEffect(() => {
    if (collapsed || railCollapsed || !activeItemId || activeItemScrollSeq === 0) {
      return;
    }
    scrollCardIntoView(activeCardElRef.current);
  }, [activeItemId, activeItemScrollSeq, collapsed, railCollapsed, scrollCardIntoView]);

  useLayoutEffect(() => {
    recomputeConnector();
  }, [recomputeConnector, activeItemId, peekActiveDiff, railWidth, railCollapsed]);

  useEffect(() => {
    const rail = railScrollRef.current;
    const onUpdate = () => recomputeConnector();
    rail?.addEventListener("scroll", onUpdate, { passive: true });
    window.addEventListener("resize", onUpdate);
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(onUpdate) : null;
    if (ro) {
      if (stageRef.current) {
        ro.observe(stageRef.current);
      }
      if (editorPaneRef.current) {
        ro.observe(editorPaneRef.current);
      }
      if (rail) {
        ro.observe(rail);
      }
    }
    return () => {
      rail?.removeEventListener("scroll", onUpdate);
      window.removeEventListener("resize", onUpdate);
      ro?.disconnect();
    };
  }, [recomputeConnector, collapsed, railCollapsed]);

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
    changeType === "renamed" && oldPath && oldPath !== path ? `${oldPath} -> ${path}` : path;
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
          {changeType !== "context" && !isUnchangedInCompare ? (
            <span className="file-diffstat">
              <span className="stat-add">+{addedLines}</span>
              <span className="stat-del">-{deletedLines}</span>
            </span>
          ) : null}
          {openCount > 0 ? (
            <span className="file-meta-pill file-meta-pill--warn">{openCount} open</span>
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

          {changeType !== "context" && !omittedReason && (!buildMode || revealed) ? (
            <div className="segmented" role="group" aria-label={`Code mode for ${path}`}>
              {(["original", "final", "diff"] as const).map((m) => (
                <button
                  key={m}
                  type="button"
                  className={
                    effectiveMode === m ? "segmented-item active" : "segmented-item"
                  }
                  onClick={() => setLocalMode(m)}
                >
                  {m === "original" ? "Original" : m === "final" ? "Final" : "Diff"}
                </button>
              ))}
            </div>
          ) : null}

          {!omittedReason && !isUnchangedInCompare && (!buildMode || revealed) ? (
            <button
              type="button"
              className={!railCollapsed ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
              onClick={toggleRailCollapsed}
              aria-expanded={!railCollapsed}
              aria-label={railCollapsed ? "Show walkthrough panel" : "Hide walkthrough panel"}
              title={railCollapsed ? "Show walkthrough panel" : "Hide walkthrough panel"}
            >
              {railCollapsed ? <PanelRightOpen size={13} /> : <PanelRightClose size={13} />}
              <span>Walkthrough ({model.items.length})</span>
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
          {isUnchangedInCompare ? (
            <div className="file-empty-notice">No changes between the compared revisions.</div>
          ) : omittedReason ? (
            <div className="file-empty-notice">File content omitted ({omittedReason}).</div>
          ) : buildMode && !revealed ? (
            <div className="tut-build-placeholder">
              Build Mode active: implement <code>{path}</code> using the step instructions and
              hints above, then click Reveal to compare.
            </div>
          ) : (
            <div
              ref={stageRef}
              className={[
                "option-c-stage option-c-stage--embedded",
                resizingRail ? "option-c-stage--resizing" : "",
                railCollapsed ? "option-c-stage--rail-hidden" : "",
              ]
                .filter(Boolean)
                .join(" ")}
            >
              {connector ? (
                <svg className="option-c-connector-svg" aria-hidden="true">
                  <path className="option-c-connector-path" d={connector.pathD} />
                  <circle
                    className="option-c-connector-dot"
                    cx={connector.startX}
                    cy={connector.startY}
                    r={3.5}
                  />
                  <polygon
                    className="option-c-connector-dot"
                    points={`${connector.endX},${connector.endY} ${connector.endX - 7},${connector.endY - 4} ${connector.endX - 7},${connector.endY + 4}`}
                  />
                </svg>
              ) : null}

              <div ref={editorPaneRef} className="option-c-editor-pane">
                <MonacoCodeStage
                  filePath={path}
                  language={language}
                  beforeContent={beforeContent}
                  afterContent={afterContent}
                  codeMode={effectiveMode}
                  diffSplit={diffStyle === "split"}
                  diffShowFull={globalFullFile}
                  showMinimap={false}
                  theme={theme}
                  items={model.items}
                  activeItemId={activeItemId}
                  peekActiveDiff={peekActiveDiff}
                  compareMode={compareMode}
                  onSelectItem={selectWalkthroughItem}
                  onAskRange={(r) => {
                    setRailCollapsed(false);
                    onStartComment({
                      filePath: path,
                      side: r.side,
                      startLine: r.startLine,
                      endLine: r.endLine,
                    });
                  }}
                  onActiveAnchorChange={setAnchorMetrics}
                />
              </div>

              {!railCollapsed ? (
                <>
                  <div {...resizerProps} />

                  <div
                    ref={railScrollRef}
                    className="option-c-rail-pane"
                    style={railWidth !== null ? { flexBasis: `${railWidth}px` } : undefined}
                  >
                    <WalkthroughRail
                      scopeKey={sectionId}
                      filePath={path}
                      revision={revision}
                      revisionLabelPrefix={revisionLabelPrefix}
                      whyTagLabel={whyTagLabel}
                      codeMode={effectiveMode}
                      items={model.items}
                      fileWhyNotes={model.fileWhyNotes}
                      topThreads={model.topThreads}
                      activeItemId={activeItemId}
                      peekActiveDiff={peekActiveDiff}
                      compareMode={compareMode}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      replyingCommentID={replyingCommentID}
                      activeDraft={activeDraft}
                      submittingComment={submittingComment}
                      commentError={commentError}
                      onSelectItem={selectWalkthroughItem}
                      onTogglePeekDiff={() => setPeekActiveDiff((v) => !v)}
                      onSubmitAnchoredQuestion={async (side, startLine, endLine, body) => {
                        if (onSubmitAnchoredQuestion) {
                          await onSubmitAnchoredQuestion(path, side, startLine, endLine, body);
                        } else {
                          onStartComment({ filePath: path, side, startLine, endLine });
                        }
                      }}
                      onCancelDraft={onCancelComment}
                      onSubmitDraft={onSubmitComment}
                      onReply={onReply}
                      onToggleCommentStatus={onToggleCommentStatus}
                      onJumpToFile={onJumpToFile}
                      activeCardRef={(el) => {
                        activeCardElRef.current = el;
                      }}
                      onHide={() => setRailCollapsed(true)}
                    />
                  </div>
                </>
              ) : null}
            </div>
          )}
        </div>
      ) : null}
    </section>
  );
}
