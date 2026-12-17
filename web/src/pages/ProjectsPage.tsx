import { useEffect, useState } from "react";
import { FolderKanban } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { inputCls, tonePill } from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { fetchProjects } from "../uiApi";
import type { UIProjectsResponse } from "../uiTypes";

interface ProjectsPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime()) || d.getUTCFullYear() < 1971) {
    return "-";
  }
  return d.toISOString().slice(0, 10);
}

export function ProjectsPage({
  theme,
  onToggleTheme,
  onNavigate,
}: ProjectsPageProps) {
  const [query, setQuery] = useState(
    () => new URLSearchParams(window.location.search).get("q") ?? "",
  );
  const [data, setData] = useState<UIProjectsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const handle = window.setTimeout(() => {
      setLoading(true);
      fetchProjects(query)
        .then((res) => {
          if (!cancelled) {
            setData(res);
            setError(null);
          }
        })
        .catch((err) => {
          if (!cancelled) {
            setError(err instanceof Error ? err.message : "Failed to load projects");
          }
        })
        .finally(() => {
          if (!cancelled) {
            setLoading(false);
          }
        });
    }, query ? 150 : 0);

    return () => {
      cancelled = true;
      window.clearTimeout(handle);
    };
  }, [query]);

  function openLink(e: React.MouseEvent<HTMLAnchorElement>, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
      return;
    }
    e.preventDefault();
    onNavigate(href);
  }

  return (
    <AppShell
      activeSite="projects"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              Projects
            </h1>
            <p className="text-[13px] text-[var(--text-secondary)]">
              Self-hosted knowledge base, code reviews, tutorials, and scoped engineering learnings.
            </p>
          </div>
          <input
            type="search"
            className={`${inputCls} w-60`}
            placeholder="Filter projects..."
            aria-label="Filter projects"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {data ? (
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-7">
            <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3">
              <div className="text-xs text-[var(--text-muted)]">Projects</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.total_projects}
              </div>
            </div>
            <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3">
              <div className="text-xs text-[var(--text-muted)]">Docs &amp; chats</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.documents}
              </div>
            </div>
            <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3">
              <div className="text-xs text-[var(--text-muted)]">Memory notes</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.notes}
              </div>
            </div>
            <a
              className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3 hover:border-[var(--border-strong)] transition-colors duration-150"
              href="/learnings"
              onClick={(e) => openLink(e, "/learnings")}
            >
              <div className="text-xs text-[var(--text-muted)]">Active learnings</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.learnings}
              </div>
            </a>
            <a
              className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3 hover:border-[var(--border-strong)] transition-colors duration-150"
              href="/resources"
              onClick={(e) => openLink(e, "/resources")}
            >
              <div className="text-xs text-[var(--text-muted)]">Resources</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.resources}
              </div>
            </a>
            <a
              className={[
                "rounded-lg border px-3.5 py-3 transition-colors duration-150",
                data.stats.candidate_learnings > 0
                  ? "border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)] hover:brightness-110"
                  : "border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)]",
              ].join(" ")}
              href="/learnings?status=candidate"
              onClick={(e) => openLink(e, "/learnings?status=candidate")}
            >
              <div className="text-xs text-[var(--text-muted)]">Candidates</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.candidate_learnings}
              </div>
            </a>
            <a
              className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3.5 py-3 hover:border-[var(--border-strong)] transition-colors duration-150"
              href="/jobs"
              onClick={(e) => openLink(e, "/jobs")}
            >
              <div className="text-xs text-[var(--text-muted)]">Active jobs</div>
              <div className="mt-1 text-xl font-semibold tabular-nums text-[var(--text-primary)]">
                {data.stats.active_jobs}
              </div>
            </a>
          </div>
        ) : null}

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading projects...
          </div>
        ) : !data || data.projects.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center space-y-2">
            <FolderKanban size={20} className="mx-auto text-[var(--text-muted)]" />
            <div className="text-[13px] text-[var(--text-secondary)]">No matching projects.</div>
          </div>
        ) : (
          <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
            <table className="w-full border-collapse text-left text-[13px]">
              <thead>
                <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                  <th className="px-4 py-2.5">Project</th>
                  <th className="px-3 py-2.5">Brief</th>
                  <th className="px-3 py-2.5 text-right">Docs &amp; chats</th>
                  <th className="px-3 py-2.5 text-right">Notes</th>
                  <th className="px-3 py-2.5">Jobs</th>
                  <th className="px-4 py-2.5 text-right">Updated</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border-subtle)]">
                {data.projects.map((p) => {
                  const href = `/projects/${encodeURIComponent(p.project)}`;
                  return (
                    <tr
                      key={p.project}
                      className="cursor-pointer hover:bg-[var(--bg-elevated)]/55 transition-colors duration-150"
                      onClick={() => onNavigate(href)}
                    >
                      <td className="px-4 py-3">
                        <a
                          href={href}
                          className="font-mono text-[13px] font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)] transition-colors duration-150"
                          onClick={(e) => {
                            e.stopPropagation();
                            openLink(e, href);
                          }}
                        >
                          {p.project}
                        </a>
                      </td>
                      <td className="px-3 py-3">
                        {p.has_brief ? (
                          <span className={tonePill("emerald")}>brief</span>
                        ) : (
                          <span className="text-xs text-[var(--text-muted)]">-</span>
                        )}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        {p.documents}
                      </td>
                      <td className="px-3 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                        {p.notes}
                      </td>
                      <td className="px-3 py-3" onClick={(e) => e.stopPropagation()}>
                        <div className="flex items-center gap-1.5">
                          {p.active_jobs > 0 ? (
                            <a
                              href={`${href}?tab=jobs`}
                              className={tonePill("sky")}
                              onClick={(e) => openLink(e, `${href}?tab=jobs`)}
                            >
                              {p.active_jobs} active
                            </a>
                          ) : null}
                          {p.failed_jobs > 0 ? (
                            <a
                              href={`${href}?tab=jobs&status=failed`}
                              className={tonePill("rose")}
                              onClick={(e) => openLink(e, `${href}?tab=jobs&status=failed`)}
                            >
                              {p.failed_jobs} failed
                            </a>
                          ) : null}
                          {p.active_jobs === 0 && p.failed_jobs === 0 ? (
                            <a
                              href={`${href}?tab=jobs`}
                              className="text-xs text-[var(--text-muted)] hover:text-[var(--text-primary)]"
                              onClick={(e) => openLink(e, `${href}?tab=jobs`)}
                            >
                              idle
                            </a>
                          ) : null}
                        </div>
                      </td>
                      <td className="px-4 py-3 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                        {fmtDate(p.last_updated_at)}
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
