import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArchiveRestore,
  Check,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Eye,
  EyeOff,
  FileText,
  Folder,
  GraduationCap,
  Map as MapIcon,
  MessageSquarePlus,
  PanelRightClose,
  PanelRightOpen,
  RefreshCw,
  X,
} from "lucide-react";
import {
  ApiError,
  createComment,
  getReview,
  setFileViewed,
  syncReviewBranch,
  updateCommentStatus,
  updateReviewStatus,
} from "../api";
import type { UITheme } from "../lib/highlight";
import {
  buildCrossFileSymbolIndex,
  canApproveReviewRevision,
  canSyncReviewBranch,
  countCommentsByFile,
  createReconnectRefreshTracker,
  findNewerReadyRevision,
  getLatestOverviewRevision,
  orderReviewFiles,
  pairInterRevisionFiles,
  resolveOverviewDisplayMode,
  shouldFoldCommentSectionByDefault,
} from "../lib/reviewUtils";
import { isReviewTutorialEligible } from "../lib/tutorialUtils";
import { useWalkthroughRailLayout } from "../lib/useWalkthroughRailLayout";
import {
  buildWalkthroughModel,
  computeOrthogonalConnector,
  groupFilesByFolder,
  resolveEffectiveCodeMode,
  type CodeCanvasMode,
  type OrthogonalConnector,
} from "../lib/walkthroughUtils";
import type {
  AgentPresenceStatus,
  FileChangeType,
  Review,
  ReviewCommentThread,
  ReviewDetailResponse,
  ReviewFile,
  ReviewStreamEvent,
  ReviewWhyNote,
} from "../types";
import { AppShell } from "./AppShell";
import { CommentComposer } from "./CommentComposer";
import { CommentSection } from "./CommentSection";
import { CommentThreadCard } from "./CommentThreadCard";
import { LearnPRModal } from "./LearnPRModal";
import { MarkdownText } from "./MarkdownText";
import { MonacoCodeStage, type EditorAnchorMetrics } from "./MonacoCodeStage";
import { ReviewDiagram } from "./ReviewDiagram";
import { WalkthroughRail, type DraftSelection } from "./WalkthroughRail";

interface ReviewWorkspaceProps {
  reviewID: string;
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  onOpenTutorial: (id: string) => void;
}

const CODE_MODE_STORAGE_KEY = "krakozhia.review.codeMode";

function readInitialCodeMode(): CodeCanvasMode {
  try {
    const saved = localStorage.getItem(CODE_MODE_STORAGE_KEY);
    if (saved === "original" || saved === "final" || saved === "diff") {
      return saved;
    }
  } catch {
    // Ignore storage errors.
  }
  return "original";
}

const STATUS_LABEL: Record<Review["status"], string> = {
  draft: "Draft",
  open: "Open",
  changes_requested: "Changes requested",
  approved: "Approved",
  archived: "Archived",
};

const CHANGE_LETTER: Record<string, string> = {
  added: "A",
  modified: "M",
  deleted: "D",
  renamed: "R",
  context: "C",
};

