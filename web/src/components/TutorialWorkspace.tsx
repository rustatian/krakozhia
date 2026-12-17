import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  BookOpen,
  Check,
  CheckCircle2,
  Download,
  ExternalLink,
  Hammer,
  Loader2,
  RotateCw,
  XCircle,
} from "lucide-react";
import {
  cancelTutorial,
  createTutorialComment,
  getTutorial,
  retryTutorial,
  setTutorialStepCompleted,
  updateTutorialCommentStatus,
} from "../api";
import type { UITheme } from "../lib/highlight";
import {
  buildCrossFileSymbolIndex,
  createReconnectRefreshTracker,
  extractInlineCodeRefs,
} from "../lib/reviewUtils";
import {
  filterNotesForSlice,
  filterThreadsForSlice,
  normalizeTutorialNoteCategoryLabel,
  toReviewCommentThread,
  toReviewFiles,
  tutorialCompletionStats,
} from "../lib/tutorialUtils";
import type {
  ReviewCommentThread,
  TutorialComment,
  TutorialCommentThread,
  TutorialDetailResponse,
  TutorialFile,
  TutorialNote,
  TutorialStreamEvent,
  WorkerPresenceStatus,
} from "../types";
import { AppShell } from "./AppShell";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { ComparisonCardsBlock } from "./ComparisonCardsBlock";
import {
  GitHubDiffView,
  type DiffFileItem,
  type DiffFocusTarget,
} from "./GitHubDiffView";
import { InteractiveExplorerBlock } from "./InteractiveExplorerBlock";
import { InlineCodeText, MarkdownText } from "./MarkdownText";
import { ReviewDiagram } from "./ReviewDiagram";
import { TutorialCodeSlice } from "./TutorialCodeSlice";
import {
  btnDangerSm,
  btnEmeraldSm,
  btnGhostSm,
  btnPrimarySm,
  btnSecondarySm,
  isSafeHttpURL,
  segmentedItem,
  segmentedWrap,
  tonePill,
  type SemanticTone,
} from "./ui";

interface TutorialWorkspaceProps {
  tutorialID: string;
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  onOpenReview: (reviewID: string) => void;
}

type ViewTarget = "overview" | "sources" | number;
type CodeViewMode = "guided" | "diff" | "full";

function parseTutorialStreamEvent(raw: string): TutorialStreamEvent | null {
  try {
    return JSON.parse(raw) as TutorialStreamEvent;
  } catch {
    return null;
  }
}

function appendOrUpdateTutorialComment(
  threads: TutorialCommentThread[],
  comment: TutorialComment,
): TutorialCommentThread[] {
  if (!comment.parent_id) {
    const existing = threads.findIndex((t) => t.root.id === comment.id);
    if (existing >= 0) {
      return threads.map((t, idx) => (idx === existing ? { ...t, root: comment } : t));
    }
    return [...threads, { root: comment, replies: [] }];
  }
  return threads.map((t) => {
    if (t.root.id !== comment.parent_id) {
      return t;
    }
    const nextReplies = t.replies.some((r) => r.id === comment.id)
      ? t.replies.map((r) => (r.id === comment.id ? comment : r))
      : [...t.replies, comment];
    return {
      ...t,
      root: { ...t.root, status: comment.status },
      replies: nextReplies,
    };
  });
}

function tutorialTone(status: string): SemanticTone {
  switch (status) {
    case "ready":
      return "emerald";
    case "generating":
    case "requested":
      return "sky";
    case "failed":
      return "rose";
    default:
      return "neutral";
  }
}

const EMPTY_FINDINGS_MAP = new Map();

