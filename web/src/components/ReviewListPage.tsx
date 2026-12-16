import { useEffect, useMemo, useRef, useState } from "react";
import { Archive, ArchiveRestore, Bot, GitPullRequest, GraduationCap } from "lucide-react";
import { listReviews, updateReviewStatus } from "../api";
import type { UITheme } from "../lib/highlight";
import { applyReviewListStatusUpdate } from "../lib/reviewUtils";
import { isReviewTutorialEligible } from "../lib/tutorialUtils";
import type { ReviewAuditSummary, ReviewSummaryResponse } from "../types";
import { AppShell } from "./AppShell";
import { LearnPRModal } from "./LearnPRModal";

interface ReviewListPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  onOpenReview: (id: string) => void;
  onOpenTutorial: (id: string) => void;
}

const STATUS_OPTIONS = [
  { value: "", label: "Active" },
  { value: "open", label: "Open" },
  { value: "approved", label: "Approved" },
  { value: "draft", label: "Draft" },
  { value: "archived", label: "Archived" },
  { value: "all", label: "All" },
];

const STATUS_DISPLAY: Record<string, string> = {
  draft: "Draft",
  open: "Open",
  changes_requested: "Changes requested",
  approved: "Approved",
  archived: "Archived",
};

function formatDate(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) {
    return "-";
  }
  return d.toISOString().slice(0, 16).replace("T", " ");
}

function formatAuditSummaryPill(audit?: ReviewAuditSummary): { label: string; tone: string } | null {
  if (!audit) {
    return null;
  }
  switch (audit.status) {
    case "queued":
    case "reviewing":
    case "rebuttal_running":
      return { label: "Reviewing", tone: "running" };
    case "awaiting_triage":
      return { label: `Triage (${audit.total_findings})`, tone: "triage" };
    case "awaiting_human":
      return { label: `Confirm (${audit.confirmed_count})`, tone: "action" };
    case "fixes_approved":
      return { label: `Fixing (${audit.approved_fix_count})`, tone: "fixing" };
    case "completed":
      return {
        label: audit.fixed_count > 0 ? `${audit.fixed_count} fixed` : "Clean",
        tone: "done",
      };
    case "failed":
      return { label: "Failed", tone: "failed" };
    case "cancelled":
      return { label: "Cancelled", tone: "idle" };
    default:
      return null;
  }
}

