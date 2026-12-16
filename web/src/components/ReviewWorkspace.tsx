import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArchiveRestore,
  Bot,
  CheckCircle2,
  FileText,
  Folder,
  GraduationCap,
  Loader2,
  MessageSquarePlus,
  RefreshCw,
  X,
} from "lucide-react";
import {
  ApiError,
  askReviewFinding,
  cancelReviewAudit,
  createComment,
  getReview,
  retryReviewAuditRun,
  setFileViewed,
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
  getLatestOverviewRevision,
  orderReviewFiles,
  pairInterRevisionFiles,
  resolveOverviewDisplayMode,
  shouldFoldCommentSectionByDefault,
} from "../lib/reviewUtils";
import { isReviewTutorialEligible } from "../lib/tutorialUtils";
import { groupFilesByFolder } from "../lib/walkthroughUtils";
import type {
  AgentPresenceStatus,
  Review,
  ReviewAuditDetail,
  ReviewAuditMode,
  ReviewCommentThread,
  ReviewDetailResponse,
  ReviewFinding,
  ReviewStreamEvent,
} from "../types";
import { AppShell } from "./AppShell";
import { CommentComposer } from "./CommentComposer";
import { CommentSection } from "./CommentSection";
import { CommentThreadCard } from "./CommentThreadCard";
import {
  GitHubDiffView,
  type DiffFileItem,
  type DiffFocusTarget,
} from "./GitHubDiffView";
import { LearnPRModal } from "./LearnPRModal";
import { MarkdownText } from "./MarkdownText";
import { ReviewAuditDrawer } from "./ReviewAuditDrawer";
import { ReviewDiagram } from "./ReviewDiagram";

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