export function TutorialWorkspace({
  tutorialID,
  theme,
  onToggleTheme,
  onNavigate,
  onOpenReview,
}: TutorialWorkspaceProps) {
  const [detail, setDetail] = useState<TutorialDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [deleted, setDeleted] = useState(false);

  const [viewTarget, setViewTarget] = useState<ViewTarget>("overview");
  const [codeViewMode, setCodeViewMode] = useState<CodeViewMode>("guided");
  const [buildMode, setBuildMode] = useState(false);
  const [revealedFiles, setRevealedFiles] = useState<Set<string>>(() => new Set());
  const [focusedTarget, setFocusedTarget] = useState<
    (DiffFocusTarget & { stepIndex: number }) | null
  >(null);
  const [workerStatus, setWorkerStatus] = useState<WorkerPresenceStatus>("offline");
  const [replyingCommentID, setReplyingCommentID] = useState(0);
  const [actionBusy, setActionBusy] = useState(false);

  const [generalComposerOpen, setGeneralComposerOpen] = useState(false);
  const [submittingGeneral, setSubmittingGeneral] = useState(false);
  const [generalError, setGeneralError] = useState<string | null>(null);

  const detailReqSeqRef = useRef(0);
  const focusSeqRef = useRef(0);

  const loadDetail = useCallback(
    async (silent = false) => {
      const reqSeq = ++detailReqSeqRef.current;
      if (!silent) {
        setLoading(true);
        setError(null);
      }
      try {
        const data = await getTutorial(tutorialID);
        if (reqSeq !== detailReqSeqRef.current) {
          return;
        }
        setDetail(data);
        setError(null);
      } catch (err) {
        if (reqSeq !== detailReqSeqRef.current) {
          return;
        }
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load tutorial");
        }
      } finally {
        if (!silent && reqSeq === detailReqSeqRef.current) {
          setLoading(false);
        }
      }
    },
    [tutorialID],
  );

  useEffect(() => {
    setViewTarget("overview");
    setRevealedFiles(new Set());
    setFocusedTarget(null);
    setGeneralComposerOpen(false);
    setGeneralError(null);
    setReplyingCommentID(0);
    void loadDetail();
  }, [loadDetail]);

  useEffect(() => {
    setGeneralComposerOpen(false);
    setGeneralError(null);
  }, [viewTarget]);

  useEffect(() => {
    const src = new EventSource(
      `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/events`,
    );
    const reconnect = createReconnectRefreshTracker();

    const onPresence = (ev: MessageEvent) => {
      const data = parseTutorialStreamEvent(ev.data);
      if (data?.worker_status) {
        setWorkerStatus(data.worker_status);
        setReplyingCommentID(
          data.worker_status === "replying" ? (data.replying_comment_id ?? 0) : 0,
        );
      }
    };

    const onTutorialStatus = (ev: MessageEvent) => {
      const data = parseTutorialStreamEvent(ev.data);
      if (!data) {
        return;
      }
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              tutorial: {
                ...prev.tutorial,
                status:
                  (data.status as TutorialDetailResponse["tutorial"]["status"]) ??
                  prev.tutorial.status,
                status_message: data.status_message ?? prev.tutorial.status_message,
                error_message:
                  data.status === "failed"
                    ? (data.error_message ?? prev.tutorial.error_message)
                    : (data.error_message ?? ""),
              },
            }
          : prev,
      );
      if (data.status === "ready") {
        void loadDetail(true);
      }
    };

    const onStepCompleted = (ev: MessageEvent) => {
      const data = parseTutorialStreamEvent(ev.data);
      if (data?.step_index === undefined || data.completed === undefined) {
        return;
      }
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              steps: prev.steps.map((st) =>
                st.step_index === data.step_index
                  ? { ...st, completed: Boolean(data.completed) }
                  : st,
              ),
            }
          : prev,
      );
    };

    const onCommentChange = (ev: MessageEvent) => {
      const data = parseTutorialStreamEvent(ev.data);
      if (!data?.comment) {
        return;
      }
      const comment = data.comment;
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              comments: appendOrUpdateTutorialComment(prev.comments, comment),
            }
          : prev,
      );
    };

    const onDeleted = () => {
      setDeleted(true);
      src.close();
    };

    src.addEventListener("presence", onPresence as EventListener);
    src.addEventListener("tutorial.requested", onTutorialStatus as EventListener);
    src.addEventListener("tutorial.status", onTutorialStatus as EventListener);
    src.addEventListener("tutorial.cancelled", onTutorialStatus as EventListener);
    src.addEventListener("step.completed", onStepCompleted as EventListener);
    src.addEventListener("tutorial.comment.created", onCommentChange as EventListener);
    src.addEventListener("comment.replied", onCommentChange as EventListener);
    src.addEventListener("comment.status", onCommentChange as EventListener);
    src.addEventListener("tutorial.deleted", onDeleted as EventListener);
    src.onopen = () => {
      if (reconnect.onOpen()) {
        void loadDetail(true);
      }
    };
    src.onerror = () => {
      reconnect.onError();
      setWorkerStatus("offline");
      setReplyingCommentID(0);
    };

    return () => {
      src.close();
    };
  }, [tutorialID, loadDetail]);

  const activeStepIndex = typeof viewTarget === "number" ? viewTarget : null;

  const allReviewFiles = useMemo(() => {
    if (!detail) {
      return [];
    }
    const latestByPath = new Map<string, TutorialFile>();
    const orderedPaths: string[] = [];
    const sorted = [...detail.files].sort((a, b) => a.step_index - b.step_index);
    for (const tf of sorted) {
      if (activeStepIndex !== null && tf.step_index > activeStepIndex) {
        continue;
      }
      if (!latestByPath.has(tf.path)) {
        orderedPaths.push(tf.path);
      }
      latestByPath.set(tf.path, tf);
    }
    return toReviewFiles(orderedPaths.map((p) => latestByPath.get(p)!));
  }, [detail, activeStepIndex]);

  const symbolIndex = useMemo(
    () => buildCrossFileSymbolIndex(allReviewFiles),
    [allReviewFiles],
  );

  const openQuestionsByStep = useMemo(() => {
    const counts = new Map<number, number>();
    if (!detail) {
      return counts;
    }
    for (const thread of detail.comments) {
      if (thread.root.status === "open") {
        counts.set(
          thread.root.step_index,
          (counts.get(thread.root.step_index) ?? 0) + 1,
        );
      }
    }
    return counts;
  }, [detail]);

  if (deleted) {
    return (
      <AppShell
        activeSite="tutorials"
        theme={theme}
        onToggleTheme={onToggleTheme}
        onNavigate={onNavigate}
      >
        <div className="mx-auto max-w-xl px-6 py-20 text-center space-y-3">
          <AlertTriangle size={22} className="mx-auto text-[var(--accent-amber-text)]" />
          <div className="text-sm text-[var(--text-secondary)]">This tutorial was deleted.</div>
          <button
            type="button"
            className={btnPrimarySm}
            onClick={() => onNavigate("/tutorials")}
          >
            Back to tutorials
          </button>
        </div>
      </AppShell>
    );
  }

  if (loading && !detail) {
    return (
      <AppShell
        activeSite="tutorials"
        theme={theme}
        onToggleTheme={onToggleTheme}
        onNavigate={onNavigate}
      >
        <div className="flex items-center justify-center gap-2 py-20 text-[13px] text-[var(--text-secondary)]">
          <Loader2 size={16} className="animate-spin text-[var(--accent-emerald-text)]" />
          <span>Loading tutorial...</span>
        </div>
      </AppShell>
    );
  }

  if (!detail) {
    return (
      <AppShell
        activeSite="tutorials"
        theme={theme}
        onToggleTheme={onToggleTheme}
        onNavigate={onNavigate}
      >
        <div className="mx-auto max-w-xl px-6 py-20 text-center space-y-3">
          <AlertTriangle size={22} className="mx-auto text-[var(--accent-rose-text)]" />
          <div className="text-sm text-[var(--accent-rose-text)]">
            {error || "Tutorial not found."}
          </div>
          <button
            type="button"
            className={btnPrimarySm}
            onClick={() => onNavigate("/tutorials")}
          >
            Back to tutorials
          </button>
        </div>
      </AppShell>
    );
  }

  const tut = detail.tutorial;
  const steps = detail.steps;
  const stats = tutorialCompletionStats(steps);
  const currentStep =
    typeof viewTarget === "number"
      ? steps.find((s) => s.step_index === viewTarget) ?? null
      : null;

  const stepFiles: TutorialFile[] = currentStep
    ? detail.files.filter((f) => f.step_index === currentStep.step_index)
    : [];
  const stepFilesByPath = new Map<string, TutorialFile>();
  for (const tf of stepFiles) {
    stepFilesByPath.set(tf.path, tf);
  }
  const stepNotes = currentStep
    ? detail.notes.filter((n) => n.step_index === currentStep.step_index)
    : [];
  const stepThreads = currentStep
    ? detail.comments.filter((c) => c.root.step_index === currentStep.step_index)
    : [];
  const stepGeneralThreads = stepThreads.filter(
    (c) => c.root.side === "general" || !c.root.file_path,
  );
  const overviewGeneralThreads = detail.comments.filter(
    (c) => c.root.step_index === 0 && (c.root.side === "general" || !c.root.file_path),
  );
  const activeReplyingCommentID = workerStatus === "replying" ? replyingCommentID : 0;
  const activeArchiveStep = currentStep
    ? currentStep.step_index
    : steps.length > 0
      ? steps[steps.length - 1].step_index
      : 0;

  function navigateToTarget(next: ViewTarget) {
    setFocusedTarget(null);
    setViewTarget(next);
    window.scrollTo({ top: 0 });
  }

  function jumpToStepFile(filePath: string) {
    if (!detail) {
      return;
    }
    let matchStep: number | null =
      currentStep && stepFilesByPath.has(filePath) ? currentStep.step_index : null;
    if (matchStep === null) {
      const matching = detail.files
        .filter((f) => f.path === filePath)
        .sort((a, b) => a.step_index - b.step_index);
      if (matching.length === 0) {
        return;
      }
      if (currentStep) {
        const atOrBefore = matching.filter((f) => f.step_index <= currentStep.step_index);
        matchStep =
          atOrBefore.length > 0
            ? atOrBefore[atOrBefore.length - 1].step_index
            : matching[0].step_index;
      } else {
        matchStep = matching[matching.length - 1].step_index;
      }
    }
    if (viewTarget !== matchStep) {
      setViewTarget(matchStep);
    }
    setCodeViewMode("diff");
    focusSeqRef.current += 1;
    setFocusedTarget({ filePath, seq: focusSeqRef.current, stepIndex: matchStep });
  }

  function handleToggleRevealFile(filePath: string) {
    if (!currentStep) {
      return;
    }
    const key = `${currentStep.step_index}:${filePath}`;
    setRevealedFiles((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  }

  async function handleRetry() {
    setActionBusy(true);
    try {
      const updated = await retryTutorial(tutorialID);
      setDetail((prev) => (prev ? { ...prev, tutorial: updated } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to retry tutorial");
    } finally {
      setActionBusy(false);
    }
  }

  async function handleCancel() {
    setActionBusy(true);
    try {
      const updated = await cancelTutorial(tutorialID);
      setDetail((prev) => (prev ? { ...prev, tutorial: updated } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to cancel tutorial");
    } finally {
      setActionBusy(false);
    }
  }

  async function handleToggleStepCompleted(stepIndex: number, completed: boolean) {
    try {
      const updated = await setTutorialStepCompleted(tutorialID, stepIndex, completed);
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              steps: prev.steps.map((s) =>
                s.step_index === stepIndex ? { ...s, completed: updated.completed } : s,
              ),
            }
          : prev,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update step completion");
    }
  }

  async function handleCreateFileQuestion(
    stepIndex: number,
    filePath: string,
    side: "file" | "before" | "after",
    startLine: number,
    endLine: number,
    body: string,
  ) {
    const created = await createTutorialComment(tutorialID, {
      step_index: stepIndex,
      file_path: filePath,
      side,
      start_line: startLine,
      end_line: endLine,
      body,
    });
    setDetail((prev) =>
      prev
        ? { ...prev, comments: appendOrUpdateTutorialComment(prev.comments, created) }
        : prev,
    );
  }

  async function handleCreateGeneralQuestion(stepIndex: number, body: string) {
    setSubmittingGeneral(true);
    setGeneralError(null);
    try {
      const created = await createTutorialComment(tutorialID, {
        step_index: stepIndex,
        side: "general",
        body,
      });
      setDetail((prev) =>
        prev
          ? { ...prev, comments: appendOrUpdateTutorialComment(prev.comments, created) }
          : prev,
      );
      setGeneralComposerOpen(false);
    } catch (err) {
      setGeneralError(err instanceof Error ? err.message : "Failed to save question");
      throw err;
    } finally {
      setSubmittingGeneral(false);
    }
  }

  async function handleReply(parentID: number, body: string) {
    const parentThread = detail?.comments.find((c) => c.root.id === parentID);
    const created = await createTutorialComment(tutorialID, {
      step_index: parentThread?.root.step_index ?? (currentStep?.step_index ?? 0),
      parent_id: parentID,
      body,
    });
    setDetail((prev) =>
      prev
        ? { ...prev, comments: appendOrUpdateTutorialComment(prev.comments, created) }
        : prev,
    );
  }

  async function handleToggleCommentStatus(
    commentID: number,
    nextStatus: "resolved" | "open",
  ) {
    const updated = await updateTutorialCommentStatus(tutorialID, commentID, nextStatus);
    setDetail((prev) =>
      prev
        ? { ...prev, comments: appendOrUpdateTutorialComment(prev.comments, updated) }
        : prev,
    );
  }

  const sidebarContent = (
    <div className="space-y-3">
      {stats.total > 0 ? (
        <div className="space-y-1.5 px-1">
          <div className="flex items-center justify-between text-[11px] text-[var(--text-muted)]">
            <span>Progress</span>
            <span className="font-mono tabular-nums">
              {stats.completed}/{stats.total} ({stats.percent}%)
            </span>
          </div>
          <div className="h-1 w-full overflow-hidden rounded-full bg-[var(--bg-elevated)]">
            <div
              className="h-full bg-[var(--accent-emerald)] transition-[width] duration-200"
              style={{ width: `${stats.percent}%` }}
            />
          </div>
        </div>
      ) : null}

      <nav className="space-y-0.5" aria-label="Tutorial outline">
        <button
          type="button"
          className={[
            "flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs font-medium transition-colors duration-150",
            viewTarget === "overview"
              ? "bg-[var(--bg-elevated)] text-[var(--text-primary)]"
              : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)]/60 hover:text-[var(--text-primary)]",
          ].join(" ")}
          onClick={() => navigateToTarget("overview")}
        >
          <BookOpen size={13} />
          <span>Overview</span>
        </button>

        {steps.map((step) => {
          const active = viewTarget === step.step_index;
          const qCount = openQuestionsByStep.get(step.step_index) ?? 0;
          return (
            <button
              key={step.step_index}
              type="button"
              className={[
                "flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left text-xs transition-colors duration-150",
                active
                  ? "bg-[var(--bg-elevated)] text-[var(--text-primary)] font-medium"
                  : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)]/60 hover:text-[var(--text-primary)]",
              ].join(" ")}
              onClick={() => navigateToTarget(step.step_index)}
            >
              <span className="flex min-w-0 items-center gap-2">
                {step.completed ? (
                  <CheckCircle2
                    size={13}
                    className="shrink-0 text-[var(--accent-emerald-text)]"
                  />
                ) : (
                  <span className="w-4 shrink-0 font-mono text-[11px] text-[var(--text-muted)]">
                    {step.step_index}.
                  </span>
                )}
                <span className="truncate">{step.title}</span>
              </span>
              {qCount > 0 ? (
                <span className="rounded bg-[var(--accent-sky-bg)] px-1 font-mono text-[10px] text-[var(--accent-sky-text)]">
                  {qCount}q
                </span>
              ) : null}
            </button>
          );
        })}

        {tut.sources && tut.sources.length > 0 ? (
          <button
            type="button"
            className={[
              "flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1.5 text-left text-xs font-medium transition-colors duration-150",
              viewTarget === "sources"
                ? "bg-[var(--bg-elevated)] text-[var(--text-primary)]"
                : "text-[var(--text-secondary)] hover:bg-[var(--bg-elevated)]/60 hover:text-[var(--text-primary)]",
            ].join(" ")}
            onClick={() => navigateToTarget("sources")}
          >
            <span>Primary sources</span>
            <span className="font-mono text-[11px] text-[var(--text-muted)]">
              {tut.sources.length}
            </span>
          </button>
        ) : null}
      </nav>
    </div>
  );

  // Build GitHubDiffView items, notes, reveal state, and threads for Diff / Full code modes.
  const stepDiffItems: DiffFileItem[] = stepFiles.map((tf) => ({
    path: tf.path,
    changeType: tf.change_type,
    addedLines: tf.added_lines,
    deletedLines: tf.deleted_lines,
    beforeContent: tf.before_content ?? "",
    afterContent: tf.after_content ?? "",
    fileRecord: null,
    isUnchangedInCompare: false,
  }));

  const stepThreadsByFile = new Map<string, ReviewCommentThread[]>();
  for (const t of stepThreads) {
    if (!t.root.file_path || t.root.side === "general") {
      continue;
    }
    const list = stepThreadsByFile.get(t.root.file_path) ?? [];
    list.push(toReviewCommentThread(t));
    stepThreadsByFile.set(t.root.file_path, list);
  }

  const stepNotesByFile = new Map<string, TutorialNote[]>();
  for (const note of stepNotes) {
    const list = stepNotesByFile.get(note.file_path) ?? [];
    list.push(note);
    stepNotesByFile.set(note.file_path, list);
  }

  const stepRevealedFiles = new Set<string>();
  if (currentStep) {
    const prefix = `${currentStep.step_index}:`;
    for (const key of revealedFiles) {
      if (key.startsWith(prefix)) {
        stepRevealedFiles.add(key.slice(prefix.length));
      }
    }
  }

  const guidedSections = currentStep?.sections ?? [];
  const activeStepFocus =
    focusedTarget && currentStep && focusedTarget.stepIndex === currentStep.step_index
      ? focusedTarget
      : null;

  const guidedRenderData = (() => {
    if (!currentStep || codeViewMode !== "guided" || guidedSections.length === 0) {
      return null;
    }
    const coveredFiles = new Set<string>();
    const coveredNoteIDs = new Set<number>();
    const items = guidedSections.map((sec) => {
      const tf = sec.file_path ? (stepFilesByPath.get(sec.file_path) ?? null) : null;
      const fileNotes = sec.file_path ? (stepNotesByFile.get(sec.file_path) ?? []) : [];
      const sliceNotes =
        sec.file_path && sec.start_line && sec.end_line
          ? filterNotesForSlice(
              fileNotes,
              currentStep.step_index,
              sec.file_path,
              sec.start_line,
              sec.end_line,
            )
          : [];
      const sliceThreads =
        sec.file_path && sec.start_line && sec.end_line
          ? filterThreadsForSlice(
              stepThreads,
              currentStep.step_index,
              sec.file_path,
              sec.start_line,
              sec.end_line,
            )
          : [];
      if (sec.file_path) {
        coveredFiles.add(sec.file_path);
        for (const n of sliceNotes) {
          coveredNoteIDs.add(n.id);
        }
      }
      return { sec, tf, sliceNotes, sliceThreads };
    });
    return {
      items,
      uncoveredStepDiffItems: stepDiffItems.filter((item) => !coveredFiles.has(item.path)),
      extraGuidedNotes: stepNotes.filter(
        (n) => coveredFiles.has(n.file_path) && !coveredNoteIDs.has(n.id),
      ),
    };
  })();

  return (
    <AppShell
      activeSite="tutorials"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      sidebarTitle="Tutorial steps"
      sidebarBadge={`${stats.completed}/${stats.total}`}
      sidebarContent={sidebarContent}
    >
      <div className="mx-auto max-w-5xl px-4 sm:px-6 py-6 space-y-6">
        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        <header className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1.5 min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h1 className="text-lg font-semibold tracking-tight text-[var(--text-primary)]">
                {tut.title}
              </h1>
              <span className={tonePill(tutorialTone(tut.status))}>{tut.status}</span>
              {workerStatus !== "offline" ? (
                <span className={tonePill("emerald")}>Worker {workerStatus}</span>
              ) : null}
            </div>
            <div className="flex flex-wrap items-center gap-2 text-xs text-[var(--text-secondary)]">
              <span className="font-mono">{tut.project}</span>
              {tut.review_id ? (
                <button
                  type="button"
                  className="text-[var(--accent-emerald-text)] hover:underline"
                  onClick={() => onOpenReview(tut.review_id!)}
                >
                  Open source review
                </button>
              ) : null}
              {tut.status === "ready" ? (
                <a
                  href={`/tutorials/api/tutorials/${encodeURIComponent(tut.id)}/archive.tar.gz?step=${activeArchiveStep}`}
                  download
                  className="inline-flex items-center gap-1 text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                >
                  <Download size={12} />
                  <span>Download archive (.tar.gz)</span>
                </a>
              ) : null}
            </div>
            {tut.subtitle ? (
              <p className="text-[13px] text-[var(--text-secondary)]">{tut.subtitle}</p>
            ) : null}
            {tut.focus_prompt ? (
              <p className="text-xs text-[var(--text-muted)]">
                <strong className="font-medium text-[var(--text-secondary)]">Focus: </strong>
                {tut.focus_prompt}
              </p>
            ) : null}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {tut.status === "ready" ? (
              <button
                type="button"
                className={
                  buildMode
                    ? `${btnSecondarySm} border-[var(--accent-emerald-border)] text-[var(--accent-emerald-text)]`
                    : btnSecondarySm
                }
                onClick={() => setBuildMode((v) => !v)}
              >
                <Hammer size={12} />
                <span>{buildMode ? "Build mode on" : "Build mode"}</span>
              </button>
            ) : null}
            {tut.status === "failed" || tut.status === "cancelled" ? (
              <button
                type="button"
                className={btnSecondarySm}
                disabled={actionBusy}
                onClick={() => void handleRetry()}
              >
                <RotateCw size={12} />
                <span>Retry</span>
              </button>
            ) : null}
            {tut.status === "requested" || tut.status === "generating" ? (
              <button
                type="button"
                className={btnDangerSm}
                disabled={actionBusy}
                onClick={() => void handleCancel()}
              >
                <XCircle size={12} />
                <span>Cancel</span>
              </button>
            ) : null}
          </div>
        </header>

        {tut.status === "requested" || tut.status === "generating" ? (
          <section className="rounded-xl border border-[var(--accent-sky-border)] bg-[var(--accent-sky-bg)] p-4 flex items-center gap-3 text-[13px] text-[var(--accent-sky-text)]">
            <Loader2 size={16} className="animate-spin shrink-0" />
            <span>
              {tut.status_message || "Generating compiler-verified tutorial steps on workstation worker..."}
            </span>
          </section>
        ) : tut.status === "failed" && tut.error_message ? (
          <section className="rounded-xl border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] p-4 text-[13px] text-[var(--accent-rose-text)]">
            {tut.error_message}
          </section>
        ) : null}

        {viewTarget === "overview" ? (
          <div className="space-y-5">
            {tut.overview_md ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5">
                <MarkdownText text={tut.overview_md} />
              </section>
            ) : null}

            {tut.scope &&
            ((tut.scope.included && tut.scope.included.length > 0) ||
              (tut.scope.omitted && tut.scope.omitted.length > 0)) ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-4">
                <div className="space-y-0.5">
                  <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                    20-30% Scope Budget
                  </h2>
                  <p className="text-xs text-[var(--text-secondary)]">
                    Core mechanics built in this runnable project versus production details omitted from the walkthrough.
                  </p>
                </div>

                <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
                  {tut.scope.included && tut.scope.included.length > 0 ? (
                    <div className="space-y-2.5">
                      <h3 className="text-xs font-semibold text-[var(--accent-emerald-text)]">
                        Implemented in tutorial ({tut.scope.included.length})
                      </h3>
                      <div className="space-y-2">
                        {tut.scope.included.map((item, idx) => (
                          <div
                            key={`${item.title}-${idx}`}
                            className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3 space-y-1.5"
                          >
                            <div className="text-[13px] font-medium text-[var(--text-primary)]">
                              <InlineCodeText text={item.title} />
                            </div>
                            <MarkdownText text={item.summary} />
                            {item.files && item.files.length > 0 ? (
                              <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                                {item.files.map((fp) => (
                                  <button
                                    key={fp}
                                    type="button"
                                    className="rounded border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[11px] text-[var(--accent-emerald-text)] hover:border-[var(--border-strong)] transition-colors duration-150"
                                    onClick={() => jumpToStepFile(fp)}
                                  >
                                    {fp}
                                  </button>
                                ))}
                              </div>
                            ) : null}
                          </div>
                        ))}
                      </div>
                    </div>
                  ) : null}

                  {tut.scope.omitted && tut.scope.omitted.length > 0 ? (
                    <div className="space-y-2.5">
                      <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                        Omitted from standalone build ({tut.scope.omitted.length})
                      </h3>
                      <div className="space-y-2">
                        {tut.scope.omitted.map((item, idx) => {
                          const explicitRefs =
                            item.review_file_path && item.snippet
                              ? [
                                  {
                                    file_path: item.review_file_path,
                                    start_line: item.review_start_line ?? 1,
                                    end_line: item.review_end_line ?? item.review_start_line ?? 1,
                                    snippet: item.snippet,
                                  },
                                ]
                              : undefined;
                          const refs = explicitRefs
                            ? extractInlineCodeRefs(item.reason, allReviewFiles, explicitRefs, {
                                symbolIndex,
                              })
                            : [];
                          return (
                            <div
                              key={`${item.title}-${idx}`}
                              className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3 space-y-1.5"
                            >
                              <div className="flex flex-wrap items-center justify-between gap-2">
                                <span className="text-[13px] font-medium text-[var(--text-primary)]">
                                  <InlineCodeText text={item.title} />
                                </span>
                                {tut.review_id ? (
                                  <button
                                    type="button"
                                    className="text-[11px] text-[var(--accent-emerald-text)] hover:underline"
                                    onClick={() => onOpenReview(tut.review_id!)}
                                  >
                                    View in PR
                                  </button>
                                ) : null}
                              </div>
                              <MarkdownText text={item.reason} />
                              {item.review_file_path && !item.snippet ? (
                                <div className="font-mono text-[11px] text-[var(--text-muted)]">
                                  {item.review_file_path}
                                  {item.review_start_line ? `:${item.review_start_line}` : ""}
                                  {item.review_end_line &&
                                  item.review_end_line !== item.review_start_line
                                    ? `-${item.review_end_line}`
                                    : ""}
                                </div>
                              ) : null}
                              {refs.length > 0 ? (
                                <CodeReferenceChips
                                  refs={refs}
                                  theme={theme}
                                  onJumpToFile={jumpToStepFile}
                                />
                              ) : null}
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  ) : null}
                </div>
              </section>
            ) : null}

            {tut.diagram ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5">
                <ReviewDiagram
                  diagram={tut.diagram}
                  allFiles={allReviewFiles}
                  symbolIndex={symbolIndex}
                  theme={theme}
                  onJumpToFile={jumpToStepFile}
                />
              </section>
            ) : null}

            {steps.length > 0 ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-3">
                <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                  Walkthrough steps ({steps.length})
                </h2>
                <div className="space-y-2">
                  {steps.map((st) => (
                    <button
                      key={st.step_index}
                      type="button"
                      className="flex w-full items-center justify-between gap-3 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-3.5 py-2.5 text-left hover:border-[var(--border-strong)] transition-colors duration-150"
                      onClick={() => navigateToTarget(st.step_index)}
                    >
                      <div className="space-y-0.5">
                        <div className="text-[13px] font-medium text-[var(--text-primary)]">
                          Step {st.step_index}: {st.title}
                        </div>
                        {st.summary_md ? (
                          <div className="text-xs text-[var(--text-secondary)] line-clamp-2">
                            <InlineCodeText text={st.summary_md} />
                          </div>
                        ) : null}
                      </div>
                      {st.completed ? (
                        <span className={tonePill("emerald")}>Done</span>
                      ) : (
                        <span className={tonePill("neutral")}>Start</span>
                      )}
                    </button>
                  ))}
                </div>
              </section>
            ) : null}

            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                  General questions
                </h2>
                <button
                  type="button"
                  className={btnGhostSm}
                  onClick={() => setGeneralComposerOpen((v) => !v)}
                >
                  Ask general question
                </button>
              </div>
              {generalComposerOpen ? (
                <CommentComposer
                  label="General question · Overview"
                  placeholder="Ask a general question about this tutorial..."
                  submitLabel="Post question"
                  submittingLabel="Posting..."
                  submitting={submittingGeneral}
                  error={generalError}
                  onSubmit={(body) => handleCreateGeneralQuestion(0, body)}
                  onCancel={() => {
                    setGeneralComposerOpen(false);
                    setGeneralError(null);
                  }}
                />
              ) : null}
              {overviewGeneralThreads.length > 0 ? (
                <div className="space-y-2.5">
                  {overviewGeneralThreads.map((t) => (
                    <CommentThreadCard
                      key={`overview-${t.root.id}`}
                      thread={toReviewCommentThread(t)}
                      currentRevision={0}
                      revisionLabelPrefix="Step"
                      allFiles={allReviewFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      agentReplying={activeReplyingCommentID === t.root.id}
                      onReply={handleReply}
                      onToggleStatus={handleToggleCommentStatus}
                      onJumpToFile={jumpToStepFile}
                    />
                  ))}
                </div>
              ) : !generalComposerOpen ? (
                <p className="text-xs text-[var(--text-muted)]">No general questions yet.</p>
              ) : null}
            </section>
          </div>
        ) : viewTarget === "sources" ? (
          <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-4">
            <h2 className="text-base font-semibold text-[var(--text-primary)]">Primary sources</h2>
            <div className="space-y-4">
              {(tut.sources ?? []).map((grp, gIdx) => (
                <div key={gIdx} className="space-y-2">
                  <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                    {grp.group}
                  </h3>
                  <div className="space-y-2">
                    {grp.links.map((src, lIdx) => (
                      <div
                        key={lIdx}
                        className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3.5 space-y-1"
                      >
                        {src.url && isSafeHttpURL(src.url) ? (
                          <a
                            href={src.url}
                            target="_blank"
                            rel="noopener noreferrer"
                            className="inline-flex items-center gap-1 text-[13px] font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                          >
                            <span>{src.title}</span>
                            <ExternalLink size={12} />
                          </a>
                        ) : (
                          <span className="text-[13px] font-medium text-[var(--text-primary)]">
                            {src.title}
                          </span>
                        )}
                        {src.note ? (
                          <p className="text-xs text-[var(--text-secondary)]">{src.note}</p>
                        ) : null}
                      </div>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          </section>
        ) : currentStep ? (
          <div key={`step-${currentStep.step_index}`} className="space-y-5">
            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h2 className="text-base font-semibold text-[var(--text-primary)]">
                  Step {currentStep.step_index}: {currentStep.title}
                </h2>
                <div className={segmentedWrap} role="tablist" aria-label="Step code display">
                  {(["guided", "diff", "full"] as const).map((m) => (
                    <button
                      key={m}
                      type="button"
                      role="tab"
                      aria-selected={codeViewMode === m}
                      className={segmentedItem(codeViewMode === m)}
                      onClick={() => {
                        setFocusedTarget(null);
                        setCodeViewMode(m);
                      }}
                    >
                      {m === "guided" ? "Guided" : m === "diff" ? "Diff" : "Full files"}
                    </button>
                  ))}
                </div>
              </div>
              {currentStep.summary_md ? <MarkdownText text={currentStep.summary_md} /> : null}
              {currentStep.visuals && currentStep.visuals.length > 0 ? (
                <div className="space-y-4 pt-1">
                  {currentStep.visuals.map((vis, vIdx) => (
                    <div key={`${currentStep.step_index}-v-${vIdx}`}>
                      {vis.kind === "diagram" && vis.diagram ? (
                        <ReviewDiagram
                          diagram={vis.diagram}
                          allFiles={allReviewFiles}
                          symbolIndex={symbolIndex}
                          theme={theme}
                          onJumpToFile={jumpToStepFile}
                        />
                      ) : vis.kind === "comparison" && vis.cards ? (
                        <ComparisonCardsBlock
                          title={vis.title}
                          subtitle={vis.subtitle}
                          cards={vis.cards}
                        />
                      ) : vis.kind === "explorer" && vis.explorer ? (
                        <InteractiveExplorerBlock
                          title={vis.title}
                          subtitle={vis.subtitle}
                          explorer={vis.explorer}
                        />
                      ) : null}
                    </div>
                  ))}
                </div>
              ) : null}
            </section>

            {guidedRenderData ? (
              <div className="space-y-4">
                {guidedRenderData.items.map(({ sec, tf, sliceNotes, sliceThreads }, idx) => (
                  <section
                    key={`${currentStep.step_index}-${sec.id || idx}`}
                    className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-3"
                  >
                    {sec.title ? (
                      <h3 className="text-sm font-semibold text-[var(--text-primary)]">
                        <InlineCodeText text={sec.title} />
                      </h3>
                    ) : null}
                    {sec.intro_md ? <MarkdownText text={sec.intro_md} /> : null}
                    {sec.command ? (
                      <pre className="md-code-block">
                        <code>{sec.command}</code>
                      </pre>
                    ) : null}
                    {sec.hint_md ? (
                      <details
                        open={buildMode}
                        className="rounded-lg border border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)]/50 p-3"
                      >
                        <summary className="cursor-pointer text-xs font-medium text-[var(--accent-amber-text)]">
                          Build hint
                        </summary>
                        <div className="mt-2">
                          <MarkdownText text={sec.hint_md} />
                        </div>
                      </details>
                    ) : null}
                    <TutorialCodeSlice
                      section={sec}
                      file={tf}
                      notes={sliceNotes}
                      threads={sliceThreads}
                      allFiles={allReviewFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      buildMode={buildMode}
                      replyingCommentID={activeReplyingCommentID}
                      onCreateQuestion={(fp, start, end, body) =>
                        handleCreateFileQuestion(
                          currentStep.step_index,
                          fp,
                          "after",
                          start,
                          end,
                          body,
                        )
                      }
                      onReply={handleReply}
                      onToggleCommentStatus={handleToggleCommentStatus}
                      onJumpToFile={jumpToStepFile}
                    />
                    {sec.after_md ? <MarkdownText text={sec.after_md} /> : null}
                    {sec.callouts && sec.callouts.length > 0 ? (
                      <div className="space-y-2">
                        {sec.callouts.map((c, cIdx) => (
                          <div
                            key={cIdx}
                            className="rounded-lg border border-[var(--border-subtle)] border-l-[3px] border-l-amber-400 bg-[var(--bg-canvas)] p-3 space-y-1"
                          >
                            <div className="text-xs font-semibold text-[var(--text-primary)]">
                              {c.title}
                            </div>
                            <MarkdownText text={c.body_md} />
                          </div>
                        ))}
                      </div>
                    ) : null}
                  </section>
                ))}

                {guidedRenderData.extraGuidedNotes.length > 0 ? (
                  <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-2.5">
                    <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                      Additional step notes ({guidedRenderData.extraGuidedNotes.length})
                    </h3>
                    {guidedRenderData.extraGuidedNotes.map((note) => {
                      const refs = extractInlineCodeRefs(
                        note.body_md,
                        allReviewFiles,
                        note.references,
                        { currentFilePath: note.file_path, symbolIndex },
                      );
                      return (
                        <div
                          key={note.id}
                          className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3 space-y-1.5"
                        >
                          <div className="flex flex-wrap items-center gap-2 text-xs">
                            <span className={tonePill("emerald")}>
                              {normalizeTutorialNoteCategoryLabel(note.category)}
                            </span>
                            <button
                              type="button"
                              className="font-mono text-[11px] text-[var(--accent-emerald-text)] hover:underline"
                              onClick={() => jumpToStepFile(note.file_path)}
                            >
                              {note.file_path}:L{note.start_line}
                              {note.end_line > note.start_line ? `-${note.end_line}` : ""}
                            </button>
                          </div>
                          <MarkdownText text={note.body_md} />
                          <CodeReferenceChips
                            refs={refs}
                            theme={theme}
                            onJumpToFile={jumpToStepFile}
                          />
                        </div>
                      );
                    })}
                  </section>
                ) : null}

                {guidedRenderData.uncoveredStepDiffItems.length > 0 ? (
                  <div className="space-y-2.5">
                    <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                      Other changed files in Step {currentStep.step_index} (
                      {guidedRenderData.uncoveredStepDiffItems.length})
                    </h3>
                    <GitHubDiffView
                      files={guidedRenderData.uncoveredStepDiffItems}
                      allFiles={allReviewFiles}
                      symbolIndex={symbolIndex}
                      revision={currentStep.step_index}
                      revisionLabelPrefix="Step"
                      theme={theme}
                      diffLayout="unified"
                      showFull={false}
                      compareMode={false}
                      buildMode={buildMode}
                      revealedFiles={stepRevealedFiles}
                      onToggleRevealFile={handleToggleRevealFile}
                      threadsByFile={stepThreadsByFile}
                      findingsByFile={EMPTY_FINDINGS_MAP}
                      notesByFile={stepNotesByFile}
                      replyingCommentID={activeReplyingCommentID}
                      focusedTarget={activeStepFocus}
                      onSubmitComment={(fp, side, start, end, body) =>
                        handleCreateFileQuestion(currentStep.step_index, fp, side, start, end, body)
                      }
                      onReply={handleReply}
                      onToggleCommentStatus={handleToggleCommentStatus}
                      onJumpToFile={jumpToStepFile}
                    />
                  </div>
                ) : null}
              </div>
            ) : stepDiffItems.length > 0 ? (
              <GitHubDiffView
                files={stepDiffItems}
                allFiles={allReviewFiles}
                symbolIndex={symbolIndex}
                revision={currentStep.step_index}
                revisionLabelPrefix="Step"
                theme={theme}
                diffLayout="unified"
                showFull={codeViewMode === "full"}
                plainFileMode={codeViewMode === "full"}
                compareMode={false}
                buildMode={buildMode}
                revealedFiles={stepRevealedFiles}
                onToggleRevealFile={handleToggleRevealFile}
                threadsByFile={stepThreadsByFile}
                findingsByFile={EMPTY_FINDINGS_MAP}
                notesByFile={stepNotesByFile}
                replyingCommentID={activeReplyingCommentID}
                focusedTarget={activeStepFocus}
                onSubmitComment={(fp, side, start, end, body) =>
                  handleCreateFileQuestion(currentStep.step_index, fp, side, start, end, body)
                }
                onReply={handleReply}
                onToggleCommentStatus={handleToggleCommentStatus}
                onJumpToFile={jumpToStepFile}
              />
            ) : null}

            {currentStep.checks && currentStep.checks.length > 0 ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-2.5">
                <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                  Verification checks
                </h3>
                {currentStep.checks.map((chk, idx) => (
                  <div
                    key={idx}
                    className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3 space-y-1.5"
                  >
                    <div className="flex flex-wrap items-center gap-2">
                      <span className={tonePill(chk.passed ? "emerald" : "rose")}>
                        {chk.passed ? "PASS" : "FAIL"}
                      </span>
                      <code className="font-mono text-xs text-[var(--text-primary)]">
                        {chk.command}
                      </code>
                    </div>
                    {chk.output_excerpt ? (
                      <pre className="max-h-40 overflow-auto font-mono text-[11px] text-[var(--text-secondary)]">
                        {chk.output_excerpt}
                      </pre>
                    ) : null}
                  </div>
                ))}
              </section>
            ) : null}

            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <h3 className="text-sm font-semibold text-[var(--text-primary)]">
                  Step {currentStep.step_index} questions
                </h3>
                <button
                  type="button"
                  className={btnGhostSm}
                  onClick={() => setGeneralComposerOpen((v) => !v)}
                >
                  Ask step question
                </button>
              </div>
              {generalComposerOpen ? (
                <CommentComposer
                  label={`Ask about Step ${currentStep.step_index}`}
                  placeholder="Ask a question about this step..."
                  submitLabel="Post question"
                  submittingLabel="Posting..."
                  submitting={submittingGeneral}
                  error={generalError}
                  onSubmit={(body) => handleCreateGeneralQuestion(currentStep.step_index, body)}
                  onCancel={() => {
                    setGeneralComposerOpen(false);
                    setGeneralError(null);
                  }}
                />
              ) : null}
              {stepGeneralThreads.length > 0 ? (
                <div className="space-y-2.5">
                  {stepGeneralThreads.map((t) => (
                    <CommentThreadCard
                      key={`${currentStep.step_index}-${t.root.id}`}
                      thread={toReviewCommentThread(t)}
                      currentRevision={currentStep.step_index}
                      revisionLabelPrefix="Step"
                      allFiles={allReviewFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      agentReplying={activeReplyingCommentID === t.root.id}
                      onReply={handleReply}
                      onToggleStatus={handleToggleCommentStatus}
                      onJumpToFile={jumpToStepFile}
                    />
                  ))}
                </div>
              ) : null}
            </section>

            <div className="flex items-center justify-between gap-2 pt-2">
              <button
                type="button"
                className={btnSecondarySm}
                onClick={() => {
                  const idx = steps.findIndex(
                    (s) => s.step_index === currentStep.step_index,
                  );
                  navigateToTarget(idx <= 0 ? "overview" : steps[idx - 1].step_index);
                }}
              >
                Previous
              </button>

              <button
                type="button"
                className={currentStep.completed ? btnEmeraldSm : btnSecondarySm}
                onClick={() =>
                  void handleToggleStepCompleted(
                    currentStep.step_index,
                    !currentStep.completed,
                  )
                }
              >
                <Check size={12} />
                <span>{currentStep.completed ? "Completed" : "Mark step done"}</span>
              </button>

              {(() => {
                const idx = steps.findIndex((s) => s.step_index === currentStep.step_index);
                if (idx >= 0 && idx + 1 < steps.length) {
                  const nextStep = steps[idx + 1];
                  return (
                    <button
                      type="button"
                      className={btnPrimarySm}
                      onClick={() => navigateToTarget(nextStep.step_index)}
                    >
                      Next: Step {nextStep.step_index}
                    </button>
                  );
                }
                if (tut.sources && tut.sources.length > 0) {
                  return (
                    <button
                      type="button"
                      className={btnPrimarySm}
                      onClick={() => navigateToTarget("sources")}
                    >
                      Primary sources
                    </button>
                  );
                }
                return <span />;
              })()}
            </div>
          </div>
        ) : null}
      </div>
    </AppShell>
  );
}
