import { useCallback, useEffect, useRef, useState } from "react";
import { Pause, Play } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import type { UITheme } from "../lib/highlight";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import { fetchJobs, fetchProjectDetail } from "../uiApi";
import type { KBEnrichmentJob, UIProjectDetailResponse } from "../uiTypes";

interface ProjectDetailPageProps {
  project: string;
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

type ProjectTab =
  | "overview"
  | "jobs"
  | "documents"
  | "notes"
  | "github"
  | "benchmarks"
  | "resources"
  | "reviews"
  | "tutorials";

function readInitialTab(): ProjectTab {
  const raw = new URLSearchParams(window.location.search).get("tab") ?? "overview";
  switch (raw) {
    case "overview":
    case "jobs":
    case "documents":
    case "notes":
    case "github":
    case "benchmarks":
    case "resources":
    case "reviews":
    case "tutorials":
      return raw;
    default:
      return "overview";
  }
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime()) || d.getUTCFullYear() < 1971) {
    return "-";
  }
  return d.toISOString().slice(0, 10);
}

function fmtTime(raw: string): string {
  const d = new Date(raw);
  if (Number.isNaN(d.getTime()) || d.getUTCFullYear() < 1971) {
    return "-";
  }
  return d.toISOString().slice(0, 19).replace("T", " ");
}

function isSafeHttpURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

