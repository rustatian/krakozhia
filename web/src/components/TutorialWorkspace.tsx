import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  BookOpen,
  Check,
  CheckCircle2,
  Download,
  ExternalLink,
  Hammer,
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  RotateCw,
  Sun,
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
import { buildCrossFileSymbolIndex } from "../lib/reviewUtils";
import {
  filterNotesForSlice,
  filterThreadsForSlice,
  normalizeTutorialNoteCategoryLabel,
  toReviewCommentThread,
  toReviewFiles,
  toReviewWhyNote,
  tutorialCompletionStats,
} from "../lib/tutorialUtils";
import type {
  TutorialComment,
  TutorialCommentThread,
  TutorialDetailResponse,
  TutorialFile,
  TutorialStreamEvent,
  WorkerPresenceStatus,
} from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { ComparisonCardsBlock } from "./ComparisonCardsBlock";
import { FileReviewSection, type DraftSelection } from "./FileReviewSection";
import { InteractiveExplorerBlock } from "./InteractiveExplorerBlock";
import { InlineCodeText, MarkdownText } from "./MarkdownText";
import { ReviewDiagram } from "./ReviewDiagram";
import { TutorialCodeSlice } from "./TutorialCodeSlice";

interface TutorialWorkspaceProps {
  tutorialID: string;
  theme: "dark" | "light";
  onToggleTheme: () => void;
  onNavigateList: () => void;
  onOpenReview: (reviewID: string) => void;
}

type ViewTarget = "overview" | "sources" | number;
type CodeViewMode = "guided" | "diff" | "full";

const STATUS_DISPLAY: Record<string, string> = {
  requested: "Requested",
  generating: "Generating",
  ready: "Ready",
  failed: "Failed",
  cancelled: "Cancelled",
};

function parseTutorialStreamEvent(raw: string): TutorialStreamEvent | null {
  try {
    return JSON.parse(raw) as TutorialStreamEvent;
  } catch {
    return null;
  }
}

function isSafeHttpURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function appendOrUpdateTutorialComment(
  threads: TutorialCommentThread[],
  comment: TutorialComment,
): TutorialCommentThread[] {
  if (!comment.parent_id) {
    const existing = threads.findIndex((t) => t.root.id === comment.id);
    if (existing >= 0) {
      return threads.map((t, idx) =>
        idx === existing ? { ...t, root: comment } : t,
      );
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

export function TutorialWorkspace({
  tutorialID,
  theme,
  onToggleTheme,
  onNavigateList,
  onOpenReview,
}: TutorialWorkspaceProps) {
  const [detail, setDetail] = useState<TutorialDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [deleted, setDeleted] = useState(false);

  const [viewTarget, setViewTarget] = useState<ViewTarget>("overview");
  const [codeViewMode, setCodeViewMode] = useState<CodeViewMode>("guided");
  const [buildMode, setBuildMode] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [sidebarWidth, setSidebarWidth] = useState(280);
  const [workerStatus, setWorkerStatus] = useState<WorkerPresenceStatus>("offline");
  const [replyingCommentID, setReplyingCommentID] = useState(0);
  const [actionBusy, setActionBusy] = useState(false);

  const [generalComposerOpen, setGeneralComposerOpen] = useState(false);
  const [submittingGeneral, setSubmittingGeneral] = useState(false);
  const [generalError, setGeneralError] = useState<string | null>(null);

  const [activeFileDraft, setActiveFileDraft] = useState<DraftSelection | null>(null);
  const [submittingFileComment, setSubmittingFileComment] = useState(false);
  const [fileCommentError, setFileCommentError] = useState<string | null>(null);

  const shellRef = useRef<HTMLDivElement>(null);
  const topbarRef = useRef<HTMLElement>(null);
  const draggingRef = useRef(false);
  const detailReqSeqRef = useRef(0);

  const loadDetail = useCallback(async () => {
    const reqSeq = ++detailReqSeqRef.current;
    setLoading(true);
    setError(null);
    try {
      const data = await getTutorial(tutorialID);
      if (reqSeq !== detailReqSeqRef.current) {
        return;
      }
      setDetail(data);
    } catch (err) {
      if (reqSeq !== detailReqSeqRef.current) {
        return;
      }
      setError(err instanceof Error ? err.message : "Failed to load tutorial");
    } finally {
      if (reqSeq === detailReqSeqRef.current) {
        setLoading(false);
      }
    }
  }, [tutorialID]);

  useEffect(() => {
    setViewTarget("overview");
    setGeneralComposerOpen(false);
    setGeneralError(null);
    setActiveFileDraft(null);
    setFileCommentError(null);
    setReplyingCommentID(0);
    void loadDetail();
  }, [loadDetail]);

  useEffect(() => {
    setGeneralComposerOpen(false);
    setGeneralError(null);
    setActiveFileDraft(null);
    setFileCommentError(null);
  }, [viewTarget]);

  useEffect(() => {
    const shell = shellRef.current;
    const bar = topbarRef.current;
    if (!shell || !bar) {
      return;
    }
    const syncOffset = () => {
      shell.style.setProperty(
        "--sticky-topbar-offset",
        `${Math.ceil(bar.getBoundingClientRect().height)}px`,
      );
    };
    syncOffset();
    if (typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(syncOffset);
    observer.observe(bar);
    return () => observer.disconnect();
  }, [detail]);

  useEffect(() => {
    const src = new EventSource(
      `/tutorials/api/tutorials/${encodeURIComponent(tutorialID)}/events`,
    );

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
        void loadDetail();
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
    src.onerror = () => {
      setWorkerStatus("offline");
      setReplyingCommentID(0);
    };

    return () => {
      src.close();
    };
  }, [tutorialID, loadDetail]);

  useEffect(() => {
    function handleMove(e: MouseEvent) {
      if (!draggingRef.current) {
        return;
      }
      setSidebarWidth(Math.min(Math.max(e.clientX, 220), 460));
    }
    function handleUp() {
      draggingRef.current = false;
    }
    window.addEventListener("mousemove", handleMove);
    window.addEventListener("mouseup", handleUp);
    return () => {
      window.removeEventListener("mousemove", handleMove);
      window.removeEventListener("mouseup", handleUp);
    };
  }, []);

  const allReviewFiles = useMemo(
    () => (detail ? toReviewFiles(detail.files) : []),
    [detail],
  );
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
      <div className="list-shell">
        <div className="empty-state">
          <AlertTriangle size={20} />
          <div>This tutorial was deleted.</div>
          <button type="button" className="btn-primary" onClick={onNavigateList}>
            Back to tutorials
          </button>
        </div>
      </div>
    );
  }

  if (loading && !detail) {
    return <div className="empty-state">Loading tutorial...</div>;
  }

  if (!detail) {
    return (
      <div className="list-shell">
        <div className="banner-error">{error ?? "Tutorial not found"}</div>
        <button type="button" className="btn-ghost" onClick={onNavigateList}>
          Back to tutorials
        </button>
      </div>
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
  const stepFileMap = new Map(stepFiles.map((f) => [f.path, f]));
  const stepNotes = currentStep
    ? detail.notes.filter((n) => n.step_index === currentStep.step_index)
    : [];
  const stepThreads = currentStep
    ? detail.comments.filter((t) => t.root.step_index === currentStep.step_index)
    : [];
  const stepGeneralThreads = stepThreads.filter((t) => t.root.side === "general");

  const overviewThreads = detail.comments.filter(
    (t) => t.root.side === "general" && t.root.step_index === 0,
  );

  const activeArchiveStep =
    currentStep?.step_index ??
    (steps.length > 0 ? steps[steps.length - 1].step_index : 0);

  async function handleToggleStepCompleted(stepIndex: number, completed: boolean) {
    try {
      const updated = await setTutorialStepCompleted(tut.id, stepIndex, completed);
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
      setError(err instanceof Error ? err.message : "Failed to update step");
    }
  }

  async function handleRetryOrCancel(kind: "retry" | "cancel") {
    setActionBusy(true);
    setError(null);
    try {
      const updated =
        kind === "retry"
          ? await retryTutorial(tut.id)
          : await cancelTutorial(tut.id);
      setDetail((prev) => (prev ? { ...prev, tutorial: updated } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update tutorial");
    } finally {
      setActionBusy(false);
    }
  }

  async function handleCreateFileQuestion(
    stepIndex: number,
    filePath: string,
    startLine: number,
    endLine: number,
    body: string,
  ) {
    const created = await createTutorialComment(tut.id, {
      step_index: stepIndex,
      file_path: filePath,
      side: "file",
      start_line: startLine,
      end_line: endLine,
      body,
    });
    setDetail((prev) =>
      prev
        ? {
            ...prev,
            comments: appendOrUpdateTutorialComment(prev.comments, created),
          }
        : prev,
    );
  }

  async function handleCreateGeneralQuestion(stepIndex: number, body: string) {
    setSubmittingGeneral(true);
    setGeneralError(null);
    try {
      const created = await createTutorialComment(tut.id, {
        step_index: stepIndex,
        side: "general",
        body,
      });
      setDetail((prev) =>
        prev
          ? {
              ...prev,
              comments: appendOrUpdateTutorialComment(prev.comments, created),
            }
          : prev,
      );
      setGeneralComposerOpen(false);
    } catch (err) {
      setGeneralError(
        err instanceof Error ? err.message : "Failed to post question",
      );
      throw err;
    } finally {
      setSubmittingGeneral(false);
    }
  }

  async function handleReply(parentID: number, body: string) {
    const reply = await createTutorialComment(tut.id, {
      step_index: currentStep?.step_index ?? 0,
      parent_id: parentID,
      body,
    });
    setDetail((prev) =>
      prev
        ? {
            ...prev,
            comments: appendOrUpdateTutorialComment(prev.comments, reply),
          }
        : prev,
    );
  }

  async function handleToggleCommentStatus(
    commentID: number,
    nextStatus: "resolved" | "open",
  ) {
    const updated = await updateTutorialCommentStatus(tut.id, commentID, nextStatus);
    setDetail((prev) =>
      prev
        ? {
            ...prev,
            comments: prev.comments.map((t) =>
              t.root.id === updated.id ? { ...t, root: updated } : t,
            ),
          }
        : prev,
    );
  }

  const orderedStepFilesCovered = new Set(
    (currentStep?.sections ?? [])
      .map((s) => s.file_path)
      .filter((p): p is string => Boolean(p)),
  );
  const uncoveredStepFiles = stepFiles.filter(
    (f) => !orderedStepFilesCovered.has(f.path),
  );
  const activeReplyingCommentID = workerStatus === "replying" ? replyingCommentID : 0;

  function jumpToStepFile(filePath: string) {
    setCodeViewMode("diff");
    const target = stepFiles.find((f) => f.path === filePath);
    if (target) {
      window.setTimeout(() => {
        document
          .getElementById(`tut-file-${target.id}`)
          ?.scrollIntoView({ behavior: "smooth" });
      }, 40);
    }
  }

  return (
    <div ref={shellRef} className="ide-shell">
      <header ref={topbarRef} className="topbar topbar--ide">
        <div className="topbar-left">
          <button
            type="button"
            className="icon-btn"
            onClick={() => setSidebarOpen((v) => !v)}
            aria-label={sidebarOpen ? "Collapse sidebar" : "Expand sidebar"}
          >
            {sidebarOpen ? <PanelLeftClose size={15} /> : <PanelLeftOpen size={15} />}
          </button>
          <a href="/" className="brand-link">
            krakozhia
          </a>
          <span className="crumb-sep">/</span>
          <a
            href={`/projects/${encodeURIComponent(tut.project)}?tab=tutorials`}
            className="crumb-link"
          >
            {tut.project}
          </a>
          <span className="crumb-sep">/</span>
          <a
            href="/tutorials"
            className="crumb-link"
            onClick={(e) => {
              if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                return;
              }
              e.preventDefault();
              onNavigateList();
            }}
          >
            Tutorials
          </a>
          <span className="crumb-sep">/</span>
          <span className="topbar-review-title" title={tut.title}>
            {tut.title}
          </span>
          <span className={`status-pill status-pill--tut-${tut.status}`}>
            {STATUS_DISPLAY[tut.status] ?? tut.status}
          </span>
          <span
            className={`agent-pill agent-pill--${workerStatus === "online" ? "listening" : workerStatus}`}
            title={
              workerStatus === "online"
                ? "Workstation worker online for Q&A"
                : workerStatus === "replying"
                  ? "Workstation worker is answering a question"
                  : "Workstation worker offline (questions queue until reconnect)"
            }
          >
            <span className="agent-dot" aria-hidden="true" />
            <span>
              {workerStatus === "online"
                ? "Worker online"
                : workerStatus === "replying"
                  ? "Replying"
                  : "Worker offline"}
            </span>
          </span>
        </div>

        <div className="topbar-right">
          {tut.review_id ? (
            <a
              href={`/reviews/${encodeURIComponent(tut.review_id)}`}
              className="btn-ghost btn-sm"
              onClick={(e) => {
                if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                  return;
                }
                e.preventDefault();
                onOpenReview(tut.review_id!);
              }}
            >
              <ExternalLink size={13} />
              <span>Source PR</span>
            </a>
          ) : null}

          {steps.length > 0 ? (
            <>
              <button
                type="button"
                className={buildMode ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
                onClick={() => setBuildMode((v) => !v)}
                title="Hide implementations behind Reveal toggles so you can implement each step yourself first"
              >
                <Hammer size={13} />
                <span>Build Mode</span>
              </button>

              <div className="segmented" role="group" aria-label="Step code view">
                {(["guided", "diff", "full"] as const).map((mode) => (
                  <button
                    key={mode}
                    type="button"
                    className={
                      codeViewMode === mode ? "segmented-item active" : "segmented-item"
                    }
                    onClick={() => setCodeViewMode(mode)}
                  >
                    {mode === "guided" ? "Guided" : mode === "diff" ? "Step Diff" : "Full File"}
                  </button>
                ))}
              </div>

              <a
                href={`/tutorials/api/tutorials/${encodeURIComponent(tut.id)}/archive.tar.gz?step=${activeArchiveStep}`}
                download
                className="btn-ghost btn-sm"
                title="Download standalone project archive up to the active step"
              >
                <Download size={13} />
                <span>.tar.gz</span>
              </a>
            </>
          ) : null}

          <button
            type="button"
            className="icon-btn"
            onClick={onToggleTheme}
            aria-label="Toggle color theme"
          >
            {theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
          </button>
        </div>
      </header>

      <div className="ide-body">
        {sidebarOpen ? (
          <>
            <aside className="ide-sidebar" style={{ width: sidebarWidth }}>
              <div className="sidebar-top">
                <div className="sidebar-stats">
                  <span>
                    {stats.completed}/{stats.total} steps done
                  </span>
                  {stats.total > 0 ? <span>{stats.percent}%</span> : null}
                </div>
                {stats.total > 0 ? (
                  <div className="tut-progress-bar">
                    <div
                      className="tut-progress-fill"
                      style={{ width: `${stats.percent}%` }}
                    />
                  </div>
                ) : null}
              </div>

              <nav className="tut-nav-list" aria-label="Tutorial curriculum">
                <button
                  type="button"
                  className={
                    viewTarget === "overview"
                      ? "tut-nav-item tut-nav-item--active"
                      : "tut-nav-item"
                  }
                  onClick={() => {
                    setViewTarget("overview");
                    window.scrollTo({ top: 0 });
                  }}
                >
                  <BookOpen size={14} />
                  <span>Overview &amp; Scope</span>
                </button>

                {steps.map((st) => {
                  const openQ = openQuestionsByStep.get(st.step_index) ?? 0;
                  const isActive = viewTarget === st.step_index;
                  return (
                    <div
                      key={st.step_index}
                      className={
                        isActive ? "tut-nav-step tut-nav-step--active" : "tut-nav-step"
                      }
                    >
                      <button
                        type="button"
                        className={
                          st.completed
                            ? "tut-step-check tut-step-check--done"
                            : "tut-step-check"
                        }
                        aria-label={
                          st.completed
                            ? `Mark step ${st.step_index} incomplete`
                            : `Mark step ${st.step_index} complete`
                        }
                        onClick={() =>
                          void handleToggleStepCompleted(st.step_index, !st.completed)
                        }
                      >
                        {st.completed ? <Check size={11} /> : null}
                      </button>
                      <button
                        type="button"
                        className="tut-nav-step-btn"
                        onClick={() => {
                          setViewTarget(st.step_index);
                          window.scrollTo({ top: 0 });
                        }}
                      >
                        <span className="tut-nav-step-idx">Step {st.step_index}</span>
                        <span className="tut-nav-step-title">
                          <InlineCodeText text={st.title} />
                        </span>
                      </button>
                      {openQ > 0 ? <span className="open-count">{openQ}</span> : null}
                    </div>
                  );
                })}

                {tut.sources && tut.sources.length > 0 ? (
                  <button
                    type="button"
                    className={
                      viewTarget === "sources"
                        ? "tut-nav-item tut-nav-item--active"
                        : "tut-nav-item"
                    }
                    onClick={() => {
                      setViewTarget("sources");
                      window.scrollTo({ top: 0 });
                    }}
                  >
                    <ExternalLink size={14} />
                    <span>Primary Sources</span>
                  </button>
                ) : null}
              </nav>
            </aside>
            <div
              className="sidebar-resizer"
              onMouseDown={() => {
                draggingRef.current = true;
              }}
              role="separator"
              aria-orientation="vertical"
            />
          </>
        ) : null}

        <main className="ide-main tut-main">
          {error ? <div className="banner-error">{error}</div> : null}

          {tut.status !== "ready" ? (
            <section className="tut-status-banner">
              <div className="tut-status-head">
                <div>
                  <strong>
                    {tut.status === "requested"
                      ? "Waiting for workstation worker"
                      : tut.status === "generating"
                        ? "Generating tutorial on workstation"
                        : tut.status === "failed"
                          ? "Tutorial generation failed"
                          : "Tutorial generation cancelled"}
                  </strong>
                  {tut.status_message ? (
                    <div className="tut-status-msg">{tut.status_message}</div>
                  ) : null}
                  {tut.focus_prompt ? (
                    <div className="tut-focus-note">Focus: {tut.focus_prompt}</div>
                  ) : null}
                  {tut.error_message ? (
                    <div className="inline-error">{tut.error_message}</div>
                  ) : null}
                </div>
                <div className="tut-status-actions">
                  {(tut.status === "failed" ||
                    tut.status === "cancelled" ||
                    tut.status === "generating") && (
                    <button
                      type="button"
                      className="btn-primary btn-sm"
                      disabled={actionBusy}
                      onClick={() => void handleRetryOrCancel("retry")}
                    >
                      <RotateCw size={13} />
                      <span>Retry</span>
                    </button>
                  )}
                  {(tut.status === "requested" || tut.status === "generating") && (
                    <button
                      type="button"
                      className="btn-ghost btn-sm"
                      disabled={actionBusy}
                      onClick={() => void handleRetryOrCancel("cancel")}
                    >
                      <XCircle size={13} />
                      <span>Cancel</span>
                    </button>
                  )}
                </div>
              </div>
            </section>
          ) : null}

          {viewTarget === "overview" ? (
            <div className="tut-page-stack">
              <section className="tut-card">
                <div className="tut-card-kicker">Tutorial Overview</div>
                <h1 className="tut-h1">
                  <InlineCodeText text={tut.title} />
                </h1>
                {tut.subtitle ? (
                  <p className="tut-subtitle">
                    <InlineCodeText text={tut.subtitle} />
                  </p>
                ) : null}
                {tut.overview_md ? <MarkdownText text={tut.overview_md} /> : null}
              </section>

              {(tut.scope?.included?.length || tut.scope?.omitted?.length) ? (
                <section className="tut-card">
                  <div className="tut-card-kicker">20-30% Scope Budget</div>
                  <div className="scope-grid">
                    <div className="scope-col scope-col--included">
                      <h3 className="scope-heading">Implemented Standalone</h3>
                      {(tut.scope?.included ?? []).map((item, idx) => (
                        <div key={idx} className="scope-item">
                          <div className="scope-item-title">
                            <InlineCodeText text={item.title} />
                          </div>
                          <MarkdownText text={item.summary} className="scope-item-body" />
                          {item.files && item.files.length > 0 ? (
                            <div className="scope-files">
                              {item.files.map((fp) => (
                                <code key={fp} className="scope-file-chip">
                                  {fp}
                                </code>
                              ))}
                            </div>
                          ) : null}
                        </div>
                      ))}
                    </div>

                    <div className="scope-col scope-col--omitted">
                      <h3 className="scope-heading">Omitted Production Details (Source PR)</h3>
                      {(tut.scope?.omitted ?? []).map((item, idx) => (
                        <div key={idx} className="scope-item">
                          <div className="scope-item-head">
                            <span className="scope-item-title">
                              <InlineCodeText text={item.title} />
                            </span>
                            {tut.review_id && item.review_file_path ? (
                              <a
                                href={`/reviews/${encodeURIComponent(tut.review_id)}`}
                                className="btn-link"
                                onClick={(e) => {
                                  if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                                    return;
                                  }
                                  e.preventDefault();
                                  onOpenReview(tut.review_id!);
                                }}
                              >
                                View in PR
                              </a>
                            ) : null}
                          </div>
                          <MarkdownText text={item.reason} className="scope-item-body" />
                          {item.review_file_path && item.snippet ? (
                            <CodeReferenceChips
                              refs={[
                                {
                                  key: `omitted-${idx}-${item.review_file_path}`,
                                  filePath: item.review_file_path,
                                  startLine: item.review_start_line ?? 0,
                                  endLine: item.review_end_line ?? 0,
                                  snippet: item.snippet,
                                  inReview: false,
                                },
                              ]}
                              theme={theme}
                            />
                          ) : null}
                        </div>
                      ))}
                    </div>
                  </div>
                </section>
              ) : null}

              {tut.diagram ? (
                <section className="tut-card">
                  <ReviewDiagram
                    diagram={tut.diagram}
                    allFiles={allReviewFiles}
                    symbolIndex={symbolIndex}
                    theme={theme}
                  />
                </section>
              ) : null}

              <section className="tut-card">
                <div className="tut-card-head-row">
                  <h2 className="tut-h2">General Questions</h2>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => setGeneralComposerOpen((v) => !v)}
                  >
                    Ask general question
                  </button>
                </div>
                {generalComposerOpen ? (
                  <CommentComposer
                    label="Ask a general question about the tutorial"
                    placeholder="Ask about architecture, design trade-offs, or prerequisites..."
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
                {overviewThreads.length > 0 ? (
                  <div className="general-threads">
                    {overviewThreads.map((t) => (
                      <CommentThreadCard
                        key={t.root.id}
                        thread={toReviewCommentThread(t)}
                        currentRevision={0}
                        revisionLabelPrefix="Step"
                        allFiles={allReviewFiles}
                        symbolIndex={symbolIndex}
                        theme={theme}
                        agentReplying={activeReplyingCommentID === t.root.id}
                        onReply={handleReply}
                        onToggleStatus={handleToggleCommentStatus}
                      />
                    ))}
                  </div>
                ) : null}
              </section>

              {steps.length > 0 ? (
                <div className="tut-pager">
                  <span />
                  <button
                    type="button"
                    className="btn-primary"
                    onClick={() => {
                      setViewTarget(steps[0].step_index);
                      window.scrollTo({ top: 0 });
                    }}
                  >
                    Start Step {steps[0].step_index}: {steps[0].title}
                  </button>
                </div>
              ) : null}
            </div>
          ) : viewTarget === "sources" ? (
            <div className="tut-page-stack">
              <section className="tut-card">
                <div className="tut-card-kicker">Verified References</div>
                <h1 className="tut-h1">Primary Sources</h1>
                <div className="sources-grid">
                  {(tut.sources ?? []).map((grp, idx) => (
                    <div key={idx} className="source-group-card">
                      <h3 className="source-group-title">{grp.group}</h3>
                      <ul className="source-link-list">
                        {grp.links.map((link, lIdx) => (
                          <li key={lIdx}>
                            {isSafeHttpURL(link.url) ? (
                              <a
                                href={link.url}
                                target="_blank"
                                rel="noopener noreferrer"
                                className="source-ext-link"
                              >
                                {link.title}
                              </a>
                            ) : (
                              <span>{link.title}</span>
                            )}
                            {link.note ? (
                              <span className="source-link-note"> - {link.note}</span>
                            ) : null}
                          </li>
                        ))}
                      </ul>
                    </div>
                  ))}
                </div>
              </section>
            </div>
          ) : currentStep ? (
            <div className="tut-page-stack">
              <section className="tut-card">
                <div className="tut-step-header">
                  <div>
                    <div className="tut-card-kicker">
                      Step {currentStep.step_index}
                      {currentStep.commit_sha ? (
                        <code className="tut-sha-chip">
                          {currentStep.commit_sha.slice(0, 8)}
                        </code>
                      ) : null}
                    </div>
                    <h1 className="tut-h1">
                      <InlineCodeText text={currentStep.title} />
                    </h1>
                  </div>
                  <button
                    type="button"
                    className={
                      currentStep.completed ? "btn-resolve btn-sm" : "btn-ghost btn-sm"
                    }
                    onClick={() =>
                      void handleToggleStepCompleted(
                        currentStep.step_index,
                        !currentStep.completed,
                      )
                    }
                  >
                    <CheckCircle2 size={14} />
                    <span>{currentStep.completed ? "Completed" : "Mark step done"}</span>
                  </button>
                </div>
                {currentStep.summary_md ? (
                  <MarkdownText text={currentStep.summary_md} />
                ) : null}
              </section>

              {(currentStep.visuals ?? []).map((vis, idx) => (
                <div key={`${currentStep.step_index}-${idx}`} className="tut-card">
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

              {codeViewMode === "guided"
                ? (currentStep.sections ?? []).map((sec, sIdx) => {
                    const secFile = sec.file_path
                      ? (stepFileMap.get(sec.file_path) ?? null)
                      : null;
                    const sLine = sec.start_line ?? 0;
                    const eLine = sec.end_line ?? 0;
                    const secNotes =
                      sec.file_path && sLine > 0 && eLine >= sLine
                        ? filterNotesForSlice(
                            stepNotes,
                            currentStep.step_index,
                            sec.file_path,
                            sLine,
                            eLine,
                          )
                        : [];
                    const secThreads =
                      sec.file_path && sLine > 0 && eLine >= sLine
                        ? filterThreadsForSlice(
                            stepThreads,
                            currentStep.step_index,
                            sec.file_path,
                            sLine,
                            eLine,
                          )
                        : [];
                    return (
                      <section
                        key={`${currentStep.step_index}-${sec.id || sIdx}`}
                        className="tut-card"
                      >
                        <div className="tut-section-head">
                          <span className="tut-section-badge">
                            {currentStep.step_index}.{sIdx + 1}
                          </span>
                          <h2 className="tut-h2">
                            <InlineCodeText text={sec.title} />
                          </h2>
                        </div>
                        {sec.intro_md ? <MarkdownText text={sec.intro_md} /> : null}
                        {sec.hint_md ? (
                          buildMode ? (
                            <div className="tut-hint">
                              <div className="tut-hint-title">Hint</div>
                              <MarkdownText text={sec.hint_md} />
                            </div>
                          ) : (
                            <details className="tut-hint">
                              <summary>Hint</summary>
                              <MarkdownText text={sec.hint_md} />
                            </details>
                          )
                        ) : null}
                        {sec.command ? (
                          <pre className="tut-command-box">
                            <code>{sec.command}</code>
                          </pre>
                        ) : null}
                        {sec.file_path && sLine > 0 && eLine >= sLine ? (
                          <TutorialCodeSlice
                            section={sec}
                            file={secFile}
                            notes={secNotes}
                            threads={secThreads}
                            allFiles={allReviewFiles}
                            symbolIndex={symbolIndex}
                            theme={theme}
                            buildMode={buildMode}
                            replyingCommentID={activeReplyingCommentID}
                            onCreateQuestion={(fp, start, end, body) =>
                              handleCreateFileQuestion(
                                currentStep.step_index,
                                fp,
                                start,
                                end,
                                body,
                              )
                            }
                            onReply={handleReply}
                            onToggleCommentStatus={handleToggleCommentStatus}
                            onJumpToFile={jumpToStepFile}
                          />
                        ) : null}
                        {(sec.callouts ?? []).map((callout, cIdx) => (
                          <div
                            key={cIdx}
                            className={`tut-callout tut-callout--${callout.kind}`}
                          >
                            <div className="tut-callout-title">
                              <InlineCodeText text={callout.title} />
                            </div>
                            <MarkdownText text={callout.body_md} />
                          </div>
                        ))}
                        {sec.after_md ? <MarkdownText text={sec.after_md} /> : null}
                      </section>
                    );
                  })
                : null}

              {(() => {
                const filesToRender =
                  codeViewMode === "guided" ? uncoveredStepFiles : stepFiles;
                return filesToRender.map((tf) => {
                      const rf = toReviewFiles([tf])[0];
                      const fileNotes = stepNotes
                        .filter((n) => n.file_path === tf.path)
                        .map((n) => ({
                          ...toReviewWhyNote(n),
                          category: normalizeTutorialNoteCategoryLabel(n.category),
                        }));
                      const fileThreads = stepThreads
                        .filter(
                          (t) =>
                            t.root.side === "file" && t.root.file_path === tf.path,
                        )
                        .map(toReviewCommentThread);
                      return (
                        <FileReviewSection
                          key={`${currentStep.step_index}-${tf.id}`}
                          sectionId={`tut-file-${tf.id}`}
                          path={tf.path}
                          changeType={tf.change_type}
                          language={tf.language}
                          addedLines={tf.added_lines}
                          deletedLines={tf.deleted_lines}
                          beforeContent={tf.before_content}
                          afterContent={tf.after_content}
                          fileRecord={rf}
                          allFiles={allReviewFiles}
                          symbolIndex={symbolIndex}
                          revision={currentStep.step_index}
                          compareMode={false}
                          isUnchangedInCompare={false}
                          whyNotes={fileNotes}
                          threads={fileThreads}
                          replyingCommentID={activeReplyingCommentID}
                          showWhy
                          diffStyle="unified"
                          globalFullFile={codeViewMode === "full"}
                          theme={theme}
                          buildMode={buildMode}
                          revisionLabelPrefix="Step"
                          whyTagLabel="STEP"
                          onJumpToFile={jumpToStepFile}
                          activeDraft={
                            activeFileDraft?.filePath === tf.path
                              ? activeFileDraft
                              : null
                          }
                          submittingComment={submittingFileComment}
                          commentError={fileCommentError}
                          onStartComment={(d) => {
                            setActiveFileDraft(d);
                            setFileCommentError(null);
                          }}
                          onCancelComment={() => {
                            setActiveFileDraft(null);
                            setFileCommentError(null);
                          }}
                          onSubmitComment={async (body) => {
                            if (!activeFileDraft) {
                              return;
                            }
                            setSubmittingFileComment(true);
                            setFileCommentError(null);
                            try {
                              await handleCreateFileQuestion(
                                currentStep.step_index,
                                activeFileDraft.filePath,
                                activeFileDraft.startLine,
                                activeFileDraft.endLine,
                                body,
                              );
                              setActiveFileDraft(null);
                            } catch (err) {
                              setFileCommentError(
                                err instanceof Error
                                  ? err.message
                                  : "Failed to save question",
                              );
                              throw err;
                            } finally {
                              setSubmittingFileComment(false);
                            }
                          }}
                          onReply={handleReply}
                          onToggleCommentStatus={handleToggleCommentStatus}
                        />
                      );
                    });
                  })()}

              {currentStep.checks && currentStep.checks.length > 0 ? (
                <section className="tut-card">
                  <div className="tut-card-kicker">Step Verification Checks</div>
                  <div className="tut-checks-list">
                    {currentStep.checks.map((chk, idx) => (
                      <div key={idx} className="tut-check-row">
                        <div className="tut-check-head">
                          <span
                            className={
                              chk.passed
                                ? "status-pill status-pill--approved"
                                : "status-pill status-pill--changes_requested"
                            }
                          >
                            {chk.passed ? "PASS" : "FAIL"}
                          </span>
                          <code className="tut-check-cmd">{chk.command}</code>
                        </div>
                        {chk.output_excerpt ? (
                          <pre className="tut-check-out">
                            <code>{chk.output_excerpt}</code>
                          </pre>
                        ) : null}
                      </div>
                    ))}
                  </div>
                </section>
              ) : null}

              <section className="tut-card">
                <div className="tut-card-head-row">
                  <h2 className="tut-h2">Step {currentStep.step_index} Questions</h2>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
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
                    onSubmit={(body) =>
                      handleCreateGeneralQuestion(currentStep.step_index, body)
                    }
                    onCancel={() => {
                      setGeneralComposerOpen(false);
                      setGeneralError(null);
                    }}
                  />
                ) : null}
                {stepGeneralThreads.length > 0 ? (
                  <div className="general-threads">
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
                      />
                    ))}
                  </div>
                ) : null}
              </section>

              <div className="tut-pager">
                <button
                  type="button"
                  className="btn-ghost"
                  onClick={() => {
                    const idx = steps.findIndex(
                      (s) => s.step_index === currentStep.step_index,
                    );
                    if (idx <= 0) {
                      setViewTarget("overview");
                    } else {
                      setViewTarget(steps[idx - 1].step_index);
                    }
                    window.scrollTo({ top: 0 });
                  }}
                >
                  Previous
                </button>
                <button
                  type="button"
                  className={currentStep.completed ? "btn-resolve" : "btn-ghost"}
                  onClick={() =>
                    void handleToggleStepCompleted(
                      currentStep.step_index,
                      !currentStep.completed,
                    )
                  }
                >
                  {currentStep.completed ? "Completed" : "Mark Step Done"}
                </button>
                {(() => {
                  const idx = steps.findIndex(
                    (s) => s.step_index === currentStep.step_index,
                  );
                  if (idx >= 0 && idx + 1 < steps.length) {
                    const nextStep = steps[idx + 1];
                    return (
                      <button
                        type="button"
                        className="btn-primary"
                        onClick={() => {
                          setViewTarget(nextStep.step_index);
                          window.scrollTo({ top: 0 });
                        }}
                      >
                        Next: Step {nextStep.step_index}
                      </button>
                    );
                  }
                  if (tut.sources && tut.sources.length > 0) {
                    return (
                      <button
                        type="button"
                        className="btn-primary"
                        onClick={() => {
                          setViewTarget("sources");
                          window.scrollTo({ top: 0 });
                        }}
                      >
                        Primary Sources
                      </button>
                    );
                  }
                  return <span />;
                })()}
              </div>
            </div>
          ) : null}
        </main>
      </div>
    </div>
  );
}
