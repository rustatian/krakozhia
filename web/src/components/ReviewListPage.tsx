import { useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  ArchiveRestore,
  Bot,
  GitPullRequest,
  GraduationCap,
  Trash2,
} from "lucide-react";
import { deleteReview, listReviews, updateReviewStatus } from "../api";
import type { UITheme } from "../lib/highlight";
import { applyReviewListStatusUpdate } from "../lib/reviewUtils";
import { isReviewTutorialEligible } from "../lib/tutorialUtils";
import type { ReviewAuditSummary, ReviewSummaryResponse } from "../types";
import { AppShell } from "./AppShell";
import { LearnPRModal } from "./LearnPRModal";
import {
  btnDangerSm,
  btnGhostSm,
  segmentedItem,
  segmentedWrap,
  selectCls,
  tonePill,
  type SemanticTone,
} from "./ui";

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

const STATUS_META: Record<string, { label: string; tone: SemanticTone }> = {
  draft: { label: "Draft", tone: "neutral" },
  open: { label: "Open", tone: "sky" },
  changes_requested: { label: "Changes requested", tone: "amber" },
  approved: { label: "Approved", tone: "emerald" },
  archived: { label: "Archived", tone: "neutral" },
};

function formatDate(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) {
    return "-";
  }
  return d.toISOString().slice(0, 16).replace("T", " ");
}