export function ReviewListPage({
  theme,
  onToggleTheme,
  onNavigate,
  onOpenReview,
  onOpenTutorial,
}: ReviewListPageProps) {
  const [reviews, setReviews] = useState<ReviewSummaryResponse[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyIDs, setBusyIDs] = useState<Set<string>>(() => new Set());
  const [learnTarget, setLearnTarget] = useState<ReviewSummaryResponse | null>(null);
  const [knownProjects, setKnownProjects] = useState<string[]>([]);
  const [projectFilter, setProjectFilter] = useState(() => {
    return new URLSearchParams(window.location.search).get("project") ?? "";
  });
  const [statusFilter, setStatusFilter] = useState(() => {
    return new URLSearchParams(window.location.search).get("status") ?? "";
  });
  const listSeqRef = useRef(0);
  const busyRef = useRef(new Set<string>());

  useEffect(() => {
    let cancelled = false;
    listSeqRef.current += 1;
    setLoading(true);
    listReviews({ project: projectFilter, status: statusFilter, limit: 100 })
      .then((rows) => {
        if (!cancelled) {
          setReviews(rows);
          setKnownProjects((prev) => {
            const merged = new Set(prev);
            for (const row of rows) {
              if (row.project) {
                merged.add(row.project);
              }
            }
            if (projectFilter) {
              merged.add(projectFilter);
            }
            return [...merged].sort();
          });
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load reviews");
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [projectFilter, statusFilter]);

  const projects = useMemo(() => {
    if (!projectFilter || knownProjects.includes(projectFilter)) {
      return knownProjects;
    }
    return [...knownProjects, projectFilter].sort();
  }, [knownProjects, projectFilter]);

  async function handleToggleArchive(review: ReviewSummaryResponse) {
    if (busyRef.current.has(review.id)) {
      return;
    }
    const nextStatus = review.status === "archived" ? "open" : "archived";
    const startedSeq = listSeqRef.current;
    const startedStatusFilter = statusFilter;

    busyRef.current.add(review.id);
    setError(null);
    setBusyIDs(new Set(busyRef.current));
    try {
      const updated = await updateReviewStatus(review.id, nextStatus);
      if (listSeqRef.current === startedSeq) {
        setReviews((prev) =>
          applyReviewListStatusUpdate(prev, updated, startedStatusFilter),
        );
      }
    } catch (err) {
      if (listSeqRef.current === startedSeq) {
        setError(err instanceof Error ? err.message : "Failed to update review status");
      }
    } finally {
      busyRef.current.delete(review.id);
      setBusyIDs(new Set(busyRef.current));
    }
  }

  return (
    <AppShell
      activeSite="reviews"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Code reviews</span>
        </>
      }
    >
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Code reviews</h1>
            <p className="list-subtitle">
              Inspect pre-push GitHub-style diffs with inline questions and durable multi-agent reviews.
            </p>
          </div>

          <div className="list-filters">
            <select
              aria-label="Filter by project"
              className="control-select"
              value={projectFilter}
              onChange={(e) => setProjectFilter(e.target.value)}
            >
              <option value="">All projects</option>
              {projects.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>

            <div className="segmented" role="tablist" aria-label="Filter by status">
              {STATUS_OPTIONS.map((opt) => (
                <button
                  key={opt.value || "active"}
                  type="button"
                  role="tab"
                  aria-selected={statusFilter === opt.value}
                  className={
                    statusFilter === opt.value
                      ? "segmented-item active"
                      : "segmented-item"
                  }
                  onClick={() => setStatusFilter(opt.value)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        </div>

        {error ? <div className="banner-error">{error}</div> : null}

        {loading ? (
          <div className="empty-state">Loading reviews...</div>
        ) : reviews.length === 0 ? (
          <div className="empty-state">
            <GitPullRequest size={20} />
            <div>No code reviews match the active filters.</div>
            <code>krakozhia review push --base main</code>
          </div>
        ) : (
          <div className="table-surface">
            <table className="reviews-table">
              <thead>
                <tr>
                  <th>Review</th>
                  <th>Project</th>
                  <th>Branch</th>
                  <th>Status</th>
                  <th>AI Audit</th>
                  <th className="col-num">Rev</th>
                  <th className="col-num">Changes</th>
                  <th className="col-num">Open</th>
                  <th className="col-num">Updated (UTC)</th>
                  <th className="col-actions" aria-label="Actions" />
                </tr>
              </thead>
              <tbody>
                {reviews.map((r) => {
                  const isArchived = r.status === "archived";
                  return (
                    <tr
                      key={r.id}
                      className="review-row"
                      onClick={() => onOpenReview(r.id)}
                    >
                      <td>
                        <a
                          href={`/reviews/${encodeURIComponent(r.id)}`}
                          className="review-link"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                              return;
                            }
                            e.preventDefault();
                            onOpenReview(r.id);
                          }}
                        >
                          {r.title}
                        </a>
                        <div className="review-id-sub">{r.id}</div>
                      </td>
                      <td>
                        <a
                          href={`/projects/${encodeURIComponent(r.project)}?tab=reviews`}
                          className="project-link"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                              return;
                            }
                            e.preventDefault();
                            onNavigate(`/projects/${encodeURIComponent(r.project)}?tab=reviews`);
                          }}
                        >
                          {r.project}
                        </a>
                      </td>
                      <td className="mono-cell">
                        {r.branch || "-"}
                        {r.base_ref ? ` -> ${r.base_ref}` : ""}
                      </td>
                      <td>
                        <span className={`status-pill status-pill--${r.status}`}>
                          {STATUS_DISPLAY[r.status] ?? r.status}
                        </span>
                      </td>
                      <td>
                        {(() => {
                          const pill = formatAuditSummaryPill(r.audit_summary);
                          if (!pill) {
                            return <span className="muted-cell">-</span>;
                          }
                          return (
                            <span className={`audit-list-pill audit-list-pill--${pill.tone}`}>
                              <Bot size={11} />
                              <span>{pill.label}</span>
                            </span>
                          );
                        })()}
                      </td>
                      <td className="col-num">v{r.current_revision}</td>
                      <td className="col-num">
                        <span className="stat-add">+{r.added_lines}</span>{" "}
                        <span className="stat-del">-{r.deleted_lines}</span>
                      </td>
                      <td className="col-num">
                        {r.open_comment_count > 0 ? (
                          <span className="open-count">{r.open_comment_count}</span>
                        ) : (
                          "0"
                        )}
                      </td>
                      <td className="col-num muted-cell">{formatDate(r.updated_at)}</td>
                      <td className="col-actions" onClick={(e) => e.stopPropagation()}>
                        <div className="row-actions-group">
                          {isReviewTutorialEligible(r.status, r.latest_revision_status) ? (
                            <button
                              type="button"
                              className="icon-btn"
                              title="Learn this PR (generate standalone tutorial)"
                              aria-label={`Learn this PR for ${r.title}`}
                              onClick={() => setLearnTarget(r)}
                            >
                              <GraduationCap size={14} />
                            </button>
                          ) : null}
                          <button
                            type="button"
                            className="icon-btn"
                            disabled={busyIDs.has(r.id)}
                            title={isArchived ? "Reopen review" : "Archive review"}
                            aria-label={isArchived ? `Reopen ${r.title}` : `Archive ${r.title}`}
                            onClick={() => void handleToggleArchive(r)}
                          >
                            {isArchived ? <ArchiveRestore size={14} /> : <Archive size={14} />}
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {learnTarget ? (
        <LearnPRModal
          reviewID={learnTarget.id}
          reviewTitle={learnTarget.title}
          project={learnTarget.project}
          onClose={() => setLearnTarget(null)}
          onCreated={(tutorialID) => {
            setLearnTarget(null);
            onOpenTutorial(tutorialID);
          }}
        />
      ) : null}
    </AppShell>
  );
}
