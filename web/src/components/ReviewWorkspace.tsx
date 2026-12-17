import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  FileText,
  Folder,
  GitBranch,
  GraduationCap,
  Loader2,
  MessageSquarePlus,
  Play,
  RefreshCw,
  RotateCw,
  Square,
  Trash2,
  X,
} from "lucide-react";
import {
  ApiError,
  askReviewFinding,
  cancelReviewAudit,
  createComment,
  deleteReview,
  getReview,
  retryReviewAuditRun,
  setFileViewed,
  setReviewFindingDecision,
  startReviewAudit,
  submitReviewFixPlan,
  syncReviewBranch,
  updateCommentStatus,
  updateReviewStatus,
} from "../api";
import {
  groupFindingsByDuplicate,
  type DiffLayoutMode,
  type GroupedFinding,
} from "../lib/diffViewUtils";
import type { UITheme } from "../lib/highlight";
import {
  buildCrossFileSymbolIndex,
  canApproveReviewRevision,
  canSyncReviewBranch,
  countCommentsByFile,
  createReconnectRefreshTracker,
  findNewerReadyRevision,
  groupFilesByFolder,
  orderReviewFiles,
  pairInterRevisionFiles,
  resolveOverviewDisplayMode,
  shouldFoldCommentSectionByDefault,
} from "../lib/reviewUtils";
import { isReviewTutorialEligible } from "../lib/tutorialUtils";
import { canInteractWithFixQueue } from "../lib/uiHelpers";
import type {
  AgentPresenceStatus,
  Review,
  ReviewAuditDetail,
  ReviewAuditMode,
  ReviewAuditRun,
  ReviewCommentThread,
  ReviewDetailResponse,
  ReviewFindingHumanDecision,
  ReviewStreamEvent,
} from "../types";
import { AppShell } from "./AppShell";
import { CommentComposer } from "./CommentComposer";
import { CommentSection } from "./CommentSection";
import { CommentThreadCard } from "./CommentThreadCard";
import { FixQueueBar } from "./FixQueueBar";
import {
  GitHubDiffView,
  type DiffFileItem,
  type DiffFocusTarget,
} from "./GitHubDiffView";
import { InlineFindingCard } from "./InlineFindingCard";
import { LearnPRModal } from "./LearnPRModal";
import { MarkdownText } from "./MarkdownText";
import { ReviewDiagram } from "./ReviewDiagram";
import {
  btnDangerSm,
  btnEmeraldSm,
  btnGhostSm,
  btnPrimarySm,
  btnSecondarySm,
  formatCategoryLabel,
  inputCls,
  isSafeHttpURL,
  reviewerTone,
  segmentedItem,
  segmentedWrap,
  selectCls,
  tonePill,
  type SemanticTone,
} from "./ui";

interface ReviewWorkspaceProps {
  reviewID: string;
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  onOpenTutorial: (id: string) => void;
}

const DIFF_LAYOUT_STORAGE_KEY = "krakozhia.review.diffLayout";

function readInitialDiffLayout(): DiffLayoutMode {
  try {
    const saved = localStorage.getItem(DIFF_LAYOUT_STORAGE_KEY);
    if (saved === "unified" || saved === "split") {
      return saved;
    }
  } catch {
    // Ignore storage errors.
  }
  return "unified";
}

const STATUS_META: Record<Review["status"], { label: string; tone: SemanticTone }> = {
  draft: { label: "Draft", tone: "neutral" },
  open: { label: "Open", tone: "sky" },
  changes_requested: { label: "Changes requested", tone: "amber" },
  approved: { label: "Approved", tone: "emerald" },
  archived: { label: "Archived", tone: "neutral" },
};

const CHANGE_LETTER: Record<string, { letter: string; cls: string }> = {
  added: { letter: "A", cls: "text-[var(--accent-emerald-text)]" },
  modified: { letter: "M", cls: "text-[var(--accent-amber-text)]" },
  deleted: { letter: "D", cls: "text-[var(--accent-rose-text)]" },
  renamed: { letter: "R", cls: "text-[var(--accent-sky-text)]" },
  context: { letter: "C", cls: "text-[var(--text-muted)]" },
};

function auditStatusTone(status: string): SemanticTone {
  switch (status) {
    case "queued":
    case "reviewing":
    case "rebuttal_running":
      return "sky";
    case "awaiting_triage":
    case "awaiting_human":
    case "fixes_approved":
      return "amber";
    case "completed":
      return "emerald";
    case "failed":
      return "rose";
    default:
      return "neutral";
  }
}

function auditStatusLabel(status: string): string {
  switch (status) {
    case "queued":
      return "Queued";
    case "reviewing":
      return "Reviewing";
    case "rebuttal_running":
      return "Rebuttal running";
    case "awaiting_triage":
      return "Awaiting triage";
    case "awaiting_human":
      return "Ready for decision";
    case "fixes_approved":
      return "Applying fixes";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
    default:
      return status;
  }
}