function formatAuditBadge(
  audit?: ReviewAuditSummary,
): { label: string; tone: SemanticTone } | null {
  if (!audit) {
    return null;
  }
  switch (audit.status) {
    case "queued":
    case "reviewing":
    case "rebuttal_running":
      return { label: "Reviewing", tone: "sky" };
    case "awaiting_triage":
      return { label: `Triage (${audit.total_findings})`, tone: "amber" };
    case "awaiting_human":
      return { label: `Decision (${audit.confirmed_count})`, tone: "amber" };
    case "fixes_approved":
      return { label: `Fixing (${audit.approved_fix_count})`, tone: "amber" };
    case "completed":
      return {
        label: audit.fixed_count > 0 ? `${audit.fixed_count} fixed` : "Clean",
        tone: "emerald",
      };
    case "failed":
      return { label: "Failed", tone: "rose" };
    case "cancelled":
      return { label: "Cancelled", tone: "neutral" };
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
  const [confirmDeleteID, setConfirmDeleteID] = useState<string | null>(null);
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
  const deletedIDsRef = useRef(new Set<string>());

  useEffect(() => {
    let cancelled = false;
    listSeqRef.current += 1;
    setConfirmDeleteID(null);
    setLoading(true);
    listReviews({ project: projectFilter, status: statusFilter, limit: 100 })
      .then((rows) => {
        if (!cancelled) {
          const visibleRows = rows.filter((r) => !deletedIDsRef.current.has(r.id));
          setReviews(visibleRows);
          setKnownProjects((prev) => {
            const merged = new Set(prev);
            for (const row of visibleRows) {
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

  async function handleDelete(reviewID: string) {
    if (busyRef.current.has(reviewID)) {
      return;
    }
    const startedSeq = listSeqRef.current;
    busyRef.current.add(reviewID);
    setError(null);
    setBusyIDs(new Set(busyRef.current));
    try {
      await deleteReview(reviewID);
      deletedIDsRef.current.add(reviewID);
      setReviews((prev) => prev.filter((r) => r.id !== reviewID));
      setConfirmDeleteID((prev) => (prev === reviewID ? null : prev));
    } catch (err) {
      if (listSeqRef.current === startedSeq) {
        setError(err instanceof Error ? err.message : "Failed to delete review");
      }
    } finally {
      busyRef.current.delete(reviewID);
      setBusyIDs(new Set(busyRef.current));
    }
  }

  return (
    <AppShell
      activeSite="reviews"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              Code reviews
            </h1>
            <p className="text-[13px] text-[var(--text-secondary)]">
              Pre-push unified diffs with inline multi-agent audits, chat, and durable fix queues.
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <select
              aria-label="Filter by project"
              className={selectCls}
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

            <div className={segmentedWrap} role="tablist" aria-label="Filter by status">
              {STATUS_OPTIONS.map((opt) => (
                <button
                  key={opt.value || "active"}
                  type="button"
                  role="tab"
                  aria-selected={statusFilter === opt.value}
                  className={segmentedItem(statusFilter === opt.value)}
                  onClick={() => setStatusFilter(opt.value)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading reviews...
          </div>
        ) : reviews.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center space-y-2">
            <GitPullRequest size={20} className="mx-auto text-[var(--text-muted)]" />
            <div className="text-[13px] text-[var(--text-secondary)]">
              No code reviews match the active filters.
            </div>
            <code className="inline-block rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-2.5 py-1 font-mono text-xs text-[var(--text-primary)]">
              krakozhia review push --base main
            </code>
          </div>
        ) : (
          <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
            <table className="w-full border-collapse text-left text-[13px]">
              <thead>
                <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                  <th className="px-4 py-2.5">Review</th>
                  <th className="px-3 py-2.5">Project</th>
                  <th className="px-3 py-2.5">Status</th>
                  <th className="px-3 py-2.5">AI audit</th>
                  <th className="px-3 py-2.5 text-right">Rev</th>
                  <th className="px-3 py-2.5 text-right">Changes</th>
                  <th className="px-3 py-2.5 text-right">Open</th>
                  <th className="px-3 py-2.5 text-right">Updated</th>
                  <th className="px-4 py-2.5 text-right" aria-label="Actions" />
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-subtle)]">
                {reviews.map((rev) => {
                  const busy = busyIDs.has(rev.id);
                  const auditBadge = formatAuditBadge(rev.audit_summary);
                  const statusMeta = STATUS_META[rev.status] ?? {
                    label: rev.status,
                    tone: "neutral" as SemanticTone,
                  };
                  const canLearn = isReviewTutorialEligible(
                    rev.status,
                    rev.latest_revision_status,
                  );
                  const href = `/reviews/${encodeURIComponent(rev.id)}`;

                  return (
                    <tr
                      key={rev.id}
                      className="hover:bg-[var(--bg-elevated)]/55 transition-colors duration-150 cursor-pointer"
                      onClick={() => onOpenReview(rev.id)}
                    >
                      <td className="px-4 py-3">
                        <a
                          href={href}
                          className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)] transition-colors duration-150"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (!e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey) {
                              e.preventDefault();
                              onOpenReview(rev.id);
                            }
                          }}
                        >
                          {rev.title}
                        </a>
                        <div className="mt-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                          {rev.branch} → {rev.base_ref}
                        </div>
                      </td>
                      <td className="px-3 py-3 font-mono text-xs text-[var(--text-secondary)]">
                        {rev.project}
                      </td>
                      <td className="px-3 py-3">
                        <span className={tonePill(statusMeta.tone)}>{statusMeta.label}</span>
                      </td>
                      <td className="px-3 py-3">
                        {auditBadge ? (
                          <span className={tonePill(auditBadge.tone)}>
                            <Bot size={11} />
                            <span>{auditBadge.label}</span>
                          </span>
                        ) : (
                          <span className="text-xs text-[var(--text-muted)]">-</span>
                        )}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        v{rev.current_revision}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums whitespace-nowrap">
                        <span className="text-[var(--accent-emerald-text)]">
                          +{rev.added_lines}
                        </span>{" "}
                        <span className="text-[var(--accent-rose-text)]">
                          -{rev.deleted_lines}
                        </span>
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        {rev.open_comment_count}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-muted)] whitespace-nowrap">
                        {formatDate(rev.updated_at)}
                      </td>
                      <td
                        className="px-4 py-3 text-right whitespace-nowrap"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <div className="inline-flex items-center gap-1">
                          {canLearn ? (
                            <button
                              type="button"
                              className={btnGhostSm}
                              title="Generate Learn the PR tutorial"
                              onClick={() => setLearnTarget(rev)}
                            >
                              <GraduationCap size={13} />
                            </button>
                          ) : null}
                          <button
                            type="button"
                            className={btnGhostSm}
                            disabled={busy}
                            title={rev.status === "archived" ? "Reopen review" : "Archive review"}
                            onClick={() => void handleToggleArchive(rev)}
                          >
                            {rev.status === "archived" ? (
                              <ArchiveRestore size={13} />
                            ) : (
                              <Archive size={13} />
                            )}
                          </button>
                          {confirmDeleteID === rev.id ? (
                            <>
                              <button
                                type="button"
                                className={btnDangerSm}
                                disabled={busy}
                                onClick={() => void handleDelete(rev.id)}
                              >
                                Delete
                              </button>
                              <button
                                type="button"
                                className={btnGhostSm}
                                disabled={busy}
                                onClick={() => setConfirmDeleteID(null)}
                              >
                                Cancel
                              </button>
                            </>
                          ) : (
                            <button
                              type="button"
                              className={btnGhostSm}
                              disabled={busy}
                              aria-label={`Delete ${rev.title}`}
                              title="Delete review"
                              onClick={() => setConfirmDeleteID(rev.id)}
                            >
                              <Trash2 size={13} />
                            </button>
                          )}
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