export function ProjectDetailPage({
  project,
  theme,
  onToggleTheme,
  onNavigate,
}: ProjectDetailPageProps) {
  const [tab, setTab] = useState<ProjectTab>(() => readInitialTab());
  const [docType, setDocType] = useState(
    () => new URLSearchParams(window.location.search).get("type") ?? "",
  );
  const [jobStatus, setJobStatus] = useState(
    () => new URLSearchParams(window.location.search).get("status") ?? "",
  );
  const [jobsPaused, setJobsPaused] = useState(false);
  const [data, setData] = useState<UIProjectDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const detailGuardRef = useRef<LatestRequestGuard | null>(null);
  detailGuardRef.current ??= createLatestRequestGuard();
  const pollGuardRef = useRef<LatestRequestGuard | null>(null);
  pollGuardRef.current ??= createLatestRequestGuard();

  const load = useCallback(async () => {
    const req = detailGuardRef.current!.next();
    setLoading(true);
    try {
      const res = await fetchProjectDetail(project, { docType, jobStatus, signal: req.signal });
      if (!req.isCurrent()) {
        return;
      }
      setData(res);
      setError(null);
      if (res.project && res.project !== project) {
        const params = new URLSearchParams(window.location.search);
        const qs = params.toString();
        const canonical = `/projects/${encodeURIComponent(res.project)}${qs ? `?${qs}` : ""}`;
        window.history.replaceState(null, "", canonical);
      }
    } catch (err) {
      if (!req.isCurrent()) {
        return;
      }
      setError(err instanceof Error ? err.message : "Failed to load project");
    } finally {
      if (req.isCurrent()) {
        setLoading(false);
      }
    }
  }, [project, docType, jobStatus]);

  useEffect(() => {
    const guard = detailGuardRef.current!;
    void load();
    return () => guard.abort();
  }, [load]);

  // Live poll jobs every 3s while on the project Jobs tab.
  useEffect(() => {
    if (tab !== "jobs" || jobsPaused || !data) {
      return;
    }
    const pollGuard = pollGuardRef.current!;
    const pollProject = data.project;
    const timer = window.setInterval(() => {
      if (document.hidden) {
        return;
      }
      const req = pollGuard.next();
      void fetchJobs({ project: pollProject, status: jobStatus, signal: req.signal })
        .then((res) => {
          if (!req.isCurrent()) {
            return;
          }
          setData((prev) =>
            prev && prev.project === pollProject
              ? {
                  ...prev,
                  jobs: res.jobs,
                  job_counts: res.job_counts,
                  rendered_at: res.rendered_at,
                }
              : prev,
          );
        })
        .catch(() => {
          // Keep current rows on transient poll failures.
        });
    }, 3000);
    return () => {
      window.clearInterval(timer);
      pollGuard.abort();
    };
  }, [tab, jobsPaused, data?.project, jobStatus]);

  function openLink(e: React.MouseEvent<HTMLAnchorElement>, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
      return;
    }
    e.preventDefault();
    onNavigate(href);
  }

  function renderJobTarget(job: KBEnrichmentJob) {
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

  const displayProject = data?.project ?? project;
  const activeJobs = (data?.job_counts?.running ?? 0) + (data?.job_counts?.pending ?? 0);
  const failedJobs = data?.job_counts?.failed ?? 0;

  return (
    <AppShell
      activeSite="projects"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <a href="/" className="crumb-link" onClick={(e) => openLink(e, "/")}>
            Projects
          </a>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">{displayProject}</span>
        </>
      }
    >
      <div className="page-container">
        {error ? <div className="banner-error">{error}</div> : null}

        {loading && !data ? (
          <div className="empty-state">Loading project...</div>
        ) : !data ? (
          <div className="empty-state">
            <div>Project not found.</div>
            <button type="button" className="btn-ghost" onClick={() => onNavigate("/")}>
              Back to projects
            </button>
          </div>
        ) : (
          <>
            <div className="list-header-row">
              <div>
                <h1 className="list-h1">{data.project}</h1>
                <div className="kb-pill-row">
                  <span className="meta-chip">{data.doc_count} docs</span>
                  <span className="meta-chip">{data.notes.length} notes</span>
                  {activeJobs > 0 ? (
                    <span className="status-pill status-pill--open">{activeJobs} active jobs</span>
                  ) : null}
                  {failedJobs > 0 ? (
                    <span className="status-pill status-pill--changes_requested">
                      {failedJobs} failed
                    </span>
                  ) : null}
                </div>
              </div>
            </div>

            <div className="segmented kb-tabs" role="tablist" aria-label="Project sections">
              <button
                type="button"
                className={tab === "overview" ? "segmented-item active" : "segmented-item"}
                onClick={() => setTab("overview")}
              >
                Overview
              </button>
              <button
                type="button"
                className={tab === "jobs" ? "segmented-item active" : "segmented-item"}
                onClick={() => setTab("jobs")}
              >
                Jobs{activeJobs > 0 ? ` (${activeJobs})` : ""}
              </button>
              <button
                type="button"
                className={tab === "documents" ? "segmented-item active" : "segmented-item"}
                onClick={() => setTab("documents")}
              >
                Documents ({data.doc_count})
              </button>
              <button
                type="button"
                className={tab === "notes" ? "segmented-item active" : "segmented-item"}
                onClick={() => setTab("notes")}
              >
                Notes ({data.notes.length})
              </button>
              {data.github_repos.length > 0 || data.github_items.length > 0 ? (
                <button
                  type="button"
                  className={tab === "github" ? "segmented-item active" : "segmented-item"}
                  onClick={() => setTab("github")}
                >
                  GitHub ({data.github_items.length})
                </button>
              ) : null}
              {data.benchmarks.length > 0 ? (
                <button
                  type="button"
                  className={tab === "benchmarks" ? "segmented-item active" : "segmented-item"}
                  onClick={() => setTab("benchmarks")}
                >
                  Benchmarks ({data.benchmarks.length})
                </button>
              ) : null}
              {data.resources.length > 0 ? (
                <button
                  type="button"
                  className={tab === "resources" ? "segmented-item active" : "segmented-item"}
                  onClick={() => setTab("resources")}
                >
                  Resources ({data.resources.length})
                </button>
              ) : null}
              {data.reviews.length > 0 ? (
                <button
                  type="button"
                  className={tab === "reviews" ? "segmented-item active" : "segmented-item"}
                  onClick={() => setTab("reviews")}
                >
                  Reviews ({data.reviews.length})
                </button>
              ) : null}
              {data.tutorials.length > 0 ? (
                <button
                  type="button"
                  className={tab === "tutorials" ? "segmented-item active" : "segmented-item"}
                  onClick={() => setTab("tutorials")}
                >
                  Tutorials ({data.tutorials.length})
                </button>
              ) : null}
            </div>

            {tab === "overview" ? (
              <div className="kb-stack">
                <section className="kb-card">
                  <div className="kb-card-head">
                    <h2>Project Brief</h2>
                    {data.brief ? (
                      <span className="muted-cell">updated {fmtDate(data.brief.updated_at)}</span>
                    ) : null}
                  </div>
                  {data.brief ? (
                    <MarkdownText text={data.brief.brief_md} />
                  ) : (
                    <p className="muted-copy">No project brief synthesized yet.</p>
                  )}
                </section>

                {data.github_repos.length > 0 ? (
                  <section className="kb-card">
                    <div className="kb-card-head">
                      <h2>Linked GitHub Repositories</h2>
                    </div>
                    <ul className="kb-repo-list">
                      {data.github_repos.map((r) => (
                        <li key={r.full_name}>
                          <code className="mono">{r.full_name}</code>
                          {r.description ? (
                            <span className="muted-cell"> - {r.description}</span>
                          ) : null}
                        </li>
                      ))}
                    </ul>
                  </section>
                ) : null}

                {data.jobs.length > 0 ? (
                  <section className="kb-card">
                    <div className="kb-card-head">
                      <h2>Recent Jobs</h2>
                      <button
                        type="button"
                        className="btn-link"
                        onClick={() => setTab("jobs")}
                      >
                        Open live jobs
                      </button>
                    </div>
                    <div className="table-surface">
                      <table className="reviews-table">
                        <thead>
                          <tr>
                            <th>ID</th>
                            <th>Status</th>
                            <th>Job</th>
                            <th>Target</th>
                            <th className="col-num">Updated (UTC)</th>
                          </tr>
                        </thead>
                        <tbody>
                          {data.jobs.slice(0, 8).map((j) => (
                            <tr key={j.id}>
                              <td className="mono-cell">{j.id}</td>
                              <td>
                                <span className={`job-badge job-badge--${j.status}`}>
                                  {j.status}
                                </span>
                              </td>
                              <td className="mono-cell">{j.job_type}</td>
                              <td>{renderJobTarget(j)}</td>
                              <td className="col-num muted-cell">{fmtTime(j.updated_at)}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  </section>
                ) : null}
              </div>
            ) : null}

            {tab === "jobs" ? (
              <div className="kb-stack">
                <div className="kb-toolbar">
                  <div className="segmented">
                    {(["", "running", "pending", "failed", "done"] as const).map((st) => (
                      <button
                        key={st || "all"}
                        type="button"
                        className={
                          jobStatus === st ? "segmented-item active" : "segmented-item"
                        }
                        onClick={() => setJobStatus(st)}
                      >
                        {st === "" ? "All" : `${data.job_counts?.[st] ?? 0} ${st}`}
                      </button>
                    ))}
                  </div>
                  <div className="action-group">
                    <span className="muted-cell mono">updated {fmtTime(data.rendered_at)} UTC</span>
                    <button
                      type="button"
                      className={jobsPaused ? "btn-ghost btn-sm active-toggle" : "btn-ghost btn-sm"}
                      onClick={() => setJobsPaused((v) => !v)}
                    >
                      {jobsPaused ? <Play size={12} /> : <Pause size={12} />}
                      <span>{jobsPaused ? "Resume live" : "Pause live"}</span>
                    </button>
                  </div>
                </div>
                {data.jobs.length === 0 ? (
                  <div className="empty-state">No matching jobs for {data.project}.</div>
                ) : (
                  <div className="table-surface">
                    <table className="reviews-table">
                      <thead>
                        <tr>
                          <th>ID</th>
                          <th>Status</th>
                          <th>Job</th>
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
                            <td>{renderJobTarget(j)}</td>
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
            ) : null}

            {tab === "documents" ? (
              <div className="kb-stack">
                <div className="segmented">
                  <button
                    type="button"
                    className={docType === "" ? "segmented-item active" : "segmented-item"}
                    onClick={() => setDocType("")}
                  >
                    All
                  </button>
                  {data.doc_types.map((dt) => (
                    <button
                      key={dt}
                      type="button"
                      className={docType === dt ? "segmented-item active" : "segmented-item"}
                      onClick={() => setDocType(dt)}
                    >
                      {dt}
                    </button>
                  ))}
                </div>
                {data.documents.length === 0 ? (
                  <div className="empty-state">No matching documents.</div>
                ) : (
                  <div className="table-surface">
                    <table className="reviews-table">
                      <thead>
                        <tr>
                          <th>ID</th>
                          <th>Type</th>
                          <th className="col-num">Rev</th>
                          <th>Title &amp; Summary</th>
                          <th>Tags</th>
                          <th className="col-num">Updated</th>
                        </tr>
                      </thead>
                      <tbody>
                        {data.documents.map((doc) => {
                          const href = `/document?id=${encodeURIComponent(doc.id)}`;
                          return (
                            <tr
                              key={doc.id}
                              className="review-row"
                              onClick={() => onNavigate(href)}
                            >
                              <td className="mono-cell">
                                <a
                                  href={href}
                                  className="project-link"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    openLink(e, href);
                                  }}
                                >
                                  {doc.id}
                                </a>
                              </td>
                              <td>
                                <span className="meta-chip">{doc.doc_type}</span>
                              </td>
                              <td className="col-num">{doc.current_revision}</td>
                              <td>
                                <div className="review-link">{doc.title}</div>
                                {doc.summary ? (
                                  <div className="muted-cell">{doc.summary}</div>
                                ) : null}
                              </td>
                              <td>
                                <div className="kb-tag-wrap">
                                  {(doc.tags ?? []).map((t) => (
                                    <span key={t} className="why-category">
                                      {t}
                                    </span>
                                  ))}
                                </div>
                              </td>
                              <td className="col-num muted-cell">{fmtDate(doc.updated_at)}</td>
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            ) : null}

            {tab === "notes" ? (
              data.notes.length === 0 ? (
                <div className="empty-state">No memory notes for {data.project}.</div>
              ) : (
                <div className="table-surface">
                  <table className="reviews-table">
                    <thead>
                      <tr>
                        <th>ID</th>
                        <th>Type</th>
                        <th>Description</th>
                        <th className="col-num">Updated</th>
                      </tr>
                    </thead>
                    <tbody>
                      {data.notes.map((n) => {
                        const href = `/note?id=${encodeURIComponent(n.id)}`;
                        return (
                          <tr
                            key={n.id}
                            className="review-row"
                            onClick={() => onNavigate(href)}
                          >
                            <td className="mono-cell">
                              <a
                                href={href}
                                className="project-link"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openLink(e, href);
                                }}
                              >
                                {n.id}
                              </a>
                            </td>
                            <td>
                              <span className="meta-chip">{n.note_type}</span>
                            </td>
                            <td className="muted-cell">{n.summary || n.description}</td>
                            <td className="col-num muted-cell">{fmtDate(n.updated_at)}</td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "github" ? (
              <div className="kb-stack">
                {data.github_items.length === 0 ? (
                  <div className="empty-state">No open GitHub items for {data.project}.</div>
                ) : (
                  <div className="table-surface">
                    <table className="reviews-table">
                      <thead>
                        <tr>
                          <th>Ref</th>
                          <th>Kind</th>
                          <th>Title</th>
                          <th>Milestone</th>
                          <th className="col-num">Sub-issues</th>
                          <th className="col-num">Updated</th>
                        </tr>
                      </thead>
                      <tbody>
                        {data.github_items.map((item) => (
                          <tr key={item.id}>
                            <td className="mono-cell">
                              {item.url && isSafeHttpURL(item.url) ? (
                                <a
                                  href={item.url}
                                  target="_blank"
                                  rel="noopener noreferrer"
                                  className="project-link"
                                >
                                  {item.repo_full_name}#{item.number}
                                </a>
                              ) : (
                                `${item.repo_full_name}#${item.number}`
                              )}
                            </td>
                            <td>
                              <span className="meta-chip">
                                {item.kind} ({item.state})
                              </span>
                            </td>
                            <td>{item.title}</td>
                            <td className="muted-cell">{item.milestone_title || "-"}</td>
                            <td className="col-num muted-cell">
                              {item.sub_issues_total > 0
                                ? `${item.sub_issues_completed}/${item.sub_issues_total}`
                                : "-"}
                            </td>
                            <td className="col-num muted-cell">
                              {fmtDate(item.github_updated_at)}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            ) : null}

            {tab === "benchmarks" ? (
              <div className="table-surface">
                <table className="reviews-table">
                  <thead>
                    <tr>
                      <th>Suite</th>
                      <th>Metric</th>
                      <th className="col-num">Value</th>
                      <th className="col-num">Delta</th>
                      <th>Status</th>
                      <th>Commit</th>
                      <th>Notes</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.benchmarks.map((b) => (
                      <tr key={b.id}>
                        <td>{b.suite}</td>
                        <td>{b.metric}</td>
                        <td className="col-num mono-cell">
                          {b.value} {b.unit}
                        </td>
                        <td className="col-num mono-cell">
                          {b.delta_pct !== null && b.delta_pct !== undefined
                            ? `${b.delta_pct >= 0 ? "+" : ""}${b.delta_pct.toFixed(2)}%`
                            : "-"}
                        </td>
                        <td>
                          <span className="meta-chip">{b.status}</span>
                        </td>
                        <td className="mono-cell">{b.git_commit || "-"}</td>
                        <td className="muted-cell">{b.notes || "-"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : null}

            {tab === "resources" ? (
              <div className="kb-card-list">
                {data.resources.map((res) => (
                  <article key={res.id} className="kb-card">
                    <div className="kb-pill-row">
                      {(res.languages ?? []).map((l) => (
                        <span key={l} className="meta-chip">
                          {l}
                        </span>
                      ))}
                      {(res.topics ?? []).map((t) => (
                        <span key={t} className="why-category">
                          {t}
                        </span>
                      ))}
                      <span className="mono-cell">{res.id}</span>
                    </div>
                    <div className="kb-item-title">
                      {isSafeHttpURL(res.url) ? (
                        <a
                          href={res.url}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="project-link"
                        >
                          {res.title}
                        </a>
                      ) : (
                        res.title
                      )}
                    </div>
                    <p className="muted-copy">{res.when_to_read}</p>
                    {res.notes ? <p className="muted-cell">{res.notes}</p> : null}
                  </article>
                ))}
              </div>
            ) : null}

            {tab === "reviews" ? (
              <div className="table-surface">
                <table className="reviews-table">
                  <thead>
                    <tr>
                      <th>Review</th>
                      <th>Branch</th>
                      <th>Status</th>
                      <th className="col-num">Rev</th>
                      <th className="col-num">Changes</th>
                      <th className="col-num">Open</th>
                      <th className="col-num">Updated</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.reviews.map((r) => {
                      const href = `/reviews/${encodeURIComponent(r.id)}`;
                      return (
                        <tr
                          key={r.id}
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
                              {r.title}
                            </a>
                          </td>
                          <td className="mono-cell">
                            {r.branch || "-"}
                            {r.base_ref ? ` -> ${r.base_ref}` : ""}
                          </td>
                          <td>
                            <span className={`status-pill status-pill--${r.status}`}>
                              {r.status}
                            </span>
                          </td>
                          <td className="col-num">v{r.current_revision}</td>
                          <td className="col-num">
                            <span className="stat-add">+{r.added_lines}</span>{" "}
                            <span className="stat-del">-{r.deleted_lines}</span>
                          </td>
                          <td className="col-num">{r.open_comment_count}</td>
                          <td className="col-num muted-cell">{fmtDate(r.updated_at)}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            ) : null}

            {tab === "tutorials" ? (
              <div className="table-surface">
                <table className="reviews-table">
                  <thead>
                    <tr>
                      <th>Tutorial</th>
                      <th>Source PR</th>
                      <th>Status</th>
                      <th className="col-num">Progress</th>
                      <th className="col-num">Open Q&amp;A</th>
                      <th className="col-num">Updated</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.tutorials.map((t) => {
                      const href = `/tutorials/${encodeURIComponent(t.id)}`;
                      return (
                        <tr
                          key={t.id}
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
                              {t.title}
                            </a>
                          </td>
                          <td className="mono-cell">{t.review_id || "Standalone"}</td>
                          <td>
                            <span className={`status-pill status-pill--tut-${t.status}`}>
                              {t.status}
                            </span>
                          </td>
                          <td className="col-num">
                            {t.completed_step_count}/{t.step_count}
                          </td>
                          <td className="col-num">{t.open_comment_count}</td>
                          <td className="col-num muted-cell">{fmtDate(t.updated_at)}</td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            ) : null}
          </>
        )}
      </div>
    </AppShell>
  );
}