function runStatusIcon(run: ReviewAuditRun) {
  if (run.status === "queued" || run.status === "running") {
    return <Loader2 size={11} className="animate-spin" />;
  }
  if (run.status === "completed") {
    return <CheckCircle2 size={11} />;
  }
  if (run.status === "failed") {
    return <AlertTriangle size={11} />;
  }
  return <Bot size={11} />;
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
  const [compareLoading, setCompareLoading] = useState(false);
  const [compareError, setCompareError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [diffLayout, setDiffLayout] = useState<DiffLayoutMode>(() =>
    readInitialDiffLayout(),
  );
  const [diffShowFull, setDiffShowFull] = useState(false);
  const [onlyFilesWithFindings, setOnlyFilesWithFindings] = useState(false);
  const [categoryFilter, setCategoryFilter] = useState<string>("all");
  const [overviewOpen, setOverviewOpen] = useState(false);
  const [dismissedOpen, setDismissedOpen] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const [auditBusyAction, setAuditBusyAction] = useState<string | null>(null);
  const [auditError, setAuditError] = useState<string | null>(null);
  const [decisionBusyIDs, setDecisionBusyIDs] = useState<Set<number>>(() => new Set());

  const [fileQuery, setFileQuery] = useState("");
  const [activeFilePath, setActiveFilePath] = useState<string>("");
  const [focusedTarget, setFocusedTarget] = useState<DiffFocusTarget | null>(null);

  const [generalComposerOpen, setGeneralComposerOpen] = useState(false);
  const [submittingComment, setSubmittingComment] = useState(false);
  const [commentError, setCommentError] = useState<string | null>(null);
  const [statusBusy, setStatusBusy] = useState(false);
  const [viewedBusy, setViewedBusy] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [syncNotice, setSyncNotice] = useState<string | null>(null);
  const [agentStatus, setAgentStatus] = useState<AgentPresenceStatus>("offline");
  const [agentPresenceKnown, setAgentPresenceKnown] = useState(false);
  const [replyingCommentID, setReplyingCommentID] = useState(0);
  const [pendingNewRevision, setPendingNewRevision] = useState<number | null>(null);
  const [generalCommentsFolded, setGeneralCommentsFolded] = useState<boolean | null>(null);

  const fileSearchRef = useRef<HTMLInputElement>(null);
  const detailReqSeqRef = useRef(0);
  const explicitLoadSeqRef = useRef(0);
  const loadingRevisionRef = useRef(false);
  const decisionInFlightRef = useRef(false);
  const syncSeqRef = useRef(0);
  const syncingRef = useRef(false);
  const focusSeqRef = useRef(0);
  const detailRef = useRef<ReviewDetailResponse | null>(null);
  detailRef.current = detail;
  const activeAuditRef = useRef<ReviewAuditDetail | null>(null);
  const findingsByFileRef = useRef<Map<string, GroupedFinding[]>>(new Map());

  const updateDiffLayout = useCallback((mode: DiffLayoutMode) => {
    setDiffLayout(mode);
    try {
      localStorage.setItem(DIFF_LAYOUT_STORAGE_KEY, mode);
    } catch {
      // Ignore storage errors.
    }
  }, []);

  const loadDetail = useCallback(
    async (rev: number) => {
      const loadSeq = ++explicitLoadSeqRef.current;
      const reqSeq = ++detailReqSeqRef.current;
      loadingRevisionRef.current = true;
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
        if (loadSeq === explicitLoadSeqRef.current) {
          loadingRevisionRef.current = false;
          setLoading(false);
        }
      }
    },
    [reviewID],
  );

  const silentRefresh = useCallback(async (): Promise<ReviewDetailResponse | null> => {
    const current = detailRef.current;
    if (!current || loadingRevisionRef.current) {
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
    setCompareLoading(false);
    setCompareError(null);
    setGeneralComposerOpen(false);
    setGeneralCommentsFolded(null);
    setAgentStatus("offline");
    setAgentPresenceKnown(false);
    setReplyingCommentID(0);
    setPendingNewRevision(null);
    setAuditError(null);
    setCategoryFilter("all");
    setOnlyFilesWithFindings(false);
    setFocusedTarget(null);
    setConfirmDelete(false);
    syncSeqRef.current += 1;
    syncingRef.current = false;
    setSyncing(false);
    setSyncNotice(null);
    setActiveFilePath("");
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
        setAgentPresenceKnown(true);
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
    source.addEventListener("audit.updated", handleRefresh);
    source.addEventListener("agent_review.ready_for_triage", handleRefresh);
    source.addEventListener("findings.fix_approved", handleRefresh);
    source.addEventListener("review.deleted", handleDeleted);
    source.onopen = () => {
      if (!reconnect.onOpen() || syncingRef.current) {
        return;
      }
      if (!detailRef.current) {
        void loadDetail(0);
      } else {
        void silentRefresh();
      }
    };
    source.onerror = () => {
      reconnect.onError();
      setAgentPresenceKnown(false);
      setAgentStatus("offline");
      setReplyingCommentID(0);
    };

    return () => {
      source.close();
    };
  }, [reviewID, loadDetail, silentRefresh]);

  const currentRevisionNum = detail?.revision.revision ?? 0;
  const activeAudit = detail?.latest_audit ?? null;
  activeAuditRef.current = activeAudit;
  const activeAuditID = activeAudit?.audit.id ?? "";

  useEffect(() => {
    setCategoryFilter("all");
    setOnlyFilesWithFindings(false);
  }, [currentRevisionNum, activeAuditID]);

  useEffect(() => {
    if (compareRevision <= 0 || currentRevisionNum <= 0 || compareRevision >= currentRevisionNum) {
      setCompareDetail(null);
      setCompareLoading(false);
      setCompareError(null);
      return;
    }
    let cancelled = false;
    setCompareDetail(null);
    setCompareError(null);
    setCompareLoading(true);
    getReview(reviewID, compareRevision)
      .then((base) => {
        if (!cancelled) {
          setCompareDetail(base);
          setCompareError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setCompareDetail(null);
          setCompareError(
            err instanceof Error ? err.message : `Failed to load Revision ${compareRevision}`,
          );
        }
      })
      .finally(() => {
        if (!cancelled) {
          setCompareLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [reviewID, compareRevision, currentRevisionNum]);

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (document.querySelector('[aria-modal="true"]')) {
        return;
      }
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName;
      const editing =
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        Boolean(target?.isContentEditable);
      if (!editing && e.key === "/" && !e.metaKey && !e.ctrlKey) {
        e.preventDefault();
        fileSearchRef.current?.focus();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const compareMode = Boolean(
    detail && compareRevision > 0 && compareRevision < detail.revision.revision,
  );
  const compareReady = Boolean(
    compareMode && compareDetail && compareDetail.revision.revision === compareRevision,
  );

  const runsByReviewer = useMemo(() => {
    const map = new Map<string, ReviewAuditRun>();
    for (const r of activeAudit?.runs ?? []) {
      map.set(r.reviewer, r);
    }
    return map;
  }, [activeAudit]);

  const groupedFindings = useMemo(
    () => groupFindingsByDuplicate(activeAudit?.findings ?? []),
    [activeAudit],
  );

  const availableCategories = useMemo(() => {
    const set = new Set<string>();
    for (const g of groupedFindings) {
      set.add(g.primary.category);
    }
    return Array.from(set).sort();
  }, [groupedFindings]);

  const effectiveCategoryFilter =
    categoryFilter === "all" || availableCategories.includes(categoryFilter)
      ? categoryFilter
      : "all";

  const filteredGroupedFindings = useMemo(() => {
    if (effectiveCategoryFilter === "all") {
      return groupedFindings;
    }
    return groupedFindings.filter((g) => g.primary.category === effectiveCategoryFilter);
  }, [groupedFindings, effectiveCategoryFilter]);

  const orderedFiles = useMemo(() => {
    if (!detail) {
      return [];
    }
    const ordered = orderReviewFiles(detail.files, detail.revision.reading_order);
    return [...ordered.changedFiles, ...ordered.contextFiles];
  }, [detail]);

  const diffFileItems = useMemo<DiffFileItem[]>(() => {
    if (!detail) {
      return [];
    }
    if (compareMode) {
      if (!compareReady || !compareDetail) {
        return [];
      }
      const paired = pairInterRevisionFiles(compareDetail.files, detail.files);
      return paired.map((p) => ({
        path: p.path,
        oldPath: p.oldPath,
        changeType: p.changeType,
        addedLines: p.addedLines,
        deletedLines: p.deletedLines,
        beforeContent: p.beforeContent,
        afterContent: p.afterContent,
        omittedReason: p.omittedReason,
        fileRecord: p.headFile,
        isUnchangedInCompare: p.isUnchangedBetweenRevisions,
      }));
    }
    return orderedFiles.map((f) => ({
      path: f.path,
      oldPath: f.old_path,
      changeType: f.change_type,
      addedLines: f.added_lines,
      deletedLines: f.deleted_lines,
      beforeContent: f.before_content ?? "",
      afterContent: f.after_content ?? "",
      omittedReason: f.omitted_reason,
      fileRecord: f,
      isUnchangedInCompare: false,
    }));
  }, [detail, compareMode, compareReady, compareDetail, orderedFiles]);

  const diffFilePathSet = useMemo(
    () => new Set(diffFileItems.map((item) => item.path)),
    [diffFileItems],
  );

  const {
    findingsByFile,
    generalFindings,
    dismissedFindings,
    confirmedCount,
    dismissedCount,
    queuedFindingIDs,
    unconfirmedQueuedCount,
    fixedCount,
  } = useMemo(() => {
    const byFile = new Map<string, GroupedFinding[]>();
    const general: GroupedFinding[] = [];
    const dismissed: GroupedFinding[] = [];
    let confirmed = 0;
    let dismissedTotal = 0;
    let fixed = 0;
    const queued: number[] = [];
    let confirmNotQueued = 0;

    for (const g of groupedFindings) {
      const f = g.primary;
      if (f.triage_status === "confirmed") {
        confirmed += 1;
        if (f.human_decision !== "approved" && !(f.fixed_in_revision && f.fixed_in_revision > 0)) {
          confirmNotQueued += 1;
        }
      } else if (f.triage_status === "dismissed") {
        dismissedTotal += 1;
      }
      if (f.fixed_in_revision && f.fixed_in_revision > 0) {
        fixed += 1;
      } else if (f.human_decision === "approved") {
        queued.push(f.id);
      }
    }

    for (const g of filteredGroupedFindings) {
      const f = g.primary;
      const isDismissed = f.triage_status === "dismissed" && f.human_decision !== "approved";
      if (isDismissed) {
        dismissed.push(g);
        continue;
      }
      if (f.file_path && diffFilePathSet.has(f.file_path)) {
        const list = byFile.get(f.file_path) ?? [];
        list.push(g);
        byFile.set(f.file_path, list);
      } else {
        general.push(g);
      }
    }

    return {
      findingsByFile: byFile,
      generalFindings: general,
      dismissedFindings: dismissed,
      confirmedCount: confirmed,
      dismissedCount: dismissedTotal,
      queuedFindingIDs: queued,
      unconfirmedQueuedCount: confirmNotQueued,
      fixedCount: fixed,
    };
  }, [groupedFindings, filteredGroupedFindings, diffFilePathSet]);

  findingsByFileRef.current = findingsByFile;

  const visibleDiffFiles = useMemo(() => {
    const q = fileQuery.trim().toLowerCase();
    return diffFileItems.filter((f) => {
      if (q && !f.path.toLowerCase().includes(q)) {
        return false;
      }
      if (!compareMode && onlyFilesWithFindings && (findingsByFile.get(f.path)?.length ?? 0) === 0) {
        return false;
      }
      return true;
    });
  }, [diffFileItems, fileQuery, compareMode, onlyFilesWithFindings, findingsByFile]);

  const fileFolderGroups = useMemo(
    () => groupFilesByFolder(visibleDiffFiles),
    [visibleDiffFiles],
  );

  const symbolIndex = useMemo(
    () => buildCrossFileSymbolIndex(detail?.files ?? []),
    [detail?.files],
  );

  const { threadsByFile, generalThreads } = useMemo(() => {
    const map = new Map<string, ReviewCommentThread[]>();
    const gen: ReviewCommentThread[] = [];
    for (const t of detail?.comments ?? []) {
      if (t.root.side === "general" || !t.root.file_path) {
        gen.push(t);
      } else {
        const list = map.get(t.root.file_path) ?? [];
        list.push(t);
        map.set(t.root.file_path, list);
      }
    }
    return { threadsByFile: map, generalThreads: gen };
  }, [detail?.comments]);

  const openCommentsByFile = useMemo(
    () => countCommentsByFile(detail?.comments ?? []),
    [detail?.comments],
  );

  const openGeneralCount = useMemo(
    () => generalThreads.filter((t) => t.root.status === "open").length,
    [generalThreads],
  );

  const addressedGeneralCount = useMemo(
    () => generalThreads.filter((t) => t.root.status === "addressed").length,
    [generalThreads],
  );

  const viewedStats = useMemo(() => {
    const changed = (detail?.files ?? []).filter((f) => f.change_type !== "context");
    const viewed = changed.filter((f) => f.viewed).length;
    return { viewed, total: changed.length };
  }, [detail?.files]);

  const totalOpenComments = useMemo(
    () => (detail?.comments ?? []).filter((t) => t.root.status === "open").length,
    [detail?.comments],
  );

  const canInteractFixQueue =
    !statusBusy &&
    canInteractWithFixQueue(
      activeAudit?.audit.status,
      agentStatus,
      groupedFindings.length,
      agentPresenceKnown,
    );
  const fixQueueBusy = auditBusyAction !== null || decisionBusyIDs.size > 0 || statusBusy;
  const canMutateDecision = Boolean(activeAudit && !compareMode && canInteractFixQueue);

  const auditIsRunning = Boolean(
    activeAudit &&
      (activeAudit.audit.status === "queued" ||
        activeAudit.audit.status === "reviewing" ||
        activeAudit.audit.status === "rebuttal_running"),
  );

  const overviewDisplay = useMemo(
    () =>
      detail
        ? resolveOverviewDisplayMode({
            revisions: detail.revisions,
            currentRevision: detail.revision.revision,
            compareRevision,
            fallbackLatestRevision: detail.review.current_revision,
            currentStepSummaryMD: detail.revision.step_summary_md,
          })
        : null,
    [detail, compareRevision],
  );

  const jumpToLocation = useCallback(
    (filePath: string, side?: "before" | "after" | "general", line?: number) => {
      setFileQuery((prev) => {
        const q = prev.trim().toLowerCase();
        return q && !filePath.toLowerCase().includes(q) ? "" : prev;
      });
      if ((findingsByFileRef.current.get(filePath)?.length ?? 0) === 0) {
        setOnlyFilesWithFindings(false);
      }
      setActiveFilePath(filePath);
      focusSeqRef.current += 1;
      setFocusedTarget({
        filePath,
        side,
        line,
        seq: focusSeqRef.current,
      });
    },
    [],
  );

  const applyAuditDetailUpdate = useCallback(
    (updated: ReviewAuditDetail & { workflow_url?: string }) => {
      detailReqSeqRef.current += 1;
      setDetail((prev) => {
        if (
          !prev ||
          prev.review.id !== updated.audit.review_id ||
          prev.revision.revision !== updated.audit.revision
        ) {
          return prev;
        }
        return {
          ...prev,
          latest_audit: updated,
          audit_workflow_url: updated.workflow_url ?? prev.audit_workflow_url,
        };
      });
    },
    [],
  );

  async function handleStartAudit(mode: ReviewAuditMode, baseRev?: number) {
    if (!detail) {
      return;
    }
    setAuditBusyAction(`start:${mode}`);
    setAuditError(null);
    try {
      const updated = await startReviewAudit(reviewID, {
        revision: detail.revision.revision,
        mode,
        base_revision: baseRev,
      });
      applyAuditDetailUpdate(updated);
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to start audit");
    } finally {
      setAuditBusyAction(null);
    }
  }

  async function handleCancelAudit() {
    if (!activeAudit) {
      return;
    }
    setAuditBusyAction("cancel");
    setAuditError(null);
    try {
      const updated = await cancelReviewAudit(reviewID, activeAudit.audit.id);
      applyAuditDetailUpdate(updated);
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to cancel audit");
    } finally {
      setAuditBusyAction(null);
    }
  }

  async function handleRetryRun(reviewer: string) {
    if (!activeAudit) {
      return;
    }
    setAuditBusyAction(`retry:${reviewer}`);
    setAuditError(null);
    try {
      const updated = await retryReviewAuditRun(reviewID, activeAudit.audit.id, reviewer);
      applyAuditDetailUpdate(updated);
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : `Failed to retry ${reviewer}`);
    } finally {
      setAuditBusyAction(null);
    }
  }

  const handleAskFinding = useCallback(
    async (findingID: number, bodyMD: string) => {
      const currentAudit = activeAuditRef.current;
      if (!currentAudit) {
        return;
      }
      setAuditError(null);
      const updated = await askReviewFinding(reviewID, currentAudit.audit.id, findingID, bodyMD);
      applyAuditDetailUpdate(updated);
    },
    [reviewID, applyAuditDetailUpdate],
  );

  const handleSetDecision = useCallback(
    async (findingID: number, decision: ReviewFindingHumanDecision) => {
      const currentAudit = activeAuditRef.current;
      if (!currentAudit || decisionInFlightRef.current) {
        return;
      }
      decisionInFlightRef.current = true;
      setDecisionBusyIDs((prev) => new Set(prev).add(findingID));
      setAuditError(null);
      try {
        const updated = await setReviewFindingDecision(
          reviewID,
          currentAudit.audit.id,
          findingID,
          decision,
        );
        applyAuditDetailUpdate(updated);
      } catch (err) {
        setAuditError(err instanceof Error ? err.message : "Failed to update fix queue");
      } finally {
        decisionInFlightRef.current = false;
        setDecisionBusyIDs((prev) => {
          const next = new Set(prev);
          next.delete(findingID);
          return next;
        });
      }
    },
    [reviewID, applyAuditDetailUpdate],
  );

  async function handleQueueAllConfirmed() {
    if (!activeAudit || decisionInFlightRef.current || auditBusyAction !== null) {
      return;
    }
    const targets = groupedFindings
      .map((g) => g.primary)
      .filter(
        (f) =>
          f.triage_status === "confirmed" &&
          f.human_decision !== "approved" &&
          !(f.fixed_in_revision && f.fixed_in_revision > 0),
      );
    if (targets.length === 0) {
      return;
    }
    decisionInFlightRef.current = true;
    setAuditBusyAction("queue-confirmed");
    setAuditError(null);
    let last: ReviewAuditDetail | null = null;
    try {
      for (const f of targets) {
        last = await setReviewFindingDecision(reviewID, activeAudit.audit.id, f.id, "approved");
      }
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to queue confirmed findings");
    } finally {
      if (last) {
        applyAuditDetailUpdate(last);
      }
      decisionInFlightRef.current = false;
      setAuditBusyAction(null);
    }
  }

  async function handleSubmitFixQueue(approveQueued: boolean) {
    if (!activeAudit || statusBusy || auditBusyAction !== null || decisionBusyIDs.size > 0) {
      return;
    }
    setAuditBusyAction("fix-plan");
    setAuditError(null);
    try {
      const updated = await submitReviewFixPlan(
        reviewID,
        activeAudit.audit.id,
        approveQueued ? queuedFindingIDs : [],
      );
      applyAuditDetailUpdate(updated);
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to submit fix queue");
    } finally {
      setAuditBusyAction(null);
    }
  }

  const handleSubmitLineComment = useCallback(
    async (
      filePath: string,
      side: "before" | "after",
      startLine: number,
      endLine: number,
      body: string,
    ) => {
      const current = detailRef.current;
      if (!current) {
        return;
      }
      await createComment(reviewID, {
        revision: current.revision.revision,
        file_path: filePath,
        side,
        start_line: startLine,
        end_line: endLine,
        body,
      });
      await silentRefresh();
    },
    [reviewID, silentRefresh],
  );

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
      await silentRefresh();
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  const handleReply = useCallback(
    async (parentID: number, body: string) => {
      const current = detailRef.current;
      if (!current) {
        return;
      }
      await createComment(reviewID, {
        revision: current.revision.revision,
        parent_id: parentID,
        body,
      });
      await silentRefresh();
    },
    [reviewID, silentRefresh],
  );

  const handleToggleCommentStatus = useCallback(
    async (commentID: number, nextStatus: "resolved" | "open") => {
      await updateCommentStatus(reviewID, commentID, nextStatus);
      await silentRefresh();
    },
    [reviewID, silentRefresh],
  );

  const handleToggleViewed = useCallback(
    async (fileID: number, viewed: boolean) => {
      setViewedBusy(true);
      setError(null);
      try {
        await setFileViewed(reviewID, fileID, viewed);
        setDetail((prev) =>
          prev
            ? {
                ...prev,
                files: prev.files.map((f) => (f.id === fileID ? { ...f, viewed } : f)),
              }
            : prev,
        );
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to update viewed state");
        throw err;
      } finally {
        setViewedBusy(false);
      }
    },
    [reviewID],
  );

  async function handleStatusChange(nextStatus: "open" | "approved" | "archived") {
    if (!detail || statusBusy) {
      return;
    }
    const targetRev = detail.revision.revision;
    setStatusBusy(true);
    setError(null);
    try {
      const updated = await updateReviewStatus(
        reviewID,
        nextStatus,
        nextStatus === "approved" ? targetRev : undefined,
      );
      detailReqSeqRef.current += 1;
      setDetail((prev) => (prev ? { ...prev, review: updated } : prev));
      await silentRefresh();
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        await silentRefresh();
      }
      setError(
        err instanceof ApiError ? err.message : "Failed to update review status",
      );
    } finally {
      setStatusBusy(false);
    }
  }

  async function handleSyncBranch() {
    if (!detail || syncingRef.current) {
      return;
    }
    syncingRef.current = true;
    const seq = ++syncSeqRef.current;
    setSyncing(true);
    setSyncNotice(null);
    setError(null);
    try {
      const res = await syncReviewBranch(reviewID);
      if (seq !== syncSeqRef.current) {
        return;
      }
      if (res.synced && res.revision > detail.revision.revision) {
        setCompareRevision(0);
        setSyncNotice(res.message || `Synced Revision ${res.revision}.`);
        await loadDetail(res.revision);
      } else {
        setSyncNotice(res.message || "Branch is already up to date.");
      }
    } catch (err) {
      if (seq === syncSeqRef.current) {
        setError(err instanceof Error ? err.message : "Sync failed");
      }
    } finally {
      if (seq === syncSeqRef.current) {
        syncingRef.current = false;
        setSyncing(false);
      }
    }
  }

  async function handleDeleteReview() {
    setStatusBusy(true);
    setError(null);
    try {
      await deleteReview(reviewID);
      onNavigate("/reviews");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete review");
      setStatusBusy(false);
      setConfirmDelete(false);
    }
  }

  const sidebarContent = detail ? (
    <div className="space-y-3">
      <div className="space-y-2">
        <input
          ref={fileSearchRef}
          type="search"
          className={`${inputCls} w-full`}
          placeholder="Filter files (/)..."
          aria-label="Filter files"
          value={fileQuery}
          onChange={(e) => setFileQuery(e.target.value)}
        />
        <div className="flex items-center justify-between gap-1 text-[11px] text-[var(--text-muted)]">
          <span className="tabular-nums">
            {viewedStats.viewed}/{viewedStats.total} viewed
          </span>
          <div className="flex items-center gap-1">
            {!compareMode && activeAudit && groupedFindings.length > 0 ? (
              <button
                type="button"
                className={[
                  "rounded px-1.5 py-0.5 text-[11px] transition-colors duration-150",
                  onlyFilesWithFindings
                    ? "bg-[var(--accent-amber-bg)] text-[var(--accent-amber-text)] font-medium"
                    : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
                ].join(" ")}
                onClick={() => setOnlyFilesWithFindings((v) => !v)}
              >
                Findings only
              </button>
            ) : null}
            {fileQuery || (!compareMode && onlyFilesWithFindings) ? (
              <button
                type="button"
                className="rounded px-1.5 py-0.5 text-[11px] text-[var(--accent-emerald-text)] hover:underline"
                onClick={() => {
                  setFileQuery("");
                  setOnlyFilesWithFindings(false);
                }}
              >
                Reset
              </button>
            ) : null}
          </div>
        </div>
        <div className="h-1 w-full overflow-hidden rounded-full bg-[var(--bg-elevated)]">
          <div
            className="h-full bg-[var(--accent-emerald)] transition-[width] duration-200"
            style={{
              width: `${viewedStats.total > 0 ? Math.round((viewedStats.viewed / viewedStats.total) * 100) : 0}%`,
            }}
          />
        </div>
      </div>

      <div className="space-y-3">
        {fileFolderGroups.map((group) => (
          <div key={group.folder || "__root__"} className="space-y-0.5">
            {group.folder ? (
              <div className="flex items-center gap-1.5 px-1.5 py-1 font-mono text-[11px] text-[var(--text-muted)]">
                <Folder size={12} className="shrink-0" />
                <span className="truncate">{group.folder}</span>
              </div>
            ) : null}
            {group.entries.map(({ file, baseName }) => {
              const chg = CHANGE_LETTER[file.changeType] ?? CHANGE_LETTER.modified;
              const fCount = findingsByFile.get(file.path)?.length ?? 0;
              const cCount = openCommentsByFile[file.path]?.open ?? 0;
              const viewed = Boolean(file.fileRecord?.viewed);
              const isActive = activeFilePath === file.path;
              return (
                <button
                  key={file.path}
                  type="button"
                  className={[
                    "flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left transition-colors duration-150",
                    isActive
                      ? "bg-[var(--bg-elevated)] text-[var(--text-primary)]"
                      : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)]/60 hover:text-[var(--text-primary)]",
                  ].join(" ")}
                  onClick={() => jumpToLocation(file.path)}
                  title={file.path}
                >
                  <div className="flex min-w-0 items-center gap-1.5">
                    <span className={`font-mono text-[11px] font-semibold w-3 ${chg.cls}`}>
                      {chg.letter}
                    </span>
                    <span
                      className={[
                        "truncate font-mono text-xs",
                        viewed ? "text-[var(--text-muted)] line-through" : "",
                      ].join(" ")}
                    >
                      {baseName}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5 font-mono text-[10.5px] tabular-nums">
                    {!compareMode && fCount > 0 ? (
                      <span className="rounded bg-[var(--accent-amber-bg)] px-1 text-[var(--accent-amber-text)]">
                        {fCount}
                      </span>
                    ) : null}
                    {cCount > 0 ? (
                      <span className="rounded bg-[var(--accent-sky-bg)] px-1 text-[var(--accent-sky-text)]">
                        {cCount}q
                      </span>
                    ) : null}
                    {viewed ? (
                      <CheckCircle2 size={11} className="text-[var(--accent-emerald-text)]" />
                    ) : null}
                  </div>
                </button>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  ) : null;

  const canApprove =
    detail && totalOpenComments === 0
      ? canApproveReviewRevision(detail.review, detail.revision)
      : false;
  const approveDisabledReason = !detail || canApprove
    ? ""
    : totalOpenComments > 0
      ? "Resolve all open comments before approving."
      : detail.revision.status !== "ready"
        ? "Promote this draft revision to ready before approving."
        : detail.revision.revision !== detail.review.current_revision
          ? "Switch to the latest revision before approving."
          : "This revision cannot be approved.";
  const isReadyRevision = Boolean(detail && detail.revision.status === "ready");
  const canSync = detail ? canSyncReviewBranch(detail.review) : false;
  const canLearn = detail
    ? isReviewTutorialEligible(detail.review.status, detail.revision.status)
    : false;

  const foldedGeneral =
    generalCommentsFolded ?? shouldFoldCommentSectionByDefault(generalThreads);

  const hasOverviewContent = Boolean(
    detail &&
      (detail.revision.summary_md ||
        detail.revision.step_summary_md ||
        overviewDisplay?.kind === "base_historical" ||
        (overviewDisplay?.kind === "compare" && overviewDisplay.steps.length > 0) ||
        (detail.revision.tests && detail.revision.tests.length > 0) ||
        detail.revision.diagram ||
        detail.revision.diagram_mermaid),
  );

  return (
    <AppShell
      activeSite="reviews"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      sidebarTitle="Changed files"
      sidebarBadge={detail ? `${visibleDiffFiles.length}` : undefined}
      sidebarContent={sidebarContent}
      topbarLeft={
        detail ? (
          <span className="truncate font-mono text-xs text-[var(--text-muted)]">
            {detail.review.project}
          </span>
        ) : null
      }
    >
      <div className="mx-auto max-w-[1160px] px-4 sm:px-6 py-5 pb-28 space-y-5">
        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !detail ? (
          <div className="flex items-center justify-center gap-2 py-20 text-[13px] text-[var(--text-secondary)]">
            <Loader2 size={16} className="animate-spin text-[var(--accent-emerald-text)]" />
            <span>Loading code review...</span>
          </div>
        ) : detail ? (
          <>
            {/* Compact Greptile + Vercel Review Header */}
            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
              <div className="flex flex-wrap items-start justify-between gap-3 px-4 py-3.5">
                <div className="min-w-0 space-y-1.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <h1 className="text-lg font-semibold tracking-tight text-[var(--text-primary)]">
                      {detail.review.title}
                    </h1>
                    <span className={tonePill(STATUS_META[detail.review.status].tone)}>
                      {STATUS_META[detail.review.status].label}
                    </span>
                    {agentStatus !== "offline" ? (
                      <span className={tonePill("emerald")}>
                        <span className="h-1.5 w-1.5 rounded-full bg-emerald-400" />
                        <span>
                          {agentStatus === "replying" ? "Agent replying" : "Agent watching"}
                        </span>
                      </span>
                    ) : null}
                  </div>

                  <div className="flex flex-wrap items-center gap-2 text-xs text-[var(--text-secondary)]">
                    <span className="inline-flex items-center gap-1 font-mono text-[var(--text-primary)]">
                      <GitBranch size={12} className="text-[var(--text-muted)]" />
                      <span>{detail.review.branch}</span>
                      <span className="text-[var(--text-muted)]">→</span>
                      <span>{detail.review.base_ref}</span>
                    </span>
                    <span className="text-[var(--border-strong)]">·</span>
                    <span className="font-mono text-[var(--text-muted)]">
                      {detail.review.project}
                    </span>
                    <span className="text-[var(--border-strong)]">·</span>
                    <span className="font-mono tabular-nums">
                      <span className="text-[var(--accent-emerald-text)]">
                        +{detail.files.reduce((sum, f) => sum + f.added_lines, 0)}
                      </span>{" "}
                      <span className="text-[var(--accent-rose-text)]">
                        -{detail.files.reduce((sum, f) => sum + f.deleted_lines, 0)}
                      </span>
                    </span>
                    {detail.revision.head_sha ? (
                      <>
                        <span className="text-[var(--border-strong)]">·</span>
                        <span className="font-mono text-[11px] text-[var(--text-muted)]">
                          {detail.revision.head_sha.slice(0, 7)}
                        </span>
                      </>
                    ) : null}
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                  <select
                    aria-label="Select revision"
                    className={`${selectCls} h-7 px-2 font-mono text-xs`}
                    value={selectedRevision}
                    onChange={(e) => {
                      const nextRev = Number(e.target.value);
                      setCompareRevision(0);
                      void loadDetail(nextRev);
                    }}
                  >
                    {detail.revisions.map((r) => (
                      <option key={r.revision} value={r.revision}>
                        Rev {r.revision} ({r.status})
                      </option>
                    ))}
                  </select>

                  {detail.revision.revision > 1 ? (
                    <select
                      aria-label="Compare against revision"
                      className={`${selectCls} h-7 px-2 font-mono text-xs`}
                      value={compareRevision}
                      onChange={(e) => setCompareRevision(Number(e.target.value))}
                    >
                      <option value={0}>Base to Rev {detail.revision.revision}</option>
                      {detail.revisions
                        .filter((r) => r.revision < detail.revision.revision)
                        .map((r) => (
                          <option key={r.revision} value={r.revision}>
                            Rev {r.revision} to Rev {detail.revision.revision}
                          </option>
                        ))}
                    </select>
                  ) : null}

                  {canSync ? (
                    <button
                      type="button"
                      className={btnSecondarySm}
                      disabled={syncing}
                      onClick={() => void handleSyncBranch()}
                    >
                      <RefreshCw size={12} className={syncing ? "animate-spin" : undefined} />
                      <span>{syncing ? "Syncing..." : "Sync"}</span>
                    </button>
                  ) : null}

                  {canLearn ? (
                    <button
                      type="button"
                      className={btnSecondarySm}
                      onClick={() => setLearnModalOpen(true)}
                    >
                      <GraduationCap size={13} />
                      <span>Learn PR</span>
                    </button>
                  ) : null}

                  {detail.review.status !== "archived" ? (
                    detail.review.status === "approved" ? (
                      <button
                        type="button"
                        className={btnSecondarySm}
                        disabled={statusBusy}
                        onClick={() => void handleStatusChange("open")}
                      >
                        Reopen
                      </button>
                    ) : (
                      <button
                        type="button"
                        className={btnEmeraldSm}
                        disabled={statusBusy || !canApprove}
                        title={canApprove ? "Approve this revision" : approveDisabledReason}
                        onClick={() => void handleStatusChange("approved")}
                      >
                        <CheckCircle2 size={12} />
                        <span>Approve</span>
                      </button>
                    )
                  ) : null}

                  <button
                    type="button"
                    className={btnGhostSm}
                    disabled={statusBusy}
                    onClick={() =>
                      void handleStatusChange(
                        detail.review.status === "archived" ? "open" : "archived",
                      )
                    }
                    title={detail.review.status === "archived" ? "Restore review" : "Archive review"}
                  >
                    {detail.review.status === "archived" ? (
                      <ArchiveRestore size={13} />
                    ) : (
                      <Archive size={13} />
                    )}
                  </button>

                  {confirmDelete ? (
                    <div className="inline-flex items-center gap-1 rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-2 py-0.5">
                      <button
                        type="button"
                        className="text-xs font-medium text-[var(--accent-rose-text)] hover:underline"
                        disabled={statusBusy}
                        onClick={() => void handleDeleteReview()}
                      >
                        Confirm delete
                      </button>
                      <button
                        type="button"
                        className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                        aria-label="Cancel delete"
                        onClick={() => setConfirmDelete(false)}
                      >
                        <X size={12} />
                      </button>
                    </div>
                  ) : (
                    <button
                      type="button"
                      className={btnGhostSm}
                      disabled={statusBusy}
                      aria-label="Delete review"
                      title="Delete review"
                      onClick={() => setConfirmDelete(true)}
                    >
                      <Trash2 size={13} />
                    </button>
                  )}
                </div>
              </div>

              {pendingNewRevision !== null ? (
                <div className="flex items-center justify-between gap-2 border-t border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] px-4 py-2 text-xs text-[var(--accent-emerald-text)]">
                  <span>Revision {pendingNewRevision} is ready.</span>
                  <button
                    type="button"
                    className={btnEmeraldSm}
                    onClick={() => {
                      setCompareRevision(0);
                      void loadDetail(pendingNewRevision);
                    }}
                  >
                    Load Rev {pendingNewRevision}
                  </button>
                </div>
              ) : null}

              {syncNotice ? (
                <div className="flex items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/50 px-4 py-1.5 text-xs text-[var(--text-secondary)]">
                  <span>{syncNotice}</span>
                  <button
                    type="button"
                    className="text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                    onClick={() => setSyncNotice(null)}
                  >
                    <X size={12} />
                  </button>
                </div>
              ) : null}

              {/* Inline Multi-Agent Audit Status Strip (No Right Panel!) */}
              <div className="flex flex-wrap items-center justify-between gap-2.5 border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/50 px-4 py-2.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="inline-flex items-center gap-1.5 text-xs font-semibold text-[var(--text-primary)]">
                    <Bot size={14} className="text-[var(--accent-emerald-text)]" />
                    <span>Multi-agent audit</span>
                  </span>

                  {activeAudit ? (
                    <>
                      <span className={tonePill(auditStatusTone(activeAudit.audit.status))}>
                        {auditIsRunning ? <Loader2 size={11} className="animate-spin" /> : null}
                        <span>{auditStatusLabel(activeAudit.audit.status)}</span>
                      </span>

                      <span className="font-mono text-[11px] text-[var(--text-muted)]">
                        {activeAudit.audit.mode === "delta" && activeAudit.audit.base_revision
                          ? `delta Rev ${activeAudit.audit.base_revision}→${activeAudit.audit.revision}`
                          : `full Rev ${activeAudit.audit.revision}`}
                      </span>

                      {(activeAudit.runs ?? []).map((run) => {
                        const runFindingsCount = activeAudit.findings.filter(
                          (f) => f.reviewer === run.reviewer,
                        ).length;
                        const auditInteractiveForRetry =
                          activeAudit.audit.status === "awaiting_triage" ||
                          activeAudit.audit.status === "awaiting_human" ||
                          activeAudit.audit.status === "failed";
                        const canRetry = run.status === "failed" && auditInteractiveForRetry;
                        return (
                          <div
                            key={run.id}
                            className="inline-flex items-center gap-1.5 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-0.5 text-xs"
                            title={run.error_message || run.stage_message || run.status}
                          >
                            <span className={tonePill(reviewerTone(run.reviewer))}>
                              {runStatusIcon(run)}
                              <span>{run.reviewer}</span>
                            </span>
                            <span className="text-[11px] text-[var(--text-secondary)] max-w-[180px] truncate">
                              {run.status === "running" && run.stage_message
                                ? run.stage_message
                                : run.status === "completed"
                                  ? `${runFindingsCount} ${runFindingsCount === 1 ? "finding" : "findings"}`
                                  : run.status}
                            </span>
                            {canRetry ? (
                              <button
                                type="button"
                                className="inline-flex items-center gap-0.5 text-[11px] font-medium text-[var(--accent-emerald-text)] hover:underline"
                                disabled={auditBusyAction !== null}
                                onClick={() => void handleRetryRun(run.reviewer)}
                              >
                                <RotateCw size={10} />
                                <span>Retry</span>
                              </button>
                            ) : null}
                          </div>
                        );
                      })}

                      {detail.audit_workflow_url &&
                      isSafeHttpURL(detail.audit_workflow_url) ? (
                        <a
                          href={detail.audit_workflow_url}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1 text-xs text-[var(--text-muted)] hover:text-[var(--text-primary)] transition-colors duration-150"
                        >
                          <span>Temporal</span>
                          <ExternalLink size={11} />
                        </a>
                      ) : null}
                    </>
                  ) : (
                    <span className="text-xs text-[var(--text-muted)]">
                      No AI audit started for this review yet.
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                  {auditIsRunning ? (
                    <button
                      type="button"
                      className={btnDangerSm}
                      disabled={auditBusyAction !== null}
                      onClick={() => void handleCancelAudit()}
                    >
                      <Square size={11} />
                      <span>Cancel audit</span>
                    </button>
                  ) : (
                    <>
                      {detail.revision.revision > 1 ? (
                        <button
                          type="button"
                          className={btnSecondarySm}
                          disabled={auditBusyAction !== null || !isReadyRevision}
                          title={
                            !isReadyRevision
                              ? "Promote this draft revision to ready before starting an audit."
                              : undefined
                          }
                          onClick={() =>
                            void handleStartAudit("delta", detail.revision.revision - 1)
                          }
                        >
                          <Play size={11} />
                          <span>
                            Re-check delta (Rev {detail.revision.revision - 1} to{" "}
                            {detail.revision.revision})
                          </span>
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className={btnPrimarySm}
                        disabled={auditBusyAction !== null || !isReadyRevision}
                        title={
                          !isReadyRevision
                            ? "Promote this draft revision to ready before starting an audit."
                            : undefined
                        }
                        onClick={() => void handleStartAudit("full")}
                      >
                        <Play size={11} />
                        <span>{activeAudit ? "Run full audit" : "Start AI audit"}</span>
                      </button>
                    </>
                  )}
                </div>
              </div>

              {auditError ? (
                <div className="border-t border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-4 py-2 text-xs text-[var(--accent-rose-text)]">
                  {auditError}
                </div>
              ) : null}

              {activeAudit?.runs
                ?.filter((r) => r.status === "failed" && r.error_message)
                .map((r) => (
                  <div
                    key={`run-err-${r.id}`}
                    className="border-t border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-4 py-2 text-xs text-[var(--accent-rose-text)]"
                  >
                    <strong className="font-semibold">{r.reviewer} failed: </strong>
                    <span>{r.error_message}</span>
                  </div>
                ))}
            </section>

            {/* Collapsible Overview, Step Summary, Tests & Architecture Diagram */}
            {hasOverviewContent ? (
              <section className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                <button
                  type="button"
                  className="flex w-full items-center justify-between gap-2 px-4 py-2.5 text-left hover:bg-[var(--bg-elevated)]/40 transition-colors duration-150"
                  aria-expanded={overviewOpen}
                  onClick={() => setOverviewOpen((v) => !v)}
                >
                  <div className="flex items-center gap-2 text-[13px] font-medium text-[var(--text-primary)]">
                    {overviewOpen ? (
                      <ChevronDown size={14} className="text-[var(--text-muted)]" />
                    ) : (
                      <ChevronRight size={14} className="text-[var(--text-muted)]" />
                    )}
                    <FileText size={14} className="text-[var(--text-muted)]" />
                    <span>Overview, verification tests &amp; architecture diagram</span>
                  </div>
                  <div className="flex items-center gap-2">
                    {detail.revision.tests && detail.revision.tests.length > 0 ? (
                      <span
                        className={tonePill(
                          detail.revision.tests.every((t) => t.passed) ? "emerald" : "rose",
                        )}
                      >
                        {detail.revision.tests.filter((t) => t.passed).length}/
                        {detail.revision.tests.length} tests passed
                      </span>
                    ) : null}
                  </div>
                </button>

                {overviewOpen ? (
                  <div className="border-t border-[var(--border-subtle)] p-4 space-y-4">
                    {overviewDisplay?.kind === "compare" ? (
                      <div className="space-y-2">
                        <div className="text-xs font-semibold text-[var(--text-secondary)]">
                          Changes from Rev {overviewDisplay.fromRevision} to Rev{" "}
                          {overviewDisplay.toRevision}
                        </div>
                        {overviewDisplay.steps.length > 0 ? (
                          overviewDisplay.steps.map((step) => (
                            <div
                              key={step.toRevision}
                              className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3"
                            >
                              <div className="mb-1 font-mono text-[11px] text-[var(--text-muted)]">
                                Rev {step.fromRevision} → Rev {step.toRevision}
                              </div>
                              <MarkdownText text={step.stepSummaryMD} />
                            </div>
                          ))
                        ) : (
                          <p className="text-xs text-[var(--text-muted)]">
                            No step summaries recorded between Rev {overviewDisplay.fromRevision}{" "}
                            and Rev {overviewDisplay.toRevision}.
                          </p>
                        )}
                      </div>
                    ) : overviewDisplay?.kind === "base_historical" ? (
                      <div className="space-y-3">
                        {overviewDisplay.stepSummaryMD ? (
                          <div className="rounded-md border border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)]/50 p-3">
                            <div className="mb-1 text-xs font-semibold text-[var(--accent-emerald-text)]">
                              Changes in Revision {detail.revision.revision}
                            </div>
                            <MarkdownText text={overviewDisplay.stepSummaryMD} />
                          </div>
                        ) : null}
                        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-3 py-2 text-xs text-[var(--text-secondary)]">
                          <span>
                            Full review summary and architecture diagram are shown on the latest ready revision (Rev {overviewDisplay.latestRevision}).
                          </span>
                          <button
                            type="button"
                            className={btnSecondarySm}
                            onClick={() => {
                              setCompareRevision(0);
                              void loadDetail(overviewDisplay.latestRevision);
                            }}
                          >
                            View Rev {overviewDisplay.latestRevision}
                          </button>
                        </div>
                      </div>
                    ) : (
                      <>
                        {detail.revision.step_summary_md ? (
                          <div className="rounded-md border border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)]/50 p-3">
                            <div className="mb-1 text-xs font-semibold text-[var(--accent-emerald-text)]">
                              Changes in Revision {detail.revision.revision}
                            </div>
                            <MarkdownText text={detail.revision.step_summary_md} />
                          </div>
                        ) : null}
                        {detail.revision.summary_md ? (
                          <MarkdownText text={detail.revision.summary_md} />
                        ) : null}
                      </>
                    )}

                    {detail.revision.tests && detail.revision.tests.length > 0 ? (
                      <div className="space-y-1.5">
                        <div className="text-xs font-semibold text-[var(--text-secondary)]">
                          Verification checks
                        </div>
                        <div className="space-y-1.5">
                          {detail.revision.tests.map((test, idx) => (
                            <div
                              key={idx}
                              className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-3 py-2"
                            >
                              <div className="flex flex-wrap items-center gap-2">
                                <span className={tonePill(test.passed ? "emerald" : "rose")}>
                                  {test.passed ? "PASS" : "FAIL"}
                                </span>
                                <code className="font-mono text-xs text-[var(--text-primary)]">
                                  {test.command}
                                </code>
                                {test.scope ? (
                                  <span className="text-[11px] text-[var(--text-muted)]">
                                    {test.scope}
                                  </span>
                                ) : null}
                              </div>
                              {test.summary ? (
                                <p className="mt-1 text-xs text-[var(--text-secondary)]">
                                  {test.summary}
                                </p>
                              ) : null}
                            </div>
                          ))}
                        </div>
                      </div>
                    ) : null}

                    {overviewDisplay?.kind === "base_latest" &&
                    (detail.revision.diagram || detail.revision.diagram_mermaid) ? (
                      <ReviewDiagram
                        diagram={detail.revision.diagram}
                        mermaidFallback={detail.revision.diagram_mermaid}
                        allFiles={detail.files}
                        symbolIndex={symbolIndex}
                        theme={theme}
                        onJumpToFile={jumpToLocation}
                      />
                    ) : null}
                  </div>
                ) : null}
              </section>
            ) : null}

            {/* Main-Agent Triage Summary + Category Filters + General & Dismissed Findings */}
            {!compareMode &&
            activeAudit &&
            (activeAudit.audit.triage_summary_md ||
              activeAudit.audit.status === "awaiting_triage" ||
              groupedFindings.length > 0 ||
              activeAudit.audit.error_message) ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-3.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="text-sm font-semibold tracking-tight text-[var(--text-primary)]">
                      Audit findings
                    </h2>
                    <span className={tonePill("amber")}>{confirmedCount} confirmed</span>
                    <span className={tonePill("neutral")}>{dismissedCount} dismissed</span>
                    {queuedFindingIDs.length > 0 ? (
                      <span className={tonePill("emerald")}>
                        {queuedFindingIDs.length} in fix queue
                      </span>
                    ) : null}
                    {fixedCount > 0 ? (
                      <span className={tonePill("emerald")}>{fixedCount} fixed</span>
                    ) : null}
                  </div>

                  <div className="flex flex-wrap items-center gap-2">
                    {canMutateDecision && unconfirmedQueuedCount > 0 ? (
                      <button
                        type="button"
                        className={btnEmeraldSm}
                        disabled={fixQueueBusy}
                        onClick={() => void handleQueueAllConfirmed()}
                      >
                        Queue all confirmed ({unconfirmedQueuedCount})
                      </button>
                    ) : null}
                  </div>
                </div>

                {activeAudit.audit.status === "awaiting_triage" ? (
                  !agentPresenceKnown ? (
                    <div className="flex items-center gap-2 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-3 py-2 text-xs text-[var(--text-secondary)]">
                      <Loader2 size={13} className="animate-spin shrink-0" />
                      <span>
                        Checking main agent connection status before enabling Fix Queue actions...
                      </span>
                    </div>
                  ) : agentStatus !== "offline" ? (
                    <div className="flex items-center gap-2 rounded-md border border-[var(--accent-sky-border)] bg-[var(--accent-sky-bg)] px-3 py-2 text-xs text-[var(--accent-sky-text)]">
                      <Loader2 size={13} className="animate-spin shrink-0" />
                      <span>
                        Main agent is online and triaging findings. Fix queue controls unlock after triage completes.
                      </span>
                    </div>
                  ) : (
                    <div className="rounded-md border border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)] px-3 py-2 text-xs text-[var(--accent-amber-text)]">
                      Main agent is offline. You can triage and approve the fix queue directly, or reconnect the main agent to triage first.
                    </div>
                  )
                ) : null}

                {activeAudit.audit.error_message ? (
                  <div className="rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3 py-2 text-xs text-[var(--accent-rose-text)]">
                    {activeAudit.audit.error_message}
                  </div>
                ) : null}

                {activeAudit.audit.triage_summary_md ? (
                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)]/70 px-3.5 py-2.5">
                    <div className="mb-1 text-[11px] font-medium text-[var(--text-muted)]">
                      Main agent triage summary
                    </div>
                    <MarkdownText text={activeAudit.audit.triage_summary_md} />
                  </div>
                ) : null}

                {availableCategories.length > 1 || effectiveCategoryFilter !== "all" ? (
                  <div className="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      className={
                        effectiveCategoryFilter === "all"
                          ? `${btnSecondarySm} border-[var(--accent-emerald-border)] text-[var(--accent-emerald-text)]`
                          : btnGhostSm
                      }
                      onClick={() => setCategoryFilter("all")}
                    >
                      All ({groupedFindings.length})
                    </button>
                    {availableCategories.map((cat) => {
                      const count = groupedFindings.filter(
                        (g) => g.primary.category === cat,
                      ).length;
                      return (
                        <button
                          key={cat}
                          type="button"
                          className={
                            effectiveCategoryFilter === cat
                              ? `${btnSecondarySm} border-[var(--accent-emerald-border)] text-[var(--accent-emerald-text)]`
                              : btnGhostSm
                          }
                          onClick={() => setCategoryFilter(cat)}
                        >
                          {formatCategoryLabel(cat)} ({count})
                        </button>
                      );
                    })}
                  </div>
                ) : null}

                {/* General (non-file-anchored) findings rendered directly inline */}
                {generalFindings.length > 0 ? (
                  <div className="space-y-2.5">
                    <div className="text-xs font-medium text-[var(--text-secondary)]">
                      General findings ({generalFindings.length})
                    </div>
                    {generalFindings.map((g) => (
                      <InlineFindingCard
                        key={g.primary.id}
                        grouped={g}
                        auditStatus={activeAudit.audit.status}
                        runsByReviewer={runsByReviewer}
                        canMutateDecision={canMutateDecision}
                        decisionBusy={decisionBusyIDs.has(g.primary.id)}
                        decisionDisabled={fixQueueBusy}
                        showFileAnchor
                        allFiles={detail.files}
                        symbolIndex={symbolIndex}
                        theme={theme}
                        onSetDecision={handleSetDecision}
                        onAskFinding={handleAskFinding}
                        onJumpToLocation={jumpToLocation}
                        onJumpToFile={jumpToLocation}
                      />
                    ))}
                  </div>
                ) : null}

                {/* Collapsible dismissed / low-signal findings right in the central stream */}
                {dismissedFindings.length > 0 ? (
                  <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)]/50">
                    <button
                      type="button"
                      className="flex w-full items-center justify-between gap-2 px-3 py-2 text-left text-xs font-medium text-[var(--text-secondary)] hover:text-[var(--text-primary)] transition-colors duration-150"
                      aria-expanded={dismissedOpen}
                      onClick={() => setDismissedOpen((v) => !v)}
                    >
                      <span className="inline-flex items-center gap-1.5">
                        {dismissedOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                        <span>Dismissed findings ({dismissedFindings.length})</span>
                      </span>
                      <span className="text-[11px] text-[var(--text-muted)]">
                        Click to inspect, ask reviewer, or override into fix queue
                      </span>
                    </button>
                    {dismissedOpen ? (
                      <div className="border-t border-[var(--border-subtle)] p-3 space-y-2.5">
                        {dismissedFindings.map((g) => (
                          <InlineFindingCard
                            key={g.primary.id}
                            grouped={g}
                            auditStatus={activeAudit.audit.status}
                            runsByReviewer={runsByReviewer}
                            canMutateDecision={canMutateDecision}
                            decisionBusy={decisionBusyIDs.has(g.primary.id)}
                            decisionDisabled={fixQueueBusy}
                            defaultCollapsed
                            showFileAnchor
                            allFiles={detail.files}
                            symbolIndex={symbolIndex}
                            theme={theme}
                            onSetDecision={handleSetDecision}
                            onAskFinding={handleAskFinding}
                            onJumpToLocation={jumpToLocation}
                            onJumpToFile={jumpToLocation}
                          />
                        ))}
                      </div>
                    ) : null}
                  </div>
                ) : null}
              </section>
            ) : null}

            {/* General Review Discussion Threads */}
            <CommentSection
              title="General questions"
              openCount={openGeneralCount}
              addressedCount={addressedGeneralCount}
              totalCount={generalThreads.length}
              folded={foldedGeneral && !generalComposerOpen}
              onToggleFolded={() => setGeneralCommentsFolded((prev) => !(prev ?? foldedGeneral))}
              actions={
                !compareMode ? (
                  <button
                    type="button"
                    className={btnGhostSm}
                    onClick={() => {
                      setGeneralCommentsFolded(false);
                      setGeneralComposerOpen((v) => !v);
                    }}
                  >
                    <MessageSquarePlus size={13} />
                    <span>Ask question</span>
                  </button>
                ) : null
              }
            >
              {generalComposerOpen ? (
                <CommentComposer
                  label={`General question · Rev ${detail.revision.revision}`}
                  placeholder="Ask a general question about this change..."
                  submitLabel="Post question"
                  submittingLabel="Posting..."
                  submitting={submittingComment}
                  error={commentError}
                  onSubmit={handleSubmitGeneralComment}
                  onCancel={() => {
                    setGeneralComposerOpen(false);
                    setCommentError(null);
                  }}
                />
              ) : null}
              {generalThreads.length === 0 && !generalComposerOpen ? (
                <p className="text-xs text-[var(--text-muted)]">No general questions yet.</p>
              ) : (
                <div className="space-y-2.5">
                  {generalThreads.map((t) => (
                    <CommentThreadCard
                      key={t.root.id}
                      thread={t}
                      currentRevision={detail.revision.revision}
                      allFiles={detail.files}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      agentReplying={replyingCommentID === t.root.id}
                      onReply={handleReply}
                      onToggleStatus={handleToggleCommentStatus}
                      onJumpToFile={jumpToLocation}
                    />
                  ))}
                </div>
              )}
            </CommentSection>

            {/* Diff Controls Bar */}
            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <div className="flex items-center gap-2 text-xs text-[var(--text-secondary)]">
                <span className="font-medium text-[var(--text-primary)] tabular-nums">
                  {visibleDiffFiles.length} {visibleDiffFiles.length === 1 ? "file" : "files"}
                </span>
                {compareMode ? (
                  <span className={tonePill("sky")}>
                    Comparing Rev {compareRevision} → Rev {detail.revision.revision}
                  </span>
                ) : null}
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  className={
                    diffShowFull
                      ? `${btnSecondarySm} border-[var(--accent-emerald-border)] text-[var(--accent-emerald-text)]`
                      : btnSecondarySm
                  }
                  onClick={() => setDiffShowFull((v) => !v)}
                >
                  {diffShowFull ? "Showing full files" : "Show full files"}
                </button>

                <div className={segmentedWrap} role="group" aria-label="Diff layout">
                  <button
                    type="button"
                    className={segmentedItem(diffLayout === "unified")}
                    onClick={() => updateDiffLayout("unified")}
                  >
                    Unified
                  </button>
                  <button
                    type="button"
                    className={segmentedItem(diffLayout === "split")}
                    onClick={() => updateDiffLayout("split")}
                  >
                    Split
                  </button>
                </div>
              </div>
            </div>

            {/* Unified / Split File Diffs with Inline AI Findings & Inline Chat */}
            {compareMode && compareLoading ? (
              <div className="flex items-center justify-center gap-2 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-[13px] text-[var(--text-secondary)]">
                <Loader2 size={15} className="animate-spin text-[var(--accent-emerald-text)]" />
                <span>
                  Loading comparison from Rev {compareRevision} to Rev {detail.revision.revision}...
                </span>
              </div>
            ) : compareMode && compareError ? (
              <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-4 py-3 text-[13px] text-[var(--accent-rose-text)]">
                <span>
                  Failed to load Rev {compareRevision} for comparison: {compareError}
                </span>
                <button
                  type="button"
                  className={btnSecondarySm}
                  onClick={() => setCompareRevision(0)}
                >
                  Exit comparison
                </button>
              </div>
            ) : (
              <GitHubDiffView
                files={visibleDiffFiles}
                allFiles={detail.files}
                symbolIndex={symbolIndex}
                revision={detail.revision.revision}
                theme={theme}
                diffLayout={diffLayout}
                showFull={diffShowFull}
                compareMode={compareMode}
                threadsByFile={threadsByFile}
                findingsByFile={findingsByFile}
                auditStatus={activeAudit?.audit.status ?? "completed"}
                runsByReviewer={runsByReviewer}
                canMutateDecision={canMutateDecision}
                decisionBusyIDs={decisionBusyIDs}
                decisionsLocked={fixQueueBusy}
                replyingCommentID={replyingCommentID}
                viewedBusy={viewedBusy}
                focusedTarget={focusedTarget}
                onSubmitComment={handleSubmitLineComment}
                onReply={handleReply}
                onToggleCommentStatus={handleToggleCommentStatus}
                onToggleViewed={handleToggleViewed}
                onSetDecision={handleSetDecision}
                onAskFinding={handleAskFinding}
                onJumpToFile={jumpToLocation}
              />
            )}

            {/* Sticky Bottom Fix Queue Bar */}
            {activeAudit && !compareMode ? (
              <FixQueueBar
                auditStatus={activeAudit.audit.status}
                canSubmit={canInteractFixQueue}
                queuedCount={queuedFindingIDs.length}
                confirmedCount={confirmedCount}
                dismissedCount={dismissedCount}
                fixedCount={fixedCount}
                submitting={auditBusyAction === "fix-plan"}
                busy={fixQueueBusy}
                onSubmitFixQueue={handleSubmitFixQueue}
              />
            ) : null}
          </>
        ) : null}
      </div>

      {learnModalOpen && detail ? (
        <LearnPRModal
          reviewID={detail.review.id}
          reviewTitle={detail.review.title}
          project={detail.review.project}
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
