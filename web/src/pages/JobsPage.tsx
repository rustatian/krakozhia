import { useCallback, useEffect, useRef, useState } from "react";
import { Pause, Play } from "lucide-react";
import { AppShell } from "../components/AppShell";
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
        if (!silent && req.isCurrent()) {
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
        <a href={href} className="project-link mono" onClick={(e) => openLink(e, href)}>
          {job.target_id}
        </a>
      );
    }
    if (job.target_kind === "note") {
      const href = `/note?id=${encodeURIComponent(job.target_id)}`;
      return (
        <a href={href} className="project-link mono" onClick={(e) => openLink(e, href)}>
          {job.target_id}
        </a>
      );
    }
    if (job.target_kind === "project") {
      const href = `/projects/${encodeURIComponent(job.target_id)}`;
      return (
        <a href={href} className="project-link" onClick={(e) => openLink(e, href)}>
          {job.target_id}
        </a>
      );
    }
    return (
      <code className="mono">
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
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Live Jobs</span>
        </>
      }
      topbarRight={
        <button
          type="button"
          className={paused ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
          onClick={() => setPaused((v) => !v)}
        >
          {paused ? <Play size={12} /> : <Pause size={12} />}
          <span>{paused ? "Resume live" : "Pause live"}</span>
        </button>
      }
    >
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Live Jobs</h1>
            <p className="list-subtitle">
              Background enrichment, brief synthesis, and embedding queue.
            </p>
          </div>
          {data ? (
            <span className="muted-cell mono">updated {fmtTime(data.rendered_at)} UTC</span>
          ) : null}
        </div>

        <div className="kb-toolbar">
          <div className="segmented" role="tablist" aria-label="Filter jobs by status">
            {(["", "running", "pending", "failed", "done"] as const).map((st) => (
              <button
                key={st || "all"}
                type="button"
                className={status === st ? "segmented-item active" : "segmented-item"}
                onClick={() => setStatus(st)}
              >
                {st === "" ? "All" : `${data?.job_counts?.[st] ?? 0} ${st}`}
              </button>
            ))}
          </div>
        </div>

        {error ? <div className="banner-error">{error}</div> : null}

        {loading && !data ? (
          <div className="empty-state">Loading jobs...</div>
        ) : !data || data.jobs.length === 0 ? (
          <div className="empty-state">No matching jobs.</div>
        ) : (
          <div className="table-surface">
            <table className="reviews-table">
              <thead>
                <tr>
                  <th>ID</th>
                  <th>Status</th>
                  <th>Job</th>
                  <th>Project</th>
                  <th>Target</th>
                  <th className="col-num">Attempts</th>
                  <th className="col-num">Updated (UTC)</th>
                  <th>Error</th>
                </tr>
              </thead>
              <tbody>
                {data.jobs.map((j) => (
                  <tr key={j.id}>
                    <td className="mono-cell">{j.id}</td>
                    <td>
                      <span className={`job-badge job-badge--${j.status}`}>{j.status}</span>
                    </td>
                    <td className="mono-cell">{j.job_type}</td>
                    <td>
                      {j.project ? (
                        <a
                          href={`/projects/${encodeURIComponent(j.project)}?tab=jobs`}
                          className="project-link"
                          onClick={(e) =>
                            openLink(e, `/projects/${encodeURIComponent(j.project)}?tab=jobs`)
                          }
                        >
                          {j.project}
                        </a>
                      ) : (
                        <span className="muted-cell">-</span>
                      )}
                    </td>
                    <td>{renderTarget(j)}</td>
                    <td className="col-num">{j.attempts}</td>
                    <td className="col-num muted-cell">{fmtTime(j.updated_at)}</td>
                    <td className="muted-cell">{j.last_error || "-"}</td>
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