interface ActiveFileDescriptor {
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

export function ReviewWorkspace({
  reviewID,
  theme,
  onToggleTheme,
  onNavigate,
  onOpenTutorial,
}: ReviewWorkspaceProps) {
  const [learnModalOpen, setLearnModalOpen] = useState(false);
  const [detail, setDetail] = useState<ReviewDetailResponse | null>(null);
  const [selectedRevision, setSelectedRevision] = useState<number>(0);
  const [compareRevision, setCompareRevision] = useState<number>(0);
  const [compareDetail, setCompareDetail] = useState<ReviewDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [preferredCodeMode, setPreferredCodeMode] = useState<CodeCanvasMode>(() =>
    readInitialCodeMode(),
  );
  const [diffSplit, setDiffSplit] = useState(true);
  const [diffShowFull, setDiffShowFull] = useState(false);
  const [showMinimap, setShowMinimap] = useState(false);
  const [showWhy, setShowWhy] = useState(true);
  const [overviewOpen, setOverviewOpen] = useState(false);
  const [fileQuery, setFileQuery] = useState("");
  const [activeFilePath, setActiveFilePath] = useState<string>("");
  const [activeItemId, setActiveItemId] = useState<string | null>(null);
  const [activeItemScrollSeq, setActiveItemScrollSeq] = useState(0);
  const [peekActiveDiff, setPeekActiveDiff] = useState(false);

  const [activeDraft, setActiveDraft] = useState<DraftSelection | null>(null);
  const [generalComposerOpen, setGeneralComposerOpen] = useState(false);
  const [submittingComment, setSubmittingComment] = useState(false);
  const [commentError, setCommentError] = useState<string | null>(null);
  const [statusBusy, setStatusBusy] = useState(false);
  const [viewedBusy, setViewedBusy] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [syncNotice, setSyncNotice] = useState<{
    message: string;
    fromRevision?: number;
    toRevision?: number;
  } | null>(null);
  const [agentStatus, setAgentStatus] = useState<AgentPresenceStatus>("offline");
  const [replyingCommentID, setReplyingCommentID] = useState(0);
  const [pendingNewRevision, setPendingNewRevision] = useState<number | null>(null);
  const [generalCommentsFolded, setGeneralCommentsFolded] = useState<boolean | null>(null);

  const [anchorMetrics, setAnchorMetrics] = useState<EditorAnchorMetrics | null>(null);
  const [connector, setConnector] = useState<OrthogonalConnector | null>(null);

  const fileSearchRef = useRef<HTMLInputElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const editorPaneRef = useRef<HTMLDivElement>(null);
  const railScrollRef = useRef<HTMLDivElement>(null);
  const activeCardElRef = useRef<HTMLElement | null>(null);
  const detailReqSeqRef = useRef(0);
  const syncSeqRef = useRef(0);
  const syncingRef = useRef(false);
  const detailRef = useRef<ReviewDetailResponse | null>(null);
  detailRef.current = detail;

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
    persistCollapsed: true,
  });

  const selectWalkthroughItem = useCallback((id: string) => {
    setActiveItemId(id);
    setActiveItemScrollSeq((n) => n + 1);
  }, []);

  const setCodeMode = useCallback((mode: CodeCanvasMode) => {
    setPreferredCodeMode(mode);
    try {
      localStorage.setItem(CODE_MODE_STORAGE_KEY, mode);
    } catch {
      // Ignore storage errors.
    }
  }, []);

  const loadDetail = useCallback(
    async (rev: number) => {
      const reqSeq = ++detailReqSeqRef.current;
      setLoading(true);
      try {
        const next = await getReview(reviewID, rev > 0 ? rev : undefined);
        if (reqSeq !== detailReqSeqRef.current) {
          return;
        }
        detailRef.current = next;
        setDetail(next);
        setSelectedRevision(next.revision.revision);
        setPendingNewRevision((prev) =>
          prev !== null && next.revision.revision >= prev ? null : prev,
        );
        setError(null);
      } catch (err) {
        if (reqSeq !== detailReqSeqRef.current) {
          return;
        }
        setError(err instanceof Error ? err.message : "Failed to load review");
      } finally {
        if (reqSeq === detailReqSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [reviewID],
  );

  const silentRefresh = useCallback(async (): Promise<ReviewDetailResponse | null> => {
    const current = detailRef.current;
    if (!current) {
      return null;
    }
    const reqSeq = ++detailReqSeqRef.current;
    try {
      const next = await getReview(reviewID, current.revision.revision);
      if (reqSeq !== detailReqSeqRef.current) {
        return null;
      }
      detailRef.current = next;
      setDetail(next);
      setSelectedRevision(next.revision.revision);
      const newerReady = findNewerReadyRevision(next.revisions, current.revision.revision);
      if (newerReady !== null) {
        setPendingNewRevision(newerReady);
      }
      return next;
    } catch {
      return null;
    }
  }, [reviewID]);

  useEffect(() => {
    setSelectedRevision(0);
    setCompareRevision(0);
    setCompareDetail(null);
    setActiveDraft(null);
    setGeneralComposerOpen(false);
    setGeneralCommentsFolded(null);
    setAgentStatus("offline");
    setReplyingCommentID(0);
    setPendingNewRevision(null);
    syncSeqRef.current += 1;
    syncingRef.current = false;
    setSyncing(false);
    setSyncNotice(null);
    setActiveFilePath("");
    setActiveItemId(null);
    setActiveItemScrollSeq(0);
    setPeekActiveDiff(false);
    void loadDetail(0);
  }, [reviewID, loadDetail]);

  useEffect(() => {
    const source = new EventSource(
      `/reviews/api/reviews/${encodeURIComponent(reviewID)}/events`,
    );
    const reconnect = createReconnectRefreshTracker();

    const parseStreamEvent = (raw: string): ReviewStreamEvent | null => {
      try {
        return JSON.parse(raw) as ReviewStreamEvent;
      } catch {
        return null;
      }
    };

    const handlePresence = (e: MessageEvent<string>) => {
      const ev = parseStreamEvent(e.data);
      if (ev?.agent_status) {
        setAgentStatus(ev.agent_status);
        setReplyingCommentID(
          ev.agent_status === "replying" ? (ev.replying_comment_id ?? 0) : 0,
        );
      }
    };

    const handleRefresh = () => {
      if (syncingRef.current) {
        return;
      }
      void silentRefresh();
    };

    const handleRevisionReady = (e: MessageEvent<string>) => {
      const ev = parseStreamEvent(e.data);
      if (syncingRef.current) {
        return;
      }
      const currentRev = detailRef.current?.revision.revision ?? 0;
      void silentRefresh();
      if (ev?.revision && ev.revision > currentRev) {
        setPendingNewRevision(ev.revision);
      }
    };

    const handleDeleted = () => {
      setAgentStatus("offline");
      setReplyingCommentID(0);
      setError("This review was deleted.");
      source.close();
    };

    source.addEventListener("presence", handlePresence);
    source.addEventListener("comment.created", handleRefresh);
    source.addEventListener("comment.replied", handleRefresh);
    source.addEventListener("comment.status", handleRefresh);
    source.addEventListener("file.viewed", handleRefresh);
    source.addEventListener("review.status", handleRefresh);
    source.addEventListener("revision.created", handleRefresh);
    source.addEventListener("revision.ready", handleRevisionReady);
    source.addEventListener("review.deleted", handleDeleted);
    source.onopen = () => {
      if (!reconnect.onOpen() || syncingRef.current) {
        return;
      }
      if (!detailRef.current) {
        void loadDetail(0);
        return;
      }
      void silentRefresh();
    };
    source.onerror = () => {
      reconnect.onError();
      setAgentStatus("offline");
      setReplyingCommentID(0);
    };

    return () => {
      source.close();
    };
  }, [reviewID, loadDetail, silentRefresh]);

  const headRevisionNumber = detail?.revision.revision ?? 0;

  useEffect(() => {
    setCompareDetail(null);
    if (
      compareRevision <= 0 ||
      headRevisionNumber <= 0 ||
      compareRevision >= headRevisionNumber
    ) {
      return;
    }
    let cancelled = false;
    getReview(reviewID, compareRevision)
      .then((res) => {
        if (!cancelled) {
          setCompareDetail(res);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load base revision");
        }
      });
    return () => {
      cancelled = true;
    };
  }, [compareRevision, headRevisionNumber, reviewID]);

  const ordered = useMemo(
    () =>
      detail
        ? orderReviewFiles(detail.files, detail.revision.reading_order)
        : { changedFiles: [], contextFiles: [] },
    [detail],
  );

  const comparePairs = useMemo(() => {
    if (!detail || !compareDetail || compareDetail.revision.revision !== compareRevision) {
      return null;
    }
    return pairInterRevisionFiles(compareDetail.files, detail.files);
  }, [detail, compareDetail, compareRevision]);

  const overviewMode = useMemo(() => {
    if (!detail) {
      return null;
    }
    return resolveOverviewDisplayMode({
      revisions: detail.revisions,
      currentRevision: detail.revision.revision,
      compareRevision,
      fallbackLatestRevision: detail.review.current_revision,
      currentStepSummaryMD: detail.revision.step_summary_md,
    });
  }, [detail, compareRevision]);

  const compareMode = overviewMode?.kind === "compare";

  const availableFiles = useMemo<ActiveFileDescriptor[]>(() => {
    if (compareMode) {
      return (comparePairs ?? []).map((p) => ({
        path: p.path,
        oldPath: p.oldPath,
        changeType: p.changeType,
        language: p.language,
        addedLines: p.addedLines,
        deletedLines: p.deletedLines,
        beforeContent: p.beforeContent,
        afterContent: p.afterContent,
        omittedReason: p.omittedReason,
        fileRecord: p.headFile,
        isUnchangedInCompare: p.isUnchangedBetweenRevisions,
      }));
    }
    return [...ordered.changedFiles, ...ordered.contextFiles].map((f) => ({
      path: f.path,
      oldPath: f.old_path,
      changeType: f.change_type,
      language: f.language,
      addedLines: f.added_lines,
      deletedLines: f.deleted_lines,
      beforeContent: f.before_content,
      afterContent: f.after_content,
      omittedReason: f.omitted_reason,
      fileRecord: f,
      isUnchangedInCompare: false,
    }));
  }, [compareMode, comparePairs, ordered.changedFiles, ordered.contextFiles]);

  // Select first file automatically when detail loads or file set changes.
  useEffect(() => {
    if (availableFiles.length === 0) {
      setActiveFilePath("");
      return;
    }
    if (!availableFiles.some((f) => f.path === activeFilePath)) {
      setActiveFilePath(availableFiles[0].path);
    }
  }, [availableFiles, activeFilePath]);

  const activeFile = useMemo(
    () => availableFiles.find((f) => f.path === activeFilePath) ?? availableFiles[0] ?? null,
    [availableFiles, activeFilePath],
  );

  const commentCounts = useMemo(
    () => (detail ? countCommentsByFile(detail.comments) : {}),
    [detail],
  );

  const generalThreads = useMemo(
    () => (detail ? detail.comments.filter((t) => t.root.side === "general") : []),
    [detail],
  );

  const whyByFile = useMemo(() => {
    const map = new Map<string, ReviewWhyNote[]>();
    if (!detail) {
      return map;
    }
    for (const note of detail.why_notes) {
      const list = map.get(note.file_path) ?? [];
      list.push(note);
      map.set(note.file_path, list);
    }
    return map;
  }, [detail]);

  const threadsByFile = useMemo(() => {
    const map = new Map<string, ReviewCommentThread[]>();
    if (!detail) {
      return map;
    }
    for (const t of detail.comments) {
      if (!t.root.file_path) {
        continue;
      }
      const list = map.get(t.root.file_path) ?? [];
      list.push(t);
      map.set(t.root.file_path, list);
    }
    return map;
  }, [detail]);

  const symbolIndex = useMemo(
    () => buildCrossFileSymbolIndex(detail?.files ?? []),
    [detail?.files],
  );

  const activeWalkthrough = useMemo(() => {
    if (!activeFile || !detail) {
      return { items: [], fileWhyNotes: [], topThreads: [] };
    }
    return buildWalkthroughModel({
      beforeContent: activeFile.beforeContent,
      afterContent: activeFile.afterContent,
      changeType: activeFile.changeType,
      revision: detail.revision.revision,
      whyNotes: !compareMode && showWhy ? (whyByFile.get(activeFile.path) ?? []) : [],
      threads: compareMode ? [] : (threadsByFile.get(activeFile.path) ?? []),
    });
  }, [activeFile, detail, compareMode, showWhy, whyByFile, threadsByFile]);

  useEffect(() => {
    if (!activeWalkthrough.items.some((it) => it.id === activeItemId)) {
      setActiveItemId(activeWalkthrough.items[0]?.id ?? null);
      setPeekActiveDiff(false);
    }
  }, [activeWalkthrough.items, activeItemId]);

  const effectiveCodeMode: CodeCanvasMode = activeFile
    ? resolveEffectiveCodeMode(
        preferredCodeMode,
        activeFile.changeType,
        activeFile.beforeContent,
        activeFile.afterContent,
      )
    : preferredCodeMode;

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
      effectiveCodeMode === "diff"
    ) {
      setConnector(null);
      return;
    }
    const stageRect = stageEl.getBoundingClientRect();
    const editorRect = editorEl.getBoundingClientRect();
    const cardRect = cardEl.getBoundingClientRect();
    if (cardRect.bottom < stageRect.top + 8 || cardRect.top > stageRect.bottom - 8) {
      setConnector(null);
      return;
    }
    const next = computeOrthogonalConnector(
      {
        right: editorRect.right - stageRect.left - 10,
        midY: editorRect.top - stageRect.top + anchorMetrics.midY,
      },
      {
        left: cardRect.left - stageRect.left,
        anchorY: cardRect.top - stageRect.top + Math.min(24, cardRect.height / 2),
      },
    );
    setConnector(next);
  }, [anchorMetrics, effectiveCodeMode, railCollapsed]);

  useLayoutEffect(() => {
    if (railCollapsed) {
      return;
    }
    if (railScrollRef.current) {
      railScrollRef.current.scrollTop = 0;
    }
    if (activeCardElRef.current) {
      scrollCardIntoView(activeCardElRef.current, true);
    }
  }, [activeFilePath, railCollapsed, scrollCardIntoView]);

  useLayoutEffect(() => {
    if (railCollapsed || !activeItemId || activeItemScrollSeq === 0) {
      return;
    }
    scrollCardIntoView(activeCardElRef.current);
  }, [activeItemId, activeItemScrollSeq, railCollapsed, scrollCardIntoView]);

  useLayoutEffect(() => {
    recomputeConnector();
  }, [
    recomputeConnector,
    activeItemId,
    peekActiveDiff,
    activeFilePath,
    overviewOpen,
    railWidth,
    railCollapsed,
  ]);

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
  }, [recomputeConnector, activeFilePath, railCollapsed]);

  const stepActiveItem = useCallback(
    (delta: number) => {
      const list = activeWalkthrough.items;
      if (list.length === 0) {
        return;
      }
      const curIdx = list.findIndex((it) => it.id === activeItemId);
      const nextIdx =
        curIdx < 0 ? 0 : (curIdx + delta + list.length) % list.length;
      selectWalkthroughItem(list[nextIdx].id);
    },
    [activeWalkthrough.items, activeItemId, selectWalkthroughItem],
  );

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName;
      if (
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        target?.isContentEditable
      ) {
        if (e.key === "Escape") {
          setActiveDraft(null);
          setGeneralComposerOpen(false);
        }
        return;
      }
      if (e.key === "/") {
        e.preventDefault();
        fileSearchRef.current?.focus();
      } else if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key === "]") {
        e.preventDefault();
        toggleRailCollapsed();
      } else if (e.key === "n") {
        e.preventDefault();
        stepActiveItem(1);
      } else if (e.key === "p") {
        e.preventDefault();
        stepActiveItem(-1);
      } else if (e.key === "Escape") {
        setActiveDraft(null);
        setGeneralComposerOpen(false);
        setPeekActiveDiff(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [stepActiveItem, toggleRailCollapsed]);

  const filteredChanged = useMemo(() => {
    const q = fileQuery.trim().toLowerCase();
    if (!q) {
      return ordered.changedFiles;
    }
    return ordered.changedFiles.filter((f) => f.path.toLowerCase().includes(q));
  }, [ordered.changedFiles, fileQuery]);

  const filteredContext = useMemo(() => {
    const q = fileQuery.trim().toLowerCase();
    if (!q) {
      return ordered.contextFiles;
    }
    return ordered.contextFiles.filter((f) => f.path.toLowerCase().includes(q));
  }, [ordered.contextFiles, fileQuery]);

  const filteredComparePairs = useMemo(() => {
    if (!comparePairs) {
      return [];
    }
    const q = fileQuery.trim().toLowerCase();
    if (!q) {
      return comparePairs;
    }
    return comparePairs.filter((p) => p.path.toLowerCase().includes(q));
  }, [comparePairs, fileQuery]);

  const changedFolderGroups = useMemo(
    () => groupFilesByFolder(filteredChanged),
    [filteredChanged],
  );

  const viewedCount = ordered.changedFiles.filter((f) => f.viewed).length;
  const openCommentCount = detail
    ? detail.comments.filter((t) => t.root.status === "open").length
    : 0;

  async function refreshCurrent() {
    if (!detail) {
      return;
    }
    const reqSeq = ++detailReqSeqRef.current;
    const next = await getReview(reviewID, detail.revision.revision);
    if (reqSeq === detailReqSeqRef.current) {
      setDetail(next);
    }
  }

  async function handleSubmitAnchoredQuestion(
    side: "after" | "before",
    startLine: number,
    endLine: number,
    body: string,
  ) {
    if (!detail || !activeFile) {
      return;
    }
    await createComment(reviewID, {
      revision: detail.revision.revision,
      file_path: activeFile.path,
      side,
      start_line: startLine,
      end_line: endLine,
      body,
    });
    await refreshCurrent();
  }

  async function handleSubmitDraftComment(body: string) {
    if (!detail || !activeDraft) {
      return;
    }
    setSubmittingComment(true);
    setCommentError(null);
    try {
      await createComment(reviewID, {
        revision: detail.revision.revision,
        file_path: activeDraft.filePath,
        side: activeDraft.side,
        start_line: activeDraft.startLine,
        end_line: activeDraft.endLine,
        body,
      });
      setActiveDraft(null);
      await refreshCurrent();
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  async function handleSubmitGeneralComment(body: string) {
    if (!detail) {
      return;
    }
    setSubmittingComment(true);
    setCommentError(null);
    try {
      await createComment(reviewID, {
        revision: detail.revision.revision,
        side: "general",
        body,
      });
      setGeneralComposerOpen(false);
      setGeneralCommentsFolded(false);
      await refreshCurrent();
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  async function handleReply(parentID: number, body: string) {
    await createComment(reviewID, { parent_id: parentID, body });
    await refreshCurrent();
  }

  async function handleToggleCommentsStatus(
    commentIDs: number[],
    nextStatus: "resolved" | "open",
  ) {
    if (commentIDs.length === 0) {
      return;
    }
    const results = await Promise.allSettled(
      commentIDs.map((id) => updateCommentStatus(reviewID, id, nextStatus)),
    );
    const firstRejected = results.find(
      (r): r is PromiseRejectedResult => r.status === "rejected",
    );
    const anySucceeded = results.some((r) => r.status === "fulfilled");
    if (anySucceeded) {
      try {
        await refreshCurrent();
      } catch (refreshErr) {
        if (!firstRejected) {
          throw refreshErr;
        }
      }
    }
    if (firstRejected) {
      throw firstRejected.reason;
    }
  }

  async function handleToggleCommentStatus(
    commentID: number,
    nextStatus: "resolved" | "open",
  ) {
    await handleToggleCommentsStatus([commentID], nextStatus);
  }

  async function handleToggleViewed(fileID: number, viewed: boolean) {
    setViewedBusy(true);
    try {
      await setFileViewed(reviewID, fileID, viewed);
      detailReqSeqRef.current += 1;
      setError(null);
      setDetail((prev) => {
        if (!prev) {
          return prev;
        }
        return {
          ...prev,
          files: prev.files.map((f) => (f.id === fileID ? { ...f, viewed } : f)),
        };
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update viewed state");
    } finally {
      setViewedBusy(false);
    }
  }

  async function handleReviewDecision(status: "open" | "approved" | "archived") {
    if (statusBusy) {
      return;
    }
    setStatusBusy(true);
    setError(null);
    try {
      const expectedRevision =
        status === "approved" ? detail?.revision.revision : undefined;
      const updated = await updateReviewStatus(reviewID, status, expectedRevision);
      detailReqSeqRef.current += 1;
      setDetail((prev) => (prev ? { ...prev, review: updated } : prev));
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        const latest = await silentRefresh();
        const archivedConflict =
          latest?.review.status === "archived" ||
          err.message.toLowerCase().includes("archived");
        if (archivedConflict) {
          setError("This review is archived. Reopen it before approving.");
        } else if (latest) {
          const latestReady = getLatestOverviewRevision(
            latest.revisions,
            latest.review.current_revision,
          );
          if (latestReady > latest.revision.revision) {
            setPendingNewRevision(latestReady);
            setError(
              `Revision ${latestReady} is ready. Load the latest revision before approving.`,
            );
          } else {
            const latestRev = latest.revisions.find(
              (r) => r.revision === latest.review.current_revision,
            );
            if (latestRev?.status === "draft") {
              setError(
                `Revision ${latestRev.revision} is still a draft waiting for agent WHY annotations.`,
              );
            } else {
              setError(
                err.message ||
                  "A newer revision is present. Load the latest ready revision before approving.",
              );
            }
          }
        } else {
          setError(
            err.message ||
              "A newer revision is present. Load the latest ready revision before approving.",
          );
        }
      } else {
        setError(err instanceof Error ? err.message : "Failed to update status");
      }
    } finally {
      setStatusBusy(false);
    }
  }

  async function handleSyncBranch() {
    if (syncingRef.current || !detail) {
      return;
    }
    const prevRev = detail.revision.revision;
    const reqSeq = ++syncSeqRef.current;
    syncingRef.current = true;
    setSyncing(true);
    setError(null);
    setSyncNotice(null);
    try {
      const res = await syncReviewBranch(reviewID);
      if (reqSeq !== syncSeqRef.current) {
        return;
      }
      if (res.synced) {
        setPendingNewRevision(null);
        setCompareRevision(0);
        await loadDetail(res.revision);
        if (reqSeq !== syncSeqRef.current) {
          return;
        }
        if (detailRef.current?.revision.revision === res.revision) {
          setSyncNotice({
            message: res.message,
            fromRevision: prevRev > 0 && prevRev < res.revision ? prevRev : undefined,
            toRevision: res.revision,
          });
        }
      } else {
        setSyncNotice({ message: res.message });
      }
    } catch (err) {
      if (reqSeq === syncSeqRef.current) {
        setError(err instanceof Error ? err.message : "Failed to sync branch");
      }
    } finally {
      if (reqSeq === syncSeqRef.current) {
        syncingRef.current = false;
        setSyncing(false);
      }
    }
  }

  function jumpToFile(filePath: string) {
    setActiveFilePath(filePath);
    setOverviewOpen(false);
  }

  if (loading && !detail) {
    return (
      <AppShell
        activeSite="reviews"
        theme={theme}
        onToggleTheme={onToggleTheme}
        onNavigate={onNavigate}
        sidebarTitle="Review"
      >
        <div className="empty-state">Loading review...</div>
      </AppShell>
    );
  }

  if (error && !detail) {
    return (
      <AppShell
        activeSite="reviews"
        theme={theme}
        onToggleTheme={onToggleTheme}
        onNavigate={onNavigate}
        sidebarTitle="Review"
      >
        <div className="empty-state">
          <div className="banner-error">{error}</div>
          <button
            type="button"
            className="btn-ghost"
            onClick={() => onNavigate("/reviews")}
          >
            Back to reviews
          </button>
        </div>
      </AppShell>
    );
  }

  if (!detail || !overviewMode) {
    return null;
  }

  const rev = detail.revision;
  const review = detail.review;
  const compareBaseOptions = detail.revisions.filter((r) => r.revision < rev.revision);
  const isArchived = review.status === "archived";
  const canApprove = canApproveReviewRevision(review, rev);
  const canSync = canSyncReviewBranch(review);
  let syncTitle = `Sync latest commits from branch ${review.branch} on GitHub`;
  if (isArchived) {
    syncTitle = "Reopen this review before syncing with its branch";
  } else if (!canSync) {
    syncTitle = "Review must have a named branch to sync";
  }
  const latestRevInfo = detail.revisions.find(
    (r) => r.revision === review.current_revision,
  );
  let approveTitle = "Approve current revision";
  if (review.status === "approved") {
    approveTitle = "Review is already approved";
  } else if (rev.status !== "ready") {
    approveTitle = "Wait until revision notes finish loading before approving";
  } else if (rev.revision !== review.current_revision) {
    approveTitle =
      latestRevInfo?.status === "draft"
        ? `Revision ${review.current_revision} is still a draft waiting for agent WHY annotations`
        : `Switch to revision ${review.current_revision} before approving`;
  }

  const activeItemIndex = activeWalkthrough.items.findIndex(
    (it) => it.id === activeItemId,
  );

  const sidebarContent = (
    <>
      <div className="sidebar-stats">
        {compareMode ? (
          <span>
            {comparePairs ? `${comparePairs.length} compared` : "Loading comparison..."}
          </span>
        ) : (
          <span>
            {ordered.changedFiles.length} changed · {viewedCount}/{ordered.changedFiles.length} viewed
          </span>
        )}
        {!compareMode && openCommentCount > 0 ? (
          <span className="open-count">{openCommentCount} open</span>
        ) : null}
      </div>

      <div className="sidebar-filter-wrap">
        <input
          ref={fileSearchRef}
          type="search"
          className="sidebar-search"
          placeholder="Filter files ( / )"
          value={fileQuery}
          onChange={(e) => setFileQuery(e.target.value)}
        />
        {fileQuery ? (
          <button
            type="button"
            className="icon-btn"
            aria-label="Clear file filter"
            onClick={() => setFileQuery("")}
          >
            <X size={13} />
          </button>
        ) : null}
      </div>

      <div className="sidebar-file-list">
        {compareMode ? (
          comparePairs ? (
            <>
              <div className="sidebar-group-label">Compared files</div>
              {filteredComparePairs.map((pair) => (
                <div
                  key={pair.path}
                  className={
                    activeFile?.path === pair.path
                      ? "sidebar-file-row sidebar-file-row--active"
                      : "sidebar-file-row"
                  }
                >
                  <button
                    type="button"
                    className="sidebar-file-btn"
                    onClick={() => jumpToFile(pair.path)}
                    title={pair.path}
                  >
                    <span className={`tree-letter tree-letter--${pair.changeType}`}>
                      {CHANGE_LETTER[pair.changeType] ?? "M"}
                    </span>
                    <span className="tree-path">{pair.path}</span>
                    <span className="tree-counts">
                      {pair.isUnchangedBetweenRevisions ? (
                        <span className="tree-same">same</span>
                      ) : (
                        <>
                          <span className="tree-stat-add">+{pair.addedLines}</span>
                          <span className="tree-stat-del">-{pair.deletedLines}</span>
                        </>
                      )}
                    </span>
                  </button>
                </div>
              ))}
            </>
          ) : (
            <div className="sidebar-group-label">Loading compared files...</div>
          )
        ) : (
          <>
            <div className="sidebar-group-label">Changed files</div>
            {changedFolderGroups.map((group) => (
              <div key={group.folder || "__root__"} className="tree-folder-group">
                {group.folder ? (
                  <div className="tree-folder-label">
                    <Folder size={12} />
                    <span>{group.folder}</span>
                  </div>
                ) : null}
                {group.entries.map(({ file: f, baseName, orderIndex }) => {
                  const counts = commentCounts[f.path];
                  const whyCount = whyByFile.get(f.path)?.length ?? 0;
                  const isActive = activeFile?.path === f.path;
                  return (
                    <div
                      key={f.id}
                      className={
                        isActive
                          ? "sidebar-file-row sidebar-file-row--active"
                          : "sidebar-file-row"
                      }
                    >
                      <input
                        type="checkbox"
                        className="tree-viewed-chk"
                        checked={f.viewed}
                        aria-label={`Mark ${f.path} viewed`}
                        onChange={() => void handleToggleViewed(f.id, !f.viewed)}
                      />
                      <button
                        type="button"
                        className="sidebar-file-btn"
                        onClick={() => jumpToFile(f.path)}
                        title={f.path}
                      >
                        <span className="tree-order-num">{orderIndex}</span>
                        <span className={`tree-letter tree-letter--${f.change_type}`}>
                          {CHANGE_LETTER[f.change_type] ?? "M"}
                        </span>
                        <span className="tree-path">{baseName}</span>
                        <span className="tree-counts">
                          <span className="tree-stat-add">+{f.added_lines}</span>
                          <span className="tree-stat-del">-{f.deleted_lines}</span>
                          {whyCount > 0 ? <span className="tree-why">{whyCount}W</span> : null}
                          {counts?.open ? <span className="tree-open">{counts.open}</span> : null}
                        </span>
                      </button>
                    </div>
                  );
                })}
              </div>
            ))}

            {filteredContext.length > 0 ? (
              <>
                <div className="sidebar-group-label">Context files</div>
                {filteredContext.map((f) => (
                  <div
                    key={f.id}
                    className={
                      activeFile?.path === f.path
                        ? "sidebar-file-row sidebar-file-row--active"
                        : "sidebar-file-row"
                    }
                  >
                    <button
                      type="button"
                      className="sidebar-file-btn"
                      onClick={() => jumpToFile(f.path)}
                      title={f.path}
                    >
                      <span className="tree-letter tree-letter--context">C</span>
                      <span className="tree-path">{f.path}</span>
                    </button>
                  </div>
                ))}
              </>
            ) : null}
          </>
        )}
      </div>
    </>
  );

  const topbarLeft = (
    <>
      <span className="crumb-sep">/</span>
      <a
        href={`/projects/${encodeURIComponent(review.project)}?tab=reviews`}
        className="crumb-link"
        onClick={(e) => {
          if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
            return;
          }
          e.preventDefault();
          onNavigate(`/projects/${encodeURIComponent(review.project)}?tab=reviews`);
        }}
      >
        {review.project}
      </a>
      <span className="crumb-sep">/</span>
      <a
        href="/reviews"
        className="crumb-link"
        onClick={(e) => {
          if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
            return;
          }
          e.preventDefault();
          onNavigate("/reviews");
        }}
      >
        Reviews
      </a>
      <span className="crumb-sep">/</span>
      <span className="topbar-review-title" title={review.title}>
        {review.title}
      </span>
      <span className={`status-pill status-pill--${review.status}`}>
        {STATUS_LABEL[review.status]}
      </span>
      <span
        className={`agent-pill agent-pill--${agentStatus}`}
        title={
          agentStatus === "listening"
            ? "Agent watcher connected for live answers"
            : agentStatus === "replying"
              ? "Agent is actively handling this review"
              : "No agent watcher connected"
        }
      >
        <span className="agent-dot" aria-hidden="true" />
        <span>
          {agentStatus === "listening"
            ? "Agent live"
            : agentStatus === "replying"
              ? "Agent replying"
              : "Agent offline"}
        </span>
      </span>
    </>
  );

  const topbarRight = (
    <>
      {detail.revisions.length > 1 ? (
        <select
          aria-label="Revision"
          className="control-select control-select--compact"
          value={selectedRevision}
          onChange={(e) => {
            const nextRev = Number(e.target.value);
            setCompareRevision(0);
            setSyncNotice(null);
            void loadDetail(nextRev);
          }}
        >
          {detail.revisions.map((item) => (
            <option key={item.revision} value={item.revision}>
              Rev {item.revision} ({item.status})
            </option>
          ))}
        </select>
      ) : (
        <span className="meta-chip">Rev {rev.revision}</span>
      )}

      <button
        type="button"
        className="btn-ghost btn-sm"
        onClick={() => void handleSyncBranch()}
        disabled={syncing || !canSync}
        title={syncTitle}
      >
        <RefreshCw size={13} className={syncing ? "spin" : undefined} />
        <span>{syncing ? "Syncing..." : "Sync"}</span>
      </button>

      {compareBaseOptions.length > 0 ? (
        <select
          aria-label="Compare against revision"
          className="control-select control-select--compact"
          value={compareRevision}
          onChange={(e) => setCompareRevision(Number(e.target.value))}
        >
          <option value={0}>Base -&gt; Rev {rev.revision}</option>
          {compareBaseOptions.map((item) => (
            <option key={item.revision} value={item.revision}>
              Rev {item.revision} -&gt; Rev {rev.revision}
            </option>
          ))}
        </select>
      ) : null}

      <div className="segmented" role="group" aria-label="Code canvas mode">
        {(["original", "final", "diff"] as const).map((m) => (
          <button
            key={m}
            type="button"
            className={
              effectiveCodeMode === m ? "segmented-item active" : "segmented-item"
            }
            onClick={() => setCodeMode(m)}
            title={
              m === "original"
                ? "Clean original code with changed regions bracketed"
                : m === "final"
                  ? "Clean final code with changed regions bracketed"
                  : "VS Code diff view"
            }
          >
            {m === "original" ? "Original" : m === "final" ? "Final" : "Diff"}
          </button>
        ))}
      </div>

      <button
        type="button"
        className={overviewOpen ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
        onClick={() => setOverviewOpen((v) => !v)}
        title="Show review summary, test results, diagram, and general comments"
      >
        <FileText size={13} />
        <span>Overview</span>
      </button>

      <button
        type="button"
        className={showWhy ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
        onClick={() => setShowWhy((v) => !v)}
        disabled={compareMode}
        title={compareMode ? "WHY notes are hidden in compare mode" : "Toggle WHY notes"}
      >
        {showWhy ? <Eye size={13} /> : <EyeOff size={13} />}
        <span>WHY ({detail.why_notes.length})</span>
      </button>

      <button
        type="button"
        className={showMinimap ? "icon-btn active-toggle" : "icon-btn"}
        onClick={() => setShowMinimap((v) => !v)}
        aria-label="Toggle editor minimap"
        title="Toggle Monaco minimap"
      >
        <MapIcon size={14} />
      </button>

      <div className="action-group">
        {isReviewTutorialEligible(review.status, rev.status) ? (
          <button
            type="button"
            className="btn-ghost btn-sm"
            onClick={() => setLearnModalOpen(true)}
            title="Generate a standalone Learn this PR tutorial"
          >
            <GraduationCap size={13} />
            <span>Learn</span>
          </button>
        ) : null}

        {isArchived ? (
          <button
            type="button"
            className="btn-ghost btn-sm"
            onClick={() => void handleReviewDecision("open")}
            disabled={statusBusy}
          >
            <ArchiveRestore size={13} />
            <span>Reopen</span>
          </button>
        ) : (
          <>
            <button
              type="button"
              className="btn-resolve btn-sm"
              onClick={() => void handleReviewDecision("approved")}
              disabled={statusBusy || !canApprove}
              title={approveTitle}
            >
              <CheckCircle2 size={13} />
              <span>Approve</span>
            </button>
            <button
              type="button"
              className="icon-btn"
              title="Archive review"
              aria-label="Archive review"
              onClick={() => void handleReviewDecision("archived")}
              disabled={statusBusy}
            >
              <Archive size={14} />
            </button>
          </>
        )}
      </div>
    </>
  );

  return (
    <AppShell
      activeSite="reviews"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={topbarLeft}
      topbarRight={topbarRight}
      sidebarTitle="Sites & Files"
      sidebarBadge={String(ordered.changedFiles.length)}
      sidebarContent={sidebarContent}
      fullHeight
    >
      <div className="review-workbench">
        {error ? <div className="banner-error review-banner">{error}</div> : null}

        {rev.status === "draft" ? (
          <div className="banner-warn review-banner">
            Revision {rev.revision} is still a draft snapshot waiting for agent WHY annotations.
          </div>
        ) : null}

        {syncNotice ? (
          <div className="banner-info review-banner">
            <span>{syncNotice.message}</span>
            <div className="banner-info-actions">
              {syncNotice.fromRevision !== undefined && syncNotice.toRevision !== undefined ? (
                <button
                  type="button"
                  className="btn-primary btn-sm"
                  onClick={() => {
                    const fromRev = syncNotice.fromRevision;
                    if (fromRev !== undefined) {
                      setCompareRevision(fromRev);
                    }
                    setSyncNotice(null);
                  }}
                >
                  Compare Rev {syncNotice.fromRevision} -&gt; Rev {syncNotice.toRevision}
                </button>
              ) : null}
              <button
                type="button"
                className="icon-btn"
                aria-label="Dismiss sync message"
                onClick={() => setSyncNotice(null)}
              >
                <X size={13} />
              </button>
            </div>
          </div>
        ) : null}

        {pendingNewRevision !== null ? (
          <div className="banner-info review-banner">
            <span>Revision {pendingNewRevision} is ready.</span>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => {
                const target = pendingNewRevision;
                setPendingNewRevision(null);
                setSyncNotice(null);
                setCompareRevision(0);
                void loadDetail(target);
              }}
            >
              Load Rev {pendingNewRevision}
            </button>
          </div>
        ) : null}

        {overviewOpen ? (
          <section className="overview-drawer">
            <div className="overview-head">
              <div className="overview-head-left">
                <strong>Review summary and verification</strong>
                {overviewMode.kind === "compare" ? (
                  <span className="mono-chip">
                    Rev {overviewMode.fromRevision} -&gt; Rev {overviewMode.toRevision}
                  </span>
                ) : review.branch ? (
                  <span className="mono-chip">
                    {review.branch}
                    {review.base_ref ? ` -> ${review.base_ref}` : ""}
                  </span>
                ) : null}
                {rev.head_sha ? (
                  <span className="mono-chip">{rev.head_sha.slice(0, 8)}</span>
                ) : null}
              </div>
              <div className="overview-meta">
                {!compareMode ? (
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => {
                      setCommentError(null);
                      setGeneralComposerOpen((v) => !v);
                    }}
                  >
                    <MessageSquarePlus size={13} />
                    <span>General comment</span>
                  </button>
                ) : null}
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="Close overview"
                  onClick={() => setOverviewOpen(false)}
                >
                  <X size={14} />
                </button>
              </div>
            </div>

            <div className="overview-body">
              {overviewMode.kind === "compare" ? (
                overviewMode.steps.length === 0 ||
                overviewMode.steps.every((s) => !s.stepSummaryMD) ? (
                  <p className="muted-copy">
                    No step summary recorded for Rev {overviewMode.fromRevision} -&gt; Rev{" "}
                    {overviewMode.toRevision}.
                  </p>
                ) : overviewMode.steps.length === 1 &&
                  overviewMode.steps[0].fromRevision === overviewMode.fromRevision &&
                  overviewMode.steps[0].toRevision === overviewMode.toRevision ? (
                  <MarkdownText text={overviewMode.steps[0].stepSummaryMD} />
                ) : (
                  <div className="compare-step-list">
                    {overviewMode.steps.map((step) => (
                      <div
                        key={`${step.fromRevision}-${step.toRevision}`}
                        className="step-summary-card"
                      >
                        <div className="step-summary-head">
                          <span className="mono-chip">
                            Rev {step.fromRevision} -&gt; Rev {step.toRevision}
                          </span>
                          {step.headSHA ? (
                            <span className="mono-chip">{step.headSHA.slice(0, 8)}</span>
                          ) : null}
                        </div>
                        {step.stepSummaryMD ? (
                          <MarkdownText text={step.stepSummaryMD} />
                        ) : (
                          <p className="muted-copy">No step summary recorded for this step.</p>
                        )}
                      </div>
                    ))}
                  </div>
                )
              ) : overviewMode.kind === "base_historical" ? (
                <>
                  <div className="historical-summary-notice">
                    <span>
                      Overall review summary is shown on Base -&gt; Rev{" "}
                      {overviewMode.latestRevision}.
                    </span>
                    <button
                      type="button"
                      className="btn-ghost btn-sm"
                      onClick={() => {
                        setCompareRevision(0);
                        void loadDetail(overviewMode.latestRevision);
                      }}
                    >
                      View Base -&gt; Rev {overviewMode.latestRevision}
                    </button>
                  </div>
                  {overviewMode.stepSummaryMD ? (
                    <div className="step-summary-card">
                      <div className="step-summary-head">
                        <span className="mono-chip">
                          {overviewMode.previousRevision > 0
                            ? `Changes in Rev ${overviewMode.previousRevision} -> Rev ${rev.revision}`
                            : `Changes in Rev ${rev.revision}`}
                        </span>
                      </div>
                      <MarkdownText text={overviewMode.stepSummaryMD} />
                    </div>
                  ) : null}
                </>
              ) : (
                <>
                  {rev.guidance_from_revision &&
                  rev.guidance_from_revision > 0 &&
                  rev.guidance_from_revision !== rev.revision ? (
                    <div className="historical-summary-notice">
                      <span>
                        Summary and diagram carried forward from Rev {rev.guidance_from_revision}.
                        {rev.tests.length === 0 ? " No test results recorded for this head." : ""}
                      </span>
                    </div>
                  ) : null}
                  {rev.summary_md ? (
                    <MarkdownText text={rev.summary_md} />
                  ) : (
                    <p className="muted-copy">No summary attached to this revision yet.</p>
                  )}
                </>
              )}

              {rev.tests.length > 0 ? (
                <div className="tests-wrap">
                  <table className="tests-table">
                    <thead>
                      <tr>
                        <th>Check</th>
                        <th>Scope</th>
                        <th>Result</th>
                        <th>Summary</th>
                      </tr>
                    </thead>
                    <tbody>
                      {rev.tests.map((t, idx) => (
                        <tr key={`${t.command}-${idx}`}>
                          <td className="mono-cell">{t.command}</td>
                          <td>{t.scope || "-"}</td>
                          <td>
                            <span
                              className={
                                t.passed
                                  ? "test-result test-result--pass"
                                  : "test-result test-result--fail"
                              }
                            >
                              {t.passed ? "Pass" : "Fail"}
                            </span>
                          </td>
                          <td>{t.summary || "-"}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : null}

              {overviewMode.kind === "base_latest" &&
              ((rev.diagram && rev.diagram.nodes.length > 0) ||
                rev.diagram_mermaid?.trim()) ? (
                <div className="diagram-wrap">
                  <ReviewDiagram
                    key={`${reviewID}-${rev.revision}`}
                    diagram={rev.diagram}
                    mermaidFallback={rev.diagram_mermaid}
                    allFiles={detail.files}
                    whyNotes={detail.why_notes}
                    symbolIndex={symbolIndex}
                    theme={theme}
                    onJumpToFile={jumpToFile}
                  />
                </div>
              ) : null}

              {!compareMode && generalThreads.length > 0
                ? (() => {
                    const effectiveGeneralFolded =
                      generalCommentsFolded ??
                      shouldFoldCommentSectionByDefault(generalThreads);
                    return (
                      <CommentSection
                        title="General comments"
                        threads={generalThreads}
                        folded={effectiveGeneralFolded}
                        onToggle={() =>
                          setGeneralCommentsFolded(!effectiveGeneralFolded)
                        }
                      >
                        <div className="general-threads">
                          {generalThreads.map((thread) => (
                            <CommentThreadCard
                              key={`${rev.revision}-${thread.root.id}`}
                              thread={thread}
                              currentRevision={rev.revision}
                              allFiles={detail.files}
                              symbolIndex={symbolIndex}
                              theme={theme}
                              agentReplying={
                                agentStatus === "replying" &&
                                replyingCommentID === thread.root.id
                              }
                              onReply={handleReply}
                              onToggleStatus={handleToggleCommentStatus}
                              onJumpToFile={jumpToFile}
                            />
                          ))}
                        </div>
                      </CommentSection>
                    );
                  })()
                : null}

              {!compareMode && generalComposerOpen ? (
                <CommentComposer
                  label="General review comment"
                  submitting={submittingComment}
                  error={commentError}
                  onSubmit={handleSubmitGeneralComment}
                  onCancel={() => {
                    setGeneralComposerOpen(false);
                    setCommentError(null);
                  }}
                />
              ) : null}
            </div>
          </section>
        ) : null}

        {/* VS Code-style file tabs + active file toolbar */}
        <div className="editor-tabs-bar">
          <div className="editor-tabs-strip" role="tablist" aria-label="Review files">
            {availableFiles.map((file) => {
              const isSelected = activeFile?.path === file.path;
              const baseName = file.path.includes("/")
                ? file.path.slice(file.path.lastIndexOf("/") + 1)
                : file.path;
              return (
                <button
                  key={file.path}
                  type="button"
                  role="tab"
                  aria-selected={isSelected}
                  className={isSelected ? "editor-tab editor-tab--active" : "editor-tab"}
                  title={file.path}
                  onClick={() => setActiveFilePath(file.path)}
                >
                  <span className={`tree-letter tree-letter--${file.changeType}`}>
                    {CHANGE_LETTER[file.changeType] ?? "M"}
                  </span>
                  <span className="editor-tab-name">{baseName}</span>
                  {file.fileRecord?.viewed ? (
                    <Check size={11} className="editor-tab-viewed" />
                  ) : null}
                </button>
              );
            })}
          </div>

          {activeFile ? (
            <div className="editor-tabs-actions">
              {effectiveCodeMode === "diff" ? (
                <>
                  <div className="segmented" role="group" aria-label="Diff split mode">
                    <button
                      type="button"
                      className={diffSplit ? "segmented-item active" : "segmented-item"}
                      onClick={() => setDiffSplit(true)}
                    >
                      Split
                    </button>
                    <button
                      type="button"
                      className={!diffSplit ? "segmented-item active" : "segmented-item"}
                      onClick={() => setDiffSplit(false)}
                    >
                      Inline
                    </button>
                  </div>
                  <div className="segmented" role="group" aria-label="Diff unchanged context">
                    <button
                      type="button"
                      className={!diffShowFull ? "segmented-item active" : "segmented-item"}
                      onClick={() => setDiffShowFull(false)}
                    >
                      Hunks
                    </button>
                    <button
                      type="button"
                      className={diffShowFull ? "segmented-item active" : "segmented-item"}
                      onClick={() => setDiffShowFull(true)}
                    >
                      Full
                    </button>
                  </div>
                </>
              ) : activeWalkthrough.items.length > 0 ? (
                <div className="hunk-stepper">
                  <button
                    type="button"
                    className="icon-btn"
                    title="Previous change (p)"
                    aria-label="Previous change"
                    onClick={() => stepActiveItem(-1)}
                  >
                    <ChevronLeft size={14} />
                  </button>
                  <span className="hunk-stepper-label mono">
                    {activeItemIndex >= 0 ? activeItemIndex + 1 : 1}/
                    {activeWalkthrough.items.length}
                  </span>
                  <button
                    type="button"
                    className="icon-btn"
                    title="Next change (n)"
                    aria-label="Next change"
                    onClick={() => stepActiveItem(1)}
                  >
                    <ChevronRight size={14} />
                  </button>
                </div>
              ) : null}

              {activeFile.fileRecord &&
              activeFile.changeType !== "context" &&
              !compareMode ? (
                <button
                  type="button"
                  className={
                    activeFile.fileRecord.viewed
                      ? "viewed-btn viewed-btn--on"
                      : "viewed-btn"
                  }
                  disabled={viewedBusy}
                  onClick={() =>
                    void handleToggleViewed(
                      activeFile.fileRecord!.id,
                      !activeFile.fileRecord!.viewed,
                    )
                  }
                >
                  <Check size={13} />
                  <span>Viewed</span>
                </button>
              ) : null}

              {!activeFile.isUnchangedInCompare && !activeFile.omittedReason ? (
                <button
                  type="button"
                  className={!railCollapsed ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
                  onClick={toggleRailCollapsed}
                  aria-expanded={!railCollapsed}
                  aria-label={railCollapsed ? "Show walkthrough panel" : "Hide walkthrough panel"}
                  title={railCollapsed ? "Show walkthrough panel (])" : "Hide walkthrough panel (])"}
                >
                  {railCollapsed ? <PanelRightOpen size={13} /> : <PanelRightClose size={13} />}
                  <span>Walkthrough ({activeWalkthrough.items.length})</span>
                </button>
              ) : null}
            </div>
          ) : null}
        </div>

        {/* Active file breadcrumb strip */}
        {activeFile ? (
          <div className="editor-file-subbar">
            <span className="editor-file-fullpath mono">
              {activeFile.changeType === "renamed" &&
              activeFile.oldPath &&
              activeFile.oldPath !== activeFile.path
                ? `${activeFile.oldPath} -> ${activeFile.path}`
                : activeFile.path}
            </span>
            <span className="editor-file-meta">
              {activeFile.changeType !== "context" && !activeFile.isUnchangedInCompare ? (
                <span className="file-diffstat">
                  <span className="stat-add">+{activeFile.addedLines}</span>
                  <span className="stat-del">-{activeFile.deletedLines}</span>
                </span>
              ) : null}
              {preferredCodeMode !== effectiveCodeMode ? (
                <span className="mono-chip">
                  Showing {effectiveCodeMode} (other side empty)
                </span>
              ) : null}
            </span>
          </div>
        ) : null}

        {/* Option C Code + Active Dashed Connector + Structured Walkthrough Rail */}
        {!activeFile ? (
          <div className="empty-state">No files in this review revision.</div>
        ) : activeFile.isUnchangedInCompare ? (
          <div className="empty-state">No changes in {activeFile.path} between the compared revisions.</div>
        ) : activeFile.omittedReason ? (
          <div className="empty-state">
            File content omitted ({activeFile.omittedReason}).
          </div>
        ) : (
          <div
            ref={stageRef}
            className={[
              "option-c-stage",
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
                filePath={activeFile.path}
                language={activeFile.language}
                beforeContent={activeFile.beforeContent}
                afterContent={activeFile.afterContent}
                codeMode={effectiveCodeMode}
                diffSplit={diffSplit}
                diffShowFull={diffShowFull}
                showMinimap={showMinimap}
                theme={theme}
                items={activeWalkthrough.items}
                activeItemId={activeItemId}
                peekActiveDiff={peekActiveDiff}
                compareMode={compareMode}
                onSelectItem={selectWalkthroughItem}
                onAskRange={(r) => {
                  setCommentError(null);
                  setRailCollapsed(false);
                  setActiveDraft({
                    filePath: activeFile.path,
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
                    scopeKey={reviewID}
                    filePath={activeFile.path}
                    revision={rev.revision}
                    codeMode={effectiveCodeMode}
                    items={activeWalkthrough.items}
                    fileWhyNotes={activeWalkthrough.fileWhyNotes}
                    topThreads={activeWalkthrough.topThreads}
                    activeItemId={activeItemId}
                    peekActiveDiff={peekActiveDiff}
                    compareMode={compareMode}
                    allFiles={detail.files}
                    symbolIndex={symbolIndex}
                    theme={theme}
                    replyingCommentID={agentStatus === "replying" ? replyingCommentID : 0}
                    activeDraft={activeDraft}
                    submittingComment={submittingComment}
                    commentError={commentError}
                    onSelectItem={selectWalkthroughItem}
                    onTogglePeekDiff={() => setPeekActiveDiff((v) => !v)}
                    onSubmitAnchoredQuestion={handleSubmitAnchoredQuestion}
                    onCancelDraft={() => {
                      setActiveDraft(null);
                      setCommentError(null);
                    }}
                    onSubmitDraft={handleSubmitDraftComment}
                    onReply={handleReply}
                    onToggleCommentStatus={handleToggleCommentStatus}
                    onToggleCommentsStatus={handleToggleCommentsStatus}
                    onJumpToFile={jumpToFile}
                    activeCardRef={(el) => {
                      activeCardElRef.current = el;
                    }}
                    onHide={() => setRailCollapsed(true)}
                    hideTitle="Hide walkthrough panel (])"
                  />
                </div>
              </>
            ) : null}
          </div>
        )}
      </div>

      {learnModalOpen ? (
        <LearnPRModal
          reviewID={review.id}
          reviewTitle={review.title}
          project={review.project}
          onClose={() => setLearnModalOpen(false)}
          onCreated={(tutorialID) => {
            setLearnModalOpen(false);
            onOpenTutorial(tutorialID);
          }}
        />
      ) : null}
    </AppShell>
  );
}
