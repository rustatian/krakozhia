import { useEffect, useMemo, useRef, useState } from "react";
import { GraduationCap, RotateCw, XCircle } from "lucide-react";
import { cancelTutorial, listTutorials, retryTutorial } from "../api";
import type { UITheme } from "../lib/highlight";
import type { TutorialSummaryResponse } from "../types";
import { AppShell } from "./AppShell";
import {
  btnDangerSm,
  btnSecondarySm,
  segmentedItem,
  segmentedWrap,
  selectCls,
  tonePill,
  type SemanticTone,
} from "./ui";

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
        prev.map((row) => (row.id === updated.id ? { ...row, ...updated } : row)),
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
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              Learn the PR tutorials
            </h1>
            <p className="text-[13px] text-[var(--text-secondary)]">
              Standalone compiler-verified walkthroughs of pull request architectures with inline Q&amp;A.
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
                  key={opt.value || "all"}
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
            Loading tutorials...
          </div>
        ) : tutorials.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center space-y-2">
            <GraduationCap size={20} className="mx-auto text-[var(--text-muted)]" />
            <div className="text-[13px] text-[var(--text-secondary)]">
              No tutorials match the active filters.
            </div>
            <p className="text-xs text-[var(--text-muted)]">
              Open any ready code review and click Learn PR to generate one.
            </p>
          </div>
        ) : (
          <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
            <table className="w-full border-collapse text-left text-[13px]">
              <thead>
                <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                  <th className="px-4 py-2.5">Tutorial</th>
                  <th className="px-3 py-2.5">Project</th>
                  <th className="px-3 py-2.5">Status</th>
                  <th className="px-3 py-2.5 text-right">Progress</th>
                  <th className="px-3 py-2.5 text-right">Questions</th>
                  <th className="px-3 py-2.5 text-right">Updated</th>
                  <th className="px-4 py-2.5 text-right" aria-label="Actions" />
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-subtle)]">
                {tutorials.map((tut) => {
                  const busy = busyIDs.has(tut.id);
                  const href = `/tutorials/${encodeURIComponent(tut.id)}`;
                  return (
                    <tr
                      key={tut.id}
                      className="cursor-pointer hover:bg-[var(--bg-elevated)]/55 transition-colors duration-150"
                      onClick={() => onOpenTutorial(tut.id)}
                    >
                      <td className="px-4 py-3">
                        <a
                          href={href}
                          className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                          onClick={(e) => {
                            e.stopPropagation();
                            if (!e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey) {
                              e.preventDefault();
                              onOpenTutorial(tut.id);
                            }
                          }}
                        >
                          {tut.title}
                        </a>
                        {tut.status_message ? (
                          <div className="text-xs text-[var(--text-muted)] line-clamp-1">
                            {tut.status_message}
                          </div>
                        ) : null}
                      </td>
                      <td className="px-3 py-3 font-mono text-xs text-[var(--text-secondary)]">
                        {tut.project}
                      </td>
                      <td className="px-3 py-3">
                        <span className={tonePill(tutorialTone(tut.status))}>{tut.status}</span>
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        {tut.completed_step_count}/{tut.step_count}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        {tut.open_comment_count}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-muted)] whitespace-nowrap">
                        {formatDate(tut.updated_at)}
                      </td>
                      <td
                        className="px-4 py-3 text-right whitespace-nowrap"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <div className="inline-flex items-center gap-1.5">
                          {tut.status === "failed" || tut.status === "cancelled" ? (
                            <button
                              type="button"
                              className={btnSecondarySm}
                              disabled={busy}
                              onClick={() => void handleAction(tut, "retry")}
                            >
                              <RotateCw size={12} />
                              <span>Retry</span>
                            </button>
                          ) : null}
                          {tut.status === "requested" || tut.status === "generating" ? (
                            <button
                              type="button"
                              className={btnDangerSm}
                              disabled={busy}
                              onClick={() => void handleAction(tut, "cancel")}
                            >
                              <XCircle size={12} />
                              <span>Cancel</span>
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
