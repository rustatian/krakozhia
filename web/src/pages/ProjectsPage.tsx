import { useEffect, useState } from "react";
import { FolderKanban } from "lucide-react";
import { AppShell } from "../components/AppShell";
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
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Projects</span>
        </>
      }
    >
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Projects</h1>
            <p className="list-subtitle">
              Self-hosted knowledge base, code reviews, tutorials, and active learnings.
            </p>
          </div>
          <div className="list-filters">
            <input
              type="search"
              className="control-input"
              placeholder="Filter projects..."
              aria-label="Filter projects"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        </div>

        {error ? <div className="banner-error">{error}</div> : null}

        {data ? (
          <div className="kb-stats-grid">
            <div className="kb-stat-card">
              <div className="kb-stat-label">Projects</div>
              <div className="kb-stat-value">{data.total_projects}</div>
            </div>
            <div className="kb-stat-card">
              <div className="kb-stat-label">Docs &amp; Chats</div>
              <div className="kb-stat-value">{data.stats.documents}</div>
            </div>
            <div className="kb-stat-card">
              <div className="kb-stat-label">Memory Notes</div>
              <div className="kb-stat-value">{data.stats.notes}</div>
            </div>
            <a
              className="kb-stat-card kb-stat-card--link"
              href="/learnings"
              onClick={(e) => openLink(e, "/learnings")}
            >
              <div className="kb-stat-label">Active Learnings</div>
              <div className="kb-stat-value">{data.stats.learnings}</div>
            </a>
            <a
              className="kb-stat-card kb-stat-card--link"
              href="/resources"
              onClick={(e) => openLink(e, "/resources")}
            >
              <div className="kb-stat-label">Resources</div>
              <div className="kb-stat-value">{data.stats.resources}</div>
            </a>
            {data.stats.candidate_learnings > 0 ? (
              <a
                className="kb-stat-card kb-stat-card--link kb-stat-card--warn"
                href="/learnings?status=candidate"
                onClick={(e) => openLink(e, "/learnings?status=candidate")}
              >
                <div className="kb-stat-label">Candidates</div>
                <div className="kb-stat-value">{data.stats.candidate_learnings}</div>
              </a>
            ) : null}
            <a
              className="kb-stat-card kb-stat-card--link"
              href="/jobs"
              onClick={(e) => openLink(e, "/jobs")}
            >
              <div className="kb-stat-label">Active Jobs</div>
              <div className="kb-stat-value">{data.stats.active_jobs}</div>
            </a>
          </div>
        ) : null}

        {loading && !data ? (
          <div className="empty-state">Loading projects...</div>
        ) : !data || data.projects.length === 0 ? (
          <div className="empty-state">
            <FolderKanban size={20} />
            <div>No matching projects.</div>
          </div>
        ) : (
          <div className="table-surface">
            <table className="reviews-table">
              <thead>
                <tr>
                  <th>Project</th>
                  <th>Brief</th>
                  <th className="col-num">Docs &amp; Chats</th>
                  <th className="col-num">Notes</th>
                  <th>Jobs</th>
                  <th className="col-num">Updated</th>
                </tr>
              </thead>
              <tbody>
                {data.projects.map((p) => {
                  const href = `/projects/${encodeURIComponent(p.project)}`;
                  return (
                    <tr
                      key={p.project}
                      className="review-row"
                      onClick={() => onNavigate(href)}
                    >
                      <td>
                        <a
                          href={href}
                          className="review-link"
                          onClick={(e) => {
                            e.stopPropagation();
                            openLink(e, href);
                          }}
                        >
                          {p.project}
                        </a>
                      </td>
                      <td>
                        {p.has_brief ? (
                          <span className="status-pill status-pill--approved">brief</span>
                        ) : (
                          <span className="muted-cell">-</span>
                        )}
                      </td>
                      <td className="col-num">{p.documents}</td>
                      <td className="col-num">{p.notes}</td>
                      <td onClick={(e) => e.stopPropagation()}>
                        <div className="action-group">
                          {p.active_jobs > 0 ? (
                            <a
                              href={`${href}?tab=jobs`}
                              className="status-pill status-pill--open"
                              onClick={(e) => openLink(e, `${href}?tab=jobs`)}
                            >
                              {p.active_jobs} active
                            </a>
                          ) : null}
                          {p.failed_jobs > 0 ? (
                            <a
                              href={`${href}?tab=jobs&status=failed`}
                              className="status-pill status-pill--changes_requested"
                              onClick={(e) => openLink(e, `${href}?tab=jobs&status=failed`)}
                            >
                              {p.failed_jobs} failed
                            </a>
                          ) : null}
                          {p.active_jobs === 0 && p.failed_jobs === 0 ? (
                            <a
                              href={`${href}?tab=jobs`}
                              className="muted-cell"
                              onClick={(e) => openLink(e, `${href}?tab=jobs`)}
                            >
                              idle
                            </a>
                          ) : null}
                        </div>
                      </td>
                      <td className="col-num muted-cell">{fmtDate(p.last_updated_at)}</td>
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