function defaultSelectedFixIDs(auditDetail: ReviewAuditDetail | null): Set<number> {
  const next = new Set<number>();
  if (!auditDetail) {
    return next;
  }
  const grouped = groupFindingsByDuplicate(auditDetail.findings);
  for (const g of grouped) {
    const f = g.primary;
    if (
      f.human_decision === "approved" ||
      (f.human_decision === "pending" && f.triage_status === "confirmed")
    ) {
      next.add(f.id);
    }
  }
  return next;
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

  const [diffLayout, setDiffLayout] = useState<DiffLayoutMode>(() =>
    readInitialDiffLayout(),
  );
  const [diffShowFull, setDiffShowFull] = useState(false);
  const [overviewOpen, setOverviewOpen] = useState(false);
  const [auditDrawerOpen, setAuditDrawerOpen] = useState(false);
  const [auditBusyAction, setAuditBusyAction] = useState<string | null>(null);
  const [auditError, setAuditError] = useState<string | null>(null);
  const [selectedFixIDs, setSelectedFixIDs] = useState<Set<number>>(() => new Set());
  const [focusedFindingID, setFocusedFindingID] = useState<number | null>(null);

  const [fileQuery, setFileQuery] = useState("");
  const [activeFilePath, setActiveFilePath] = useState<string>("");
  const [focusedTarget, setFocusedTarget] = useState<DiffFocusTarget | null>(null);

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

  const fileSearchRef = useRef<HTMLInputElement>(null);
  const detailReqSeqRef = useRef(0);
  const syncSeqRef = useRef(0);
  const syncingRef = useRef(false);
  const focusSeqRef = useRef(0);
  const lastSeededAuditKeyRef = useRef("");
  const detailRef = useRef<ReviewDetailResponse | null>(null);
  detailRef.current = detail;

  const updateDiffLayout = useCallback((mode: DiffLayoutMode) => {
    setDiffLayout(mode);
    try {
      localStorage.setItem(DIFF_LAYOUT_STORAGE_KEY, mode);
    } catch {
      // Ignore storage errors.
    }
  }, []);

  const syncAuditSelection = useCallback((nextAudit: ReviewAuditDetail | null | undefined) => {
    const key = nextAudit
      ? `${nextAudit.audit.id}:${nextAudit.audit.status}:${nextAudit.findings.map((f) => `${f.id}:${f.triage_status}:${f.human_decision}`).join(",")}`
      : "";
    if (key === lastSeededAuditKeyRef.current) {
      return;
    }
    lastSeededAuditKeyRef.current = key;
    setSelectedFixIDs(defaultSelectedFixIDs(nextAudit ?? null));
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
        syncAuditSelection(next.latest_audit);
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
    [reviewID, syncAuditSelection],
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
      syncAuditSelection(next.latest_audit);
      const newerReady = findNewerReadyRevision(next.revisions, current.revision.revision);
      if (newerReady !== null) {
        setPendingNewRevision(newerReady);
      }
      return next;
    } catch {
      return null;
    }
  }, [reviewID, syncAuditSelection]);

  useEffect(() => {
    setSelectedRevision(0);
    setCompareRevision(0);
    setCompareDetail(null);
    setGeneralComposerOpen(false);
    setGeneralCommentsFolded(null);
    setAgentStatus("offline");
    setReplyingCommentID(0);
    setPendingNewRevision(null);
    setAuditDrawerOpen(false);
    setAuditError(null);
    setFocusedFindingID(null);
    setFocusedTarget(null);
    lastSeededAuditKeyRef.current = "";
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
          setGeneralComposerOpen(false);
        }
        return;
      }
      if (e.key === "/") {
        e.preventDefault();
        fileSearchRef.current?.focus();
      } else if (e.key === "Escape") {
        setGeneralComposerOpen(false);
        setAuditDrawerOpen(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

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

  const availableFiles = useMemo<DiffFileItem[]>(() => {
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

  const filteredDiffFiles = useMemo(() => {
    const q = fileQuery.trim().toLowerCase();
    if (!q) {
      return availableFiles;
    }
    return availableFiles.filter((f) => f.path.toLowerCase().includes(q));
  }, [availableFiles, fileQuery]);

  const commentCounts = useMemo(
    () => (detail ? countCommentsByFile(detail.comments) : {}),
    [detail],
  );

  const generalThreads = useMemo(
    () => (detail ? detail.comments.filter((t) => t.root.side === "general") : []),
    [detail],
  );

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

  const latestAudit = detail?.latest_audit ?? null;

  const groupedAuditFindings = useMemo(
    () => (latestAudit ? groupFindingsByDuplicate(latestAudit.findings) : []),
    [latestAudit],
  );

  const findingsByFile = useMemo(() => {
    const map = new Map<string, GroupedFinding[]>();
    for (const g of groupedAuditFindings) {
      if (!g.primary.file_path) {
        continue;
      }
      const list = map.get(g.primary.file_path) ?? [];
      list.push(g);
      map.set(g.primary.file_path, list);
    }
    return map;
  }, [groupedAuditFindings]);

  const activeFindingCountByFile = useMemo(() => {
    const map = new Map<string, number>();
    for (const [path, list] of findingsByFile.entries()) {
      const count = list.filter(
        (g) =>
          g.primary.triage_status !== "dismissed" ||
          g.primary.human_decision === "approved",
      ).length;
      if (count > 0) {
        map.set(path, count);
      }
    }
    return map;
  }, [findingsByFile]);

  const symbolIndex = useMemo(
    () => buildCrossFileSymbolIndex(detail?.files ?? []),
    [detail?.files],
  );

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
      detailRef.current = next;
      setDetail(next);
      syncAuditSelection(next.latest_audit);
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
      setGeneralCommentsFolded(false);
      await refreshCurrent();
    } catch (err) {
      setCommentError(err instanceof Error ? err.message : "Failed to save comment");
      throw err;
    } finally {
      setSubmittingComment(false);
    }
  }

  const handleReply = useCallback(
    async (parentID: number, body: string) => {
      await createComment(reviewID, { parent_id: parentID, body });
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
    },
    [reviewID],
  );

  const handleToggleFixID = useCallback((findingID: number) => {
    setSelectedFixIDs((prev) => {
      const next = new Set(prev);
      if (next.has(findingID)) {
        next.delete(findingID);
      } else {
        next.add(findingID);
      }
      return next;
    });
  }, []);

  const handleInspectFinding = useCallback((findingID: number) => {
    setFocusedFindingID(findingID);
    setAuditDrawerOpen(true);
  }, []);

  const jumpToFile = useCallback((filePath: string) => {
    setActiveFilePath(filePath);
    setOverviewOpen(false);
    setFileQuery("");
    focusSeqRef.current += 1;
    setFocusedTarget({ filePath, seq: focusSeqRef.current });
  }, []);

  const jumpToFinding = useCallback((finding: ReviewFinding) => {
    if (!finding.file_path) {
      return;
    }
    setActiveFilePath(finding.file_path);
    setOverviewOpen(false);
    setAuditDrawerOpen(false);
    setFileQuery("");
    focusSeqRef.current += 1;
    setFocusedTarget({
      filePath: finding.file_path,
      side: finding.side,
      line: finding.end_line || finding.start_line || undefined,
      seq: focusSeqRef.current,
    });
  }, []);

  async function handleStartAudit(mode: ReviewAuditMode) {
    if (!detail) {
      return;
    }
    setAuditBusyAction(`start-${mode}`);
    setAuditError(null);
    try {
      const res = await startReviewAudit(reviewID, {
        revision: detail.revision.revision,
        mode,
      });
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              latest_audit: {
                audit: res.audit,
                runs: res.runs,
                findings: res.findings,
              },
              audit_workflow_url: res.workflow_url || prev.audit_workflow_url,
            }
          : prev,
      );
      syncAuditSelection({
        audit: res.audit,
        runs: res.runs,
        findings: res.findings,
      });
      setAuditDrawerOpen(true);
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to start AI review");
    } finally {
      setAuditBusyAction(null);
    }
  }

  async function handleCancelAudit() {
    if (!latestAudit) {
      return;
    }
    setAuditBusyAction("cancel");
    setAuditError(null);
    try {
      const res = await cancelReviewAudit(reviewID, latestAudit.audit.id);
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              latest_audit: {
                audit: res.audit,
                runs: res.runs,
                findings: res.findings,
              },
            }
          : prev,
      );
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to cancel AI review");
    } finally {
      setAuditBusyAction(null);
    }
  }

  async function handleRetryReviewer(reviewer: string) {
    if (!latestAudit) {
      return;
    }
    setAuditBusyAction(`retry-${reviewer}`);
    setAuditError(null);
    try {
      const res = await retryReviewAuditRun(reviewID, latestAudit.audit.id, reviewer);
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              latest_audit: {
                audit: res.audit,
                runs: res.runs,
                findings: res.findings,
              },
            }
          : prev,
      );
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : `Failed to retry ${reviewer}`);
    } finally {
      setAuditBusyAction(null);
    }
  }

  async function handleAskFinding(findingID: number, bodyMD: string) {
    if (!latestAudit) {
      return;
    }
    const res = await askReviewFinding(reviewID, latestAudit.audit.id, findingID, bodyMD);
    setDetail((prev) =>
      prev
        ? {
            ...prev,
            latest_audit: {
              audit: res.audit,
              runs: res.runs,
              findings: res.findings,
            },
          }
        : prev,
    );
  }

  async function handleSubmitFixPlan(approvedIDs: number[]) {
    if (!latestAudit) {
      return;
    }
    setAuditBusyAction("fix-plan");
    setAuditError(null);
    try {
      const res = await submitReviewFixPlan(reviewID, latestAudit.audit.id, approvedIDs);
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              latest_audit: {
                audit: res.audit,
                runs: res.runs,
                findings: res.findings,
              },
            }
          : prev,
      );
      syncAuditSelection({
        audit: res.audit,
        runs: res.runs,
        findings: res.findings,
      });
    } catch (err) {
      setAuditError(err instanceof Error ? err.message : "Failed to submit fix plan");
    } finally {
      setAuditBusyAction(null);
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
                `Revision ${latestRev.revision} is still a draft waiting for review summary and notes.`,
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
        ? `Revision ${review.current_revision} is still a draft waiting for review notes`
        : `Switch to revision ${review.current_revision} before approving`;
  }

  const auditStatus = latestAudit?.audit.status;
  const auditRunning =
    auditStatus === "queued" ||
    auditStatus === "reviewing" ||
    auditStatus === "rebuttal_running";
  const confirmedCount = groupedAuditFindings.filter(
    (g) => g.primary.triage_status === "confirmed",
  ).length;
  const approvedFixCount = groupedAuditFindings.filter(
    (g) => g.primary.human_decision === "approved" && !g.primary.fixed_in_revision,
  ).length;
  const canToggleFixes = Boolean(
    latestAudit &&
      groupedAuditFindings.length > 0 &&
      (auditStatus === "awaiting_human" ||
        (auditStatus === "awaiting_triage" && agentStatus === "offline")),
  );

  let auditPillLabel = "AI Review";
  let auditPillTone = "idle";
  if (auditRunning) {
    auditPillLabel = "AI Reviewing";
    auditPillTone = "running";
  } else if (auditStatus === "awaiting_triage") {
    auditPillLabel = `AI Triage (${groupedAuditFindings.length})`;
    auditPillTone = "triage";
  } else if (auditStatus === "awaiting_human") {
    auditPillLabel =
      confirmedCount > 0 ? `AI Review (${confirmedCount})` : "AI Review";
    auditPillTone = "action";
  } else if (auditStatus === "fixes_approved") {
    auditPillLabel = `Fixing (${approvedFixCount})`;
    auditPillTone = "fixing";
  } else if (auditStatus === "completed") {
    auditPillLabel = "AI Clean";
    auditPillTone = "done";
  } else if (auditStatus === "failed") {
    auditPillLabel = "AI Failed";
    auditPillTone = "failed";
  }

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
                    activeFilePath === pair.path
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
                  const findingCount = activeFindingCountByFile.get(f.path) ?? 0;
                  const isActive = activeFilePath === f.path;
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
                          {findingCount > 0 ? (
                            <span className="tree-ai-count" title="AI findings">
                              {findingCount}AI
                            </span>
                          ) : null}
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
                      activeFilePath === f.path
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
            ? "Main agent watcher connected for live answers and triage"
            : agentStatus === "replying"
              ? "Main agent is actively handling this review"
              : "No main agent watcher connected"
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
            setFocusedFindingID(null);
            setFocusedTarget(null);
            setAuditError(null);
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

      <div className="segmented" role="group" aria-label="Diff layout">
        <button
          type="button"
          className={diffLayout === "unified" ? "segmented-item active" : "segmented-item"}
          onClick={() => updateDiffLayout("unified")}
        >
          Unified
        </button>
        <button
          type="button"
          className={diffLayout === "split" ? "segmented-item active" : "segmented-item"}
          onClick={() => updateDiffLayout("split")}
        >
          Split
        </button>
      </div>

      <button
        type="button"
        className={diffShowFull ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
        onClick={() => setDiffShowFull((v) => !v)}
        title={diffShowFull ? "Collapse unchanged context lines" : "Show full files"}
      >
        <span>{diffShowFull ? "Full" : "Hunks"}</span>
      </button>

      <button
        type="button"
        className={overviewOpen ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
        onClick={() => setOverviewOpen((v) => !v)}
        title="Show review summary, test results, diagram, and general questions"
      >
        <FileText size={13} />
        <span>Overview</span>
      </button>

      <button
        type="button"
        className={`audit-trigger-pill audit-trigger-pill--${auditPillTone}`}
        onClick={() => {
          setFocusedFindingID(null);
          setAuditDrawerOpen(true);
        }}
        title="Open multi-agent AI code review status and findings"
      >
        {auditRunning ? <Loader2 size={13} className="spin" /> : <Bot size={13} />}
        <span>{auditPillLabel}</span>
        {latestAudit && latestAudit.runs.length > 0 ? (
          <span className="audit-run-dots" aria-hidden="true">
            {latestAudit.runs.map((run) => (
              <span
                key={run.reviewer}
                className={`audit-run-dot audit-run-dot--${run.status}`}
                title={`${run.reviewer}: ${run.status}`}
              />
            ))}
          </span>
        ) : null}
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
    >
      <div className="gh-review-page">
        {error ? <div className="banner-error review-banner">{error}</div> : null}

        {rev.status === "draft" ? (
          <div className="banner-warn review-banner">
            Revision {rev.revision} is still a draft snapshot waiting for review summary and notes.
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

        {latestAudit && auditStatus === "awaiting_human" ? (
          <div className="banner-info review-banner">
            <span>
              AI Review ready: {confirmedCount}{" "}
              {confirmedCount === 1 ? "confirmed finding" : "confirmed findings"} awaiting
              fix approval.
            </span>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => setAuditDrawerOpen(true)}
            >
              Review findings
            </button>
          </div>
        ) : latestAudit && auditStatus === "awaiting_triage" && agentStatus === "offline" ? (
          <div className="banner-info review-banner">
            <span>
              AI reviewers finished ({groupedAuditFindings.length} raw findings), and the
              main agent is offline. You can approve fixes directly in AI Review.
            </span>
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => setAuditDrawerOpen(true)}
            >
              Open AI Review
            </button>
          </div>
        ) : latestAudit && auditStatus === "fixes_approved" ? (
          <div className="banner-info review-banner">
            <span>
              Waiting for the main agent to fix {approvedFixCount} approved{" "}
              {approvedFixCount === 1 ? "finding" : "findings"}.
            </span>
            <button
              type="button"
              className="btn-ghost btn-sm"
              onClick={() => setAuditDrawerOpen(true)}
            >
              View checklist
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
                    <span>General question</span>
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
                        title="General questions"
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
                  label="General review question"
                  placeholder="Ask a general question about this PR..."
                  submitLabel="Post question"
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

        <GitHubDiffView
          files={filteredDiffFiles}
          allFiles={detail.files}
          symbolIndex={symbolIndex}
          revision={rev.revision}
          theme={theme}
          diffLayout={diffLayout}
          showFull={diffShowFull}
          compareMode={compareMode}
          threadsByFile={threadsByFile}
          findingsByFile={findingsByFile}
          selectedFixIDs={selectedFixIDs}
          canToggleFixes={canToggleFixes}
          replyingCommentID={agentStatus === "replying" ? replyingCommentID : 0}
          viewedBusy={viewedBusy}
          focusedTarget={focusedTarget}
          onSubmitComment={handleSubmitLineComment}
          onReply={handleReply}
          onToggleCommentStatus={handleToggleCommentStatus}
          onToggleViewed={handleToggleViewed}
          onToggleFixID={handleToggleFixID}
          onInspectFinding={handleInspectFinding}
          onJumpToFile={jumpToFile}
        />
      </div>

      <ReviewAuditDrawer
        open={auditDrawerOpen}
        auditDetail={latestAudit}
        allFiles={detail.files}
        symbolIndex={symbolIndex}
        workflowURL={detail.audit_workflow_url}
        currentRevision={rev.revision}
        revisionReady={rev.status === "ready"}
        agentStatus={agentStatus}
        theme={theme}
        selectedFixIDs={selectedFixIDs}
        focusedFindingID={focusedFindingID}
        busyAction={auditBusyAction}
        error={auditError}
        onClose={() => setAuditDrawerOpen(false)}
        onStartAudit={handleStartAudit}
        onCancelAudit={handleCancelAudit}
        onRetryReviewer={handleRetryReviewer}
        onAskFinding={handleAskFinding}
        onToggleFixID={handleToggleFixID}
        onSubmitFixPlan={handleSubmitFixPlan}
        onJumpToFinding={jumpToFinding}
        onJumpToFile={jumpToFile}
      />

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
