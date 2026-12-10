import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArrowDown,
  ArrowUp,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  Menu,
  MessageSquarePlus,
  Moon,
  RotateCcw,
  Sun,
  X,
} from "lucide-react";
import {
  createComment,
  getReview,
  setFileViewed,
  updateCommentStatus,
  updateReviewStatus,
} from "../api";
import {
  buildCrossFileSymbolIndex,
  buildWalkthroughItems,
  countCommentsByFile,
  orderReviewFiles,
  pairInterRevisionFiles,
} from "../lib/reviewUtils";
import type {
  AgentPresenceStatus,
  Review,
  ReviewCommentThread,
  ReviewDetailResponse,
  ReviewStreamEvent,
  ReviewWhyNote,
} from "../types";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { FileReviewSection, type DraftSelection } from "./FileReviewSection";
import { MarkdownText } from "./MarkdownText";
import { ReviewDiagram } from "./ReviewDiagram";

interface ReviewWorkspaceProps {
  reviewID: string;
  theme: "dark" | "light";
  onToggleTheme: () => void;
  onNavigateList: () => void;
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

function makeSectionId(filePath: string): string {
  return "file-" + encodeURIComponent(filePath);
}

export function ReviewWorkspace({
  reviewID,
  theme,
  onToggleTheme,
  onNavigateList,
}: ReviewWorkspaceProps) {
  const [detail, setDetail] = useState<ReviewDetailResponse | null>(null);
  const [selectedRevision, setSelectedRevision] = useState<number>(0);
  const [compareRevision, setCompareRevision] = useState<number>(0);
  const [compareDetail, setCompareDetail] = useState<ReviewDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [diffStyle, setDiffStyle] = useState<"unified" | "split">("unified");
  const [globalFullFile, setGlobalFullFile] = useState(false);
  const [showWhy, setShowWhy] = useState(true);
  const [overviewOpen, setOverviewOpen] = useState(true);
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [sidebarWidth, setSidebarWidth] = useState(290);
  const [fileQuery, setFileQuery] = useState("");
  const [activeWhyIndex, setActiveWhyIndex] = useState<number>(-1);

  const [activeDraft, setActiveDraft] = useState<DraftSelection | null>(null);
  const [generalComposerOpen, setGeneralComposerOpen] = useState(false);
  const [submittingComment, setSubmittingComment] = useState(false);
  const [commentError, setCommentError] = useState<string | null>(null);
  const [statusBusy, setStatusBusy] = useState(false);
  const [agentStatus, setAgentStatus] = useState<AgentPresenceStatus>("offline");
  const [replyingCommentID, setReplyingCommentID] = useState(0);
  const [pendingNewRevision, setPendingNewRevision] = useState<number | null>(null);

  const fileSearchRef = useRef<HTMLInputElement>(null);
  const detailReqSeqRef = useRef(0);
  const detailRef = useRef<ReviewDetailResponse | null>(null);
  detailRef.current = detail;

  const loadDetail = useCallback(
    async (rev: number) => {
      const reqSeq = ++detailReqSeqRef.current;
      setLoading(true);
      try {
        const next = await getReview(reviewID, rev > 0 ? rev : undefined);
        if (reqSeq !== detailReqSeqRef.current) {
          return;
        }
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

  const silentRefresh = useCallback(async () => {
    const current = detailRef.current;
    if (!current) {
      return;
    }
    const reqSeq = ++detailReqSeqRef.current;
    try {
      const next = await getReview(reviewID, current.revision.revision);
      if (reqSeq !== detailReqSeqRef.current) {
        return;
      }
      setDetail(next);
      setSelectedRevision(next.revision.revision);
    } catch {
      // Keep the active view intact on transient SSE background refresh errors.
    }
  }, [reviewID]);

  useEffect(() => {
    setSelectedRevision(0);
    setCompareRevision(0);
    setCompareDetail(null);
    setActiveWhyIndex(-1);
    setActiveDraft(null);
    setGeneralComposerOpen(false);
    setAgentStatus("offline");
    setReplyingCommentID(0);
    setPendingNewRevision(null);
    void loadDetail(0);
  }, [reviewID, loadDetail]);

  useEffect(() => {
    const source = new EventSource(
      `/reviews/api/reviews/${encodeURIComponent(reviewID)}/events`,
    );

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
      void silentRefresh();
    };

    const handleRevisionReady = (e: MessageEvent<string>) => {
      const ev = parseStreamEvent(e.data);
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

    return () => {
      source.close();
    };
  }, [reviewID, silentRefresh]);

  const headRevisionNumber = detail?.revision.revision ?? 0;

  useEffect(() => {
    if (compareRevision <= 0 || headRevisionNumber <= 0 || compareRevision >= headRevisionNumber) {
      setCompareDetail(null);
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

  const allOrderedFiles = useMemo(
    () => [...ordered.changedFiles, ...ordered.contextFiles],
    [ordered],
  );

  const walkthrough = useMemo(
    () =>
      detail ? buildWalkthroughItems(allOrderedFiles, detail.why_notes) : [],
    [detail, allOrderedFiles],
  );

  const activeWhyId =
    activeWhyIndex >= 0 && activeWhyIndex < walkthrough.length
      ? walkthrough[activeWhyIndex].noteId
      : null;

  const stepWhy = useCallback(
    (delta: 1 | -1) => {
      if (compareDetail !== null || walkthrough.length === 0) {
        return;
      }
      if (!showWhy) {
        setShowWhy(true);
      }
      const next =
        activeWhyIndex < 0
          ? delta > 0
            ? 0
            : walkthrough.length - 1
          : (activeWhyIndex + delta + walkthrough.length) % walkthrough.length;
      setActiveWhyIndex(next);
      const target = walkthrough[next];
      requestAnimationFrame(() => {
        const el =
          document.getElementById(`why-note-${target.noteId}`) ??
          document.getElementById(makeSectionId(target.filePath));
        el?.scrollIntoView({ behavior: "smooth", block: "center" });
      });
    },
    [compareDetail, walkthrough, showWhy, activeWhyIndex],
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
      if (e.key === "n") {
        e.preventDefault();
        stepWhy(1);
      } else if (e.key === "p") {
        e.preventDefault();
        stepWhy(-1);
      } else if (e.key === "/") {
        e.preventDefault();
        setSidebarOpen(true);
        requestAnimationFrame(() => fileSearchRef.current?.focus());
      } else if (e.key === "Escape") {
        setActiveDraft(null);
        setGeneralComposerOpen(false);
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [stepWhy]);

  const comparePairs = useMemo(() => {
    if (!detail || !compareDetail) {
      return null;
    }
    return pairInterRevisionFiles(compareDetail.files, detail.files);
  }, [detail, compareDetail]);

  const commentCounts = useMemo(
    () => (detail ? countCommentsByFile(detail.comments) : {}),
    [detail],
  );

  const generalThreads = useMemo(
    () =>
      detail ? detail.comments.filter((t) => t.root.side === "general") : [],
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

  async function handleSubmitLineComment(body: string) {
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

  async function handleToggleCommentStatus(
    commentID: number,
    nextStatus: "resolved" | "open",
  ) {
    await updateCommentStatus(reviewID, commentID, nextStatus);
    await refreshCurrent();
  }

  async function handleToggleViewed(fileID: number, viewed: boolean) {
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
    }
  }

  async function handleReviewDecision(
    status: "open" | "changes_requested" | "approved" | "archived",
  ) {
    if (statusBusy) {
      return;
    }
    setStatusBusy(true);
    try {
      const updated = await updateReviewStatus(reviewID, status);
      detailReqSeqRef.current += 1;
      setDetail((prev) => (prev ? { ...prev, review: updated } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update status");
    } finally {
      setStatusBusy(false);
    }
  }

  function startSidebarResize(startX: number) {
    const baseWidth = sidebarWidth;
    function onMouseMove(ev: MouseEvent) {
      const next = Math.min(480, Math.max(220, baseWidth + (ev.clientX - startX)));
      setSidebarWidth(next);
    }
    function onMouseUp() {
      window.removeEventListener("mousemove", onMouseMove);
      window.removeEventListener("mouseup", onMouseUp);
    }
    window.addEventListener("mousemove", onMouseMove);
    window.addEventListener("mouseup", onMouseUp);
  }

  function jumpToFile(filePath: string) {
    document
      .getElementById(makeSectionId(filePath))
      ?.scrollIntoView({ behavior: "smooth", block: "start" });
  }

  if (loading && !detail) {
    return <div className="empty-state">Loading review...</div>;
  }

  if (error && !detail) {
    return (
      <div className="empty-state">
        <div className="banner-error">{error}</div>
        <button type="button" className="btn-ghost" onClick={onNavigateList}>
          Back to reviews
        </button>
      </div>
    );
  }

  if (!detail) {
    return null;
  }

  const rev = detail.revision;
  const review = detail.review;
  const compareBaseOptions = detail.revisions.filter(
    (r) => r.revision < rev.revision,
  );
  const compareMode = compareDetail !== null;

  return (
    <div className="ide-shell">
      <header className="topbar topbar--ide">
        <div className="topbar-left">
          <button
            type="button"
            className="icon-btn"
            aria-label="Toggle file explorer"
            onClick={() => setSidebarOpen((v) => !v)}
          >
            <Menu size={15} />
          </button>
          <a href="/" className="brand-link">
            krakozhia
          </a>
          <span className="crumb-sep">/</span>
          <a
            href={`/projects/${encodeURIComponent(review.project)}?tab=reviews`}
            className="crumb-link"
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
              onNavigateList();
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
        </div>

        <div className="topbar-right">
          {detail.revisions.length > 1 ? (
            <select
              aria-label="Revision"
              className="control-select control-select--compact"
              value={selectedRevision}
              onChange={(e) => {
                const nextRev = Number(e.target.value);
                setCompareRevision(0);
                setActiveWhyIndex(-1);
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
                  Compare Rev {item.revision} -&gt; Rev {rev.revision}
                </option>
              ))}
            </select>
          ) : null}

          <div className="segmented" role="group" aria-label="Diff layout">
            <button
              type="button"
              className={diffStyle === "unified" ? "segmented-item active" : "segmented-item"}
              onClick={() => setDiffStyle("unified")}
            >
              Unified
            </button>
            <button
              type="button"
              className={diffStyle === "split" ? "segmented-item active" : "segmented-item"}
              onClick={() => setDiffStyle("split")}
            >
              Split
            </button>
          </div>

          <div className="segmented" role="group" aria-label="Context expansion">
            <button
              type="button"
              className={!globalFullFile ? "segmented-item active" : "segmented-item"}
              onClick={() => setGlobalFullFile(false)}
            >
              Diff
            </button>
            <button
              type="button"
              className={globalFullFile ? "segmented-item active" : "segmented-item"}
              onClick={() => setGlobalFullFile(true)}
            >
              Full
            </button>
          </div>

          <button
            type="button"
            className={showWhy ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
            onClick={() => setShowWhy((v) => !v)}
            disabled={compareMode}
            title={compareMode ? "WHY notes are hidden in compare mode" : "Toggle WHY cards"}
          >
            {showWhy ? <Eye size={13} /> : <EyeOff size={13} />}
            <span>WHY ({detail.why_notes.length})</span>
          </button>

          <div className="action-group">
            <button
              type="button"
              className="btn-resolve btn-sm"
              onClick={() => void handleReviewDecision("approved")}
              disabled={statusBusy || review.status === "approved"}
            >
              <CheckCircle2 size={13} />
              <span>Approve</span>
            </button>
            <button
              type="button"
              className="btn-warn btn-sm"
              onClick={() => void handleReviewDecision("changes_requested")}
              disabled={statusBusy || review.status === "changes_requested"}
            >
              <RotateCcw size={13} />
              <span>Request changes</span>
            </button>
            <button
              type="button"
              className="icon-btn"
              title={review.status === "archived" ? "Reopen review" : "Archive review"}
              aria-label={review.status === "archived" ? "Reopen review" : "Archive review"}
              onClick={() =>
                void handleReviewDecision(
                  review.status === "archived" ? "open" : "archived",
                )
              }
              disabled={statusBusy}
            >
              <Archive size={14} />
            </button>
          </div>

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
                  {compareMode ? (
                    <span>
                      {comparePairs?.length ?? 0} compared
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
              </div>

              <div className="sidebar-list">
                {compareMode ? (
                  <>
                    <div className="sidebar-group-label">Compared files</div>
                    {filteredComparePairs.map((pair) => (
                      <div key={pair.path} className="sidebar-file-row">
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
                  <>
                    <div className="sidebar-group-label">Changed files</div>
                    {filteredChanged.map((f) => {
                      const counts = commentCounts[f.path];
                      const whyCount = whyByFile.get(f.path)?.length ?? 0;
                      return (
                        <div key={f.id} className="sidebar-file-row">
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
                            <span className={`tree-letter tree-letter--${f.change_type}`}>
                              {CHANGE_LETTER[f.change_type] ?? "M"}
                            </span>
                            <span className="tree-path">{f.path}</span>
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

                    {filteredContext.length > 0 ? (
                      <>
                        <div className="sidebar-group-label">Context files</div>
                        {filteredContext.map((f) => (
                          <div key={f.id} className="sidebar-file-row">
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

              {!compareMode && walkthrough.length > 0 ? (
                <div className="sidebar-footer">
                  <div className="walkthrough-pos">
                    Walkthrough {activeWhyIndex >= 0 ? activeWhyIndex + 1 : 0}/{walkthrough.length}
                  </div>
                  <div className="walkthrough-btns">
                    <button
                      type="button"
                      className="btn-ghost btn-sm"
                      onClick={() => stepWhy(-1)}
                      title="Previous WHY note (p)"
                    >
                      <ArrowUp size={13} />
                      <span>Prev (p)</span>
                    </button>
                    <button
                      type="button"
                      className="btn-ghost btn-sm"
                      onClick={() => stepWhy(1)}
                      title="Next WHY note (n)"
                    >
                      <ArrowDown size={13} />
                      <span>Next (n)</span>
                    </button>
                  </div>
                </div>
              ) : null}
            </aside>
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize file sidebar"
              className="sidebar-resizer"
              onMouseDown={(e) => {
                e.preventDefault();
                startSidebarResize(e.clientX);
              }}
            />
          </>
        ) : null}

        <main className="ide-main">
          {error ? <div className="banner-error">{error}</div> : null}

          {rev.status === "draft" ? (
            <div className="banner-warn">
              Revision {rev.revision} is still a draft snapshot waiting for agent WHY annotations.
            </div>
          ) : null}

          {pendingNewRevision !== null ? (
            <div className="banner-info">
              <span>Revision {pendingNewRevision} is ready from the agent.</span>
              <button
                type="button"
                className="btn-primary btn-sm"
                onClick={() => {
                  const target = pendingNewRevision;
                  setPendingNewRevision(null);
                  setCompareRevision(0);
                  setActiveWhyIndex(-1);
                  void loadDetail(target);
                }}
              >
                Load Rev {pendingNewRevision}
              </button>
            </div>
          ) : null}

          <section className="overview-card">
            <div className="overview-head">
              <button
                type="button"
                className="overview-toggle"
                onClick={() => setOverviewOpen((v) => !v)}
              >
                {overviewOpen ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
                <span>Review summary and verification</span>
              </button>
              <div className="overview-meta">
                {review.branch ? (
                  <span className="mono-chip">
                    {review.branch}
                    {review.base_ref ? ` -> ${review.base_ref}` : ""}
                  </span>
                ) : null}
                {rev.head_sha ? (
                  <span className="mono-chip">{rev.head_sha.slice(0, 8)}</span>
                ) : null}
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
              </div>
            </div>

            {overviewOpen ? (
              <div className="overview-body">
                {rev.summary_md ? (
                  <MarkdownText text={rev.summary_md} />
                ) : (
                  <p className="muted-copy">No summary attached to this revision yet.</p>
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

                {(rev.diagram && rev.diagram.nodes.length > 0) || rev.diagram_mermaid?.trim() ? (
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

                {generalThreads.length > 0 ? (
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
                          agentStatus === "replying" && replyingCommentID === thread.root.id
                        }
                        onReply={handleReply}
                        onToggleStatus={handleToggleCommentStatus}
                        onJumpToFile={jumpToFile}
                      />
                    ))}
                  </div>
                ) : null}

                {generalComposerOpen ? (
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
            ) : null}
          </section>

          <div className="files-stream">
            {comparePairs
              ? comparePairs.map((pair) => (
                  <FileReviewSection
                    key={`cmp-${pair.path}`}
                    sectionId={makeSectionId(pair.path)}
                    path={pair.path}
                    oldPath={pair.oldPath}
                    changeType={pair.changeType}
                    language={pair.language}
                    addedLines={pair.addedLines}
                    deletedLines={pair.deletedLines}
                    beforeContent={pair.beforeContent}
                    afterContent={pair.afterContent}
                    omittedReason={pair.omittedReason}
                    fileRecord={pair.headFile}
                    allFiles={detail.files}
                    revision={rev.revision}
                    compareMode={true}
                    isUnchangedInCompare={pair.isUnchangedBetweenRevisions}
                    whyNotes={[]}
                    threads={[]}
                    replyingCommentID={0}
                    showWhy={false}
                    activeWhyId={null}
                    diffStyle={diffStyle}
                    globalFullFile={globalFullFile}
                    theme={theme}
                    activeDraft={null}
                    submittingComment={false}
                    commentError={null}
                    onStartComment={() => {}}
                    onCancelComment={() => {}}
                    onSubmitComment={async () => {}}
                    onReply={handleReply}
                    onToggleCommentStatus={handleToggleCommentStatus}
                  />
                ))
              : allOrderedFiles.map((file) => (
                  <FileReviewSection
                    key={file.id}
                    sectionId={makeSectionId(file.path)}
                    path={file.path}
                    oldPath={file.old_path}
                    changeType={file.change_type}
                    language={file.language}
                    addedLines={file.added_lines}
                    deletedLines={file.deleted_lines}
                    beforeContent={file.before_content}
                    afterContent={file.after_content}
                    omittedReason={file.omitted_reason}
                    fileRecord={file}
                    allFiles={detail.files}
                    symbolIndex={symbolIndex}
                    revision={rev.revision}
                    compareMode={false}
                    isUnchangedInCompare={false}
                    whyNotes={whyByFile.get(file.path) ?? []}
                    threads={threadsByFile.get(file.path) ?? []}
                    replyingCommentID={agentStatus === "replying" ? replyingCommentID : 0}
                    showWhy={showWhy}
                    activeWhyId={activeWhyId}
                    diffStyle={diffStyle}
                    globalFullFile={globalFullFile}
                    theme={theme}
                    activeDraft={activeDraft}
                    submittingComment={submittingComment}
                    commentError={commentError}
                    onStartComment={(draft) => {
                      setCommentError(null);
                      setActiveDraft(draft);
                    }}
                    onCancelComment={() => {
                      setActiveDraft(null);
                      setCommentError(null);
                    }}
                    onSubmitComment={handleSubmitLineComment}
                    onReply={handleReply}
                    onToggleCommentStatus={handleToggleCommentStatus}
                    onJumpToFile={jumpToFile}
                    onToggleViewed={
                      file.change_type === "context" ? undefined : handleToggleViewed
                    }
                  />
                ))}
          </div>
        </main>
      </div>
    </div>
  );
}
