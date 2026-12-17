import { useCallback, useEffect, useRef, useState } from "react";
import { Pause, Play } from "lucide-react";
import { AppShell } from "../components/AppShell";
import {
  btnSecondarySm,
  segmentedItem,
  segmentedWrap,
  tonePill,
  type SemanticTone,
} from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import { fetchJobs } from "../uiApi";
import type { KBEnrichmentJob, UIJobsResponse } from "../uiTypes";

interface JobsPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtTime(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 19).replace("T", " ");
}

function jobTone(status: string): SemanticTone {
  switch (status) {
    case "running":
      return "sky";
    case "pending":
      return "amber";
    case "done":
      return "emerald";
    case "failed":
      return "rose";
    default:
      return "neutral";
  }
}

export function JobsPage({
  theme,
  onToggleTheme,
  onNavigate,
}: JobsPageProps) {
  const [status, setStatus] = useState(
    () => new URLSearchParams(window.location.search).get("status") ?? "",
  );
  const [paused, setPaused] = useState(false);
  const [data, setData] = useState<UIJobsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const reqGuardRef = useRef<LatestRequestGuard | null>(null);
  reqGuardRef.current ??= createLatestRequestGuard();

  const load = useCallback(
    async (silent = false) => {
      const req = reqGuardRef.current!.next();
      if (!silent) {
        setLoading(true);
      }
      try {
        const res = await fetchJobs({ status, signal: req.signal });
        if (!req.isCurrent()) {
          return;
        }
        setData(res);
        setError(null);
      } catch (err) {
        if (!req.isCurrent()) {
          return;
        }
        if (!silent) {
          setError(err instanceof Error ? err.message : "Failed to load jobs");
        }
      } finally {
        if (req.isCurrent()) {
          setLoading(false);
        }
      }
    },
    [status],
  );

  useEffect(() => {
    const guard = reqGuardRef.current!;
    void load(false);
    return () => guard.abort();
  }, [load]);

  useEffect(() => {
    if (paused) {
      return;
    }
    const timer = window.setInterval(() => {
      if (!document.hidden) {
        void load(true);
      }
    }, 3000);
    return () => window.clearInterval(timer);
  }, [paused, load]);

  function openLink(e: React.MouseEvent<HTMLAnchorElement>, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
      return;
    }
    e.preventDefault();
    onNavigate(href);
  }

  function renderTarget(job: KBEnrichmentJob) {
    if (job.target_kind === "doc") {
      const href = `/document?id=${encodeURIComponent(job.target_id)}`;
      return (
        <a
          href={href}
          className="font-mono text-xs text-[var(--accent-emerald-text)] hover:underline"
          onClick={(e) => openLink(e, href)}
        >
          {job.target_id}
        </a>
      );
    }
    if (job.target_kind === "note") {
      const href = `/note?id=${encodeURIComponent(job.target_id)}`;
      return (
        <a
          href={href}
          className="font-mono text-xs text-[var(--accent-emerald-text)] hover:underline"
          onClick={(e) => openLink(e, href)}
        >
          {job.target_id}
        </a>
      );
    }
    if (job.target_kind === "project") {
      const href = `/projects/${encodeURIComponent(job.target_id)}`;
      return (
        <a
          href={href}
          className="font-mono text-xs text-[var(--accent-emerald-text)] hover:underline"
          onClick={(e) => openLink(e, href)}
        >
          {job.target_id}
        </a>
      );
    }
    return (
      <code className="font-mono text-xs text-[var(--text-secondary)]">
        {job.target_kind}:{job.target_id}
      </code>
    );
  }

  return (
    <AppShell
      activeSite="jobs"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        <button
          type="button"
          className={btnSecondarySm}
          onClick={() => setPaused((v) => !v)}
        >
          {paused ? <Play size={12} /> : <Pause size={12} />}
          <span>{paused ? "Resume polling" : "Pause polling"}</span>
        </button>
      }
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              Enrichment jobs
            </h1>
            <p className="text-[13px] text-[var(--text-secondary)]">
              Background document enrichment, brief synthesis, and embedding queue.
            </p>
          </div>
          {data ? (
            <span className="font-mono text-xs tabular-nums text-[var(--text-muted)]">
              updated {fmtTime(data.rendered_at)} UTC
            </span>
          ) : null}
        </div>

        <div className={segmentedWrap} role="tablist" aria-label="Filter jobs by status">
          {(["", "running", "pending", "failed", "done"] as const).map((st) => (
            <button
              key={st || "all"}
              type="button"
              role="tab"
              aria-selected={status === st}
              className={segmentedItem(status === st)}
              onClick={() => setStatus(st)}
            >
              {st === "" ? "All" : `${data?.job_counts?.[st] ?? 0} ${st}`}
            </button>
          ))}
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading jobs...
          </div>
        ) : !data || data.jobs.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            No matching jobs.
          </div>
        ) : (
          <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
            <table className="w-full border-collapse text-left text-[13px]">
              <thead>
                <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                  <th className="px-4 py-2.5">ID</th>
                  <th className="px-3 py-2.5">Status</th>
                  <th className="px-3 py-2.5">Job</th>
                  <th className="px-3 py-2.5">Project</th>
                  <th className="px-3 py-2.5">Target</th>
                  <th className="px-3 py-2.5 text-right">Attempts</th>
                  <th className="px-3 py-2.5 text-right">Updated (UTC)</th>
                  <th className="px-4 py-2.5">Error</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-subtle)]">
                {data.jobs.map((j) => (
                  <tr key={j.id} className="hover:bg-[var(--bg-elevated)]/40">
                    <td className="px-4 py-2.5 font-mono text-xs tabular-nums text-[var(--text-muted)]">
                      {j.id}
                    </td>
                    <td className="px-3 py-2.5">
                      <span className={tonePill(jobTone(j.status))}>{j.status}</span>
                    </td>
                    <td className="px-3 py-2.5 font-mono text-xs text-[var(--text-primary)]">
                      {j.job_type}
                    </td>
                    <td className="px-3 py-2.5">
                      {j.project ? (
                        <a
                          href={`/projects/${encodeURIComponent(j.project)}?tab=jobs`}
                          className="font-mono text-xs text-[var(--text-secondary)] hover:text-[var(--accent-emerald-text)]"
                          onClick={(e) =>
                            openLink(e, `/projects/${encodeURIComponent(j.project)}?tab=jobs`)
                          }
                        >
                          {j.project}
                        </a>
                      ) : (
                        <span className="text-xs text-[var(--text-muted)]">-</span>
                      )}
                    </td>
                    <td className="px-3 py-2.5">{renderTarget(j)}</td>
                    <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                      {j.attempts}
                    </td>
                    <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)] whitespace-nowrap">
                      {fmtTime(j.updated_at)}
                    </td>
                    <td
                      className="px-4 py-2.5 text-xs text-[var(--text-secondary)] max-w-xs truncate"
                      title={j.last_error || undefined}
                    >
                      {j.last_error || "-"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </AppShell>
  );
}
