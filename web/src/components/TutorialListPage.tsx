import { useEffect, useMemo, useRef, useState } from "react";
import { GraduationCap, RotateCw, XCircle } from "lucide-react";
import { cancelTutorial, listTutorials, retryTutorial } from "../api";
import type { UITheme } from "../lib/highlight";
import type { TutorialSummaryResponse } from "../types";
import { AppShell } from "./AppShell";

interface TutorialListPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  onOpenTutorial: (id: string) => void;
}

const STATUS_OPTIONS = [
  { value: "", label: "All" },
  { value: "ready", label: "Ready" },
  { value: "requested", label: "Requested" },
  { value: "generating", label: "Generating" },
  { value: "failed", label: "Failed" },
  { value: "cancelled", label: "Cancelled" },
];

const STATUS_DISPLAY: Record<string, string> = {
  requested: "Requested",
  generating: "Generating",
  ready: "Ready",
  failed: "Failed",
  cancelled: "Cancelled",
};

function formatDate(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) {
    return "-";
  }
  return d.toISOString().slice(0, 16).replace("T", " ");
}

export function TutorialListPage({
  theme,
  onToggleTheme,
  onNavigate,
  onOpenTutorial,
}: TutorialListPageProps) {
  const [tutorials, setTutorials] = useState<TutorialSummaryResponse[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyIDs, setBusyIDs] = useState<Set<string>>(() => new Set());
  const [knownProjects, setKnownProjects] = useState<string[]>([]);
  const [projectFilter, setProjectFilter] = useState(() => {
    return new URLSearchParams(window.location.search).get("project") ?? "";
  });
  const [statusFilter, setStatusFilter] = useState(() => {
    return new URLSearchParams(window.location.search).get("status") ?? "";
  });
  const busyRef = useRef(new Set<string>());

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    listTutorials({ project: projectFilter, status: statusFilter, limit: 100 })
      .then((rows) => {
        if (!cancelled) {
          setTutorials(rows);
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
          setError(err instanceof Error ? err.message : "Failed to load tutorials");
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

  async function handleAction(
    tutorial: TutorialSummaryResponse,
    action: "retry" | "cancel",
  ) {
    if (busyRef.current.has(tutorial.id)) {
      return;
    }
    busyRef.current.add(tutorial.id);
    setBusyIDs(new Set(busyRef.current));
    setError(null);
    try {
      const updated =
        action === "retry"
          ? await retryTutorial(tutorial.id)
          : await cancelTutorial(tutorial.id);
      setTutorials((prev) =>
        prev.map((row) =>
          row.id === updated.id ? { ...row, ...updated } : row,
        ),
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update tutorial");
    } finally {
      busyRef.current.delete(tutorial.id);
      setBusyIDs(new Set(busyRef.current));
    }
  }

  return (
    <AppShell
      activeSite="tutorials"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Tutorials</span>
        </>
      }
    >
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Learn the PR tutorials</h1>
            <p className="list-subtitle">
              Standalone, compiler-verified guided implementations of core pull request concepts with inline Q&amp;A.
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
                  key={opt.value || "all"}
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
          <div className="empty-state">Loading tutorials...</div>
        ) : tutorials.length === 0 ? (
          <div className="empty-state">
            <GraduationCap size={20} />
            <div>No tutorials match the active filters.</div>
            <span>Open any ready code review and click Learn to generate one.</span>
          </div>
        ) : (
          <div className="table-surface">
            <table className="reviews-table">
              <thead>
                <tr>
                  <th>Tutorial</th>
                  <th>Project</th>
                  <th>Source PR</th>
                  <th>Status</th>
                  <th className="col-num">Progress</th>
                  <th className="col-num">Open Q&amp;A</th>
                  <th className="col-num">Updated (UTC)</th>
                  <th className="col-actions" aria-label="Actions" />
                </tr>
              </thead>
              <tbody>
                {tutorials.map((t) => {
                  const canRetry =
                    t.status === "failed" ||
                    t.status === "cancelled" ||
                    t.status === "generating";
                  const canCancel =
                    t.status === "requested" || t.status === "generating";
                  return (
                    <tr
                      key={t.id}
                      className="review-row"
                      onClick={() => onOpenTutorial(t.id)}
                    >
                      <td>
                        <a
                          href={`/tutorials/${encodeURIComponent(t.id)}`}
                          className="review-link"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                              return;
                            }
                            e.preventDefault();
                            onOpenTutorial(t.id);
                          }}
                        >
                          {t.title}
                        </a>
                        <div className="review-id-sub">
                          {t.id}
                          {t.language ? ` · ${t.language}` : ""}
                        </div>
                      </td>
                      <td>
                        <a
                          href={`/projects/${encodeURIComponent(t.project)}?tab=tutorials`}
                          className="project-link"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                              return;
                            }
                            e.preventDefault();
                            onNavigate(`/projects/${encodeURIComponent(t.project)}?tab=tutorials`);
                          }}
                        >
                          {t.project}
                        </a>
                      </td>
                      <td className="mono-cell">
                        {t.review_id ? (
                          <a
                            href={`/reviews/${encodeURIComponent(t.review_id)}`}
                            className="project-link"
                            onClick={(e) => {
                              e.stopPropagation();
                              if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
                                return;
                              }
                              e.preventDefault();
                              onNavigate(`/reviews/${encodeURIComponent(t.review_id!)}`);
                            }}
                          >
                            {t.review_id}
                          </a>
                        ) : (
                          "Standalone"
                        )}
                      </td>
                      <td>
                        <span className={`status-pill status-pill--tut-${t.status}`}>
                          {STATUS_DISPLAY[t.status] ?? t.status}
                        </span>
                      </td>
                      <td className="col-num">
                        {t.step_count > 0
                          ? `${t.completed_step_count}/${t.step_count}`
                          : "-"}
                      </td>
                      <td className="col-num">
                        {t.open_comment_count > 0 ? (
                          <span className="open-count">{t.open_comment_count}</span>
                        ) : (
                          "0"
                        )}
                      </td>
                      <td className="col-num muted-cell">{formatDate(t.updated_at)}</td>
                      <td className="col-actions" onClick={(e) => e.stopPropagation()}>
                        <div className="row-actions-group">
                          {canRetry ? (
                            <button
                              type="button"
                              className="icon-btn"
                              disabled={busyIDs.has(t.id)}
                              title="Retry generation"
                              aria-label={`Retry ${t.title}`}
                              onClick={() => void handleAction(t, "retry")}
                            >
                              <RotateCw size={14} />
                            </button>
                          ) : null}
                          {canCancel ? (
                            <button
                              type="button"
                              className="icon-btn"
                              disabled={busyIDs.has(t.id)}
                              title="Cancel generation"
                              aria-label={`Cancel ${t.title}`}
                              onClick={() => void handleAction(t, "cancel")}
                            >
                              <XCircle size={14} />
                            </button>
                          ) : null}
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
    </AppShell>
  );
}
