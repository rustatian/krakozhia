import { useCallback, useEffect, useRef, useState } from "react";
import { ExternalLink, Pause, Play } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import {
  btnSecondarySm,
  isSafeHttpURL,
  segmentedItem,
  segmentedWrap,
  selectCls,
  tonePill,
  type SemanticTone,
} from "../components/ui";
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
  | "documents"
  | "notes"
  | "reviews"
  | "tutorials"
  | "resources"
  | "github"
  | "benchmarks"
  | "jobs";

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
          // Ignore transient polling failures.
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
    return (
      <code className="font-mono text-xs text-[var(--text-secondary)]">
        {job.target_kind}:{job.target_id}
      </code>
    );
  }

  const tabs: Array<{ id: ProjectTab; label: string; count?: number }> = [
    { id: "overview", label: "Brief" },
    { id: "documents", label: "Documents", count: data?.doc_count },
    { id: "notes", label: "Notes", count: data?.notes.length },
    { id: "reviews", label: "Reviews", count: data?.reviews.length },
    { id: "tutorials", label: "Tutorials", count: data?.tutorials.length },
    { id: "resources", label: "Resources", count: data?.resources.length },
    { id: "github", label: "GitHub", count: data?.github_items.length },
    { id: "benchmarks", label: "Benchmarks", count: data?.benchmarks.length },
    { id: "jobs", label: "Jobs", count: data?.jobs.length },
  ];

  const activeProjectName = data?.project ?? project;

  return (
    <AppShell
      activeSite="projects"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        tab === "jobs" ? (
          <button
            type="button"
            className={btnSecondarySm}
            onClick={() => setJobsPaused((v) => !v)}
          >
            {jobsPaused ? <Play size={12} /> : <Pause size={12} />}
            <span>{jobsPaused ? "Resume" : "Pause"}</span>
          </button>
        ) : null
      }
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <header className="space-y-2">
          <div className="flex items-center gap-1.5 text-xs text-[var(--text-muted)]">
            <a
              href="/"
              className="hover:text-[var(--text-primary)]"
              onClick={(e) => openLink(e, "/")}
            >
              Projects
            </a>
            <span>/</span>
            <span className="font-mono text-[var(--text-secondary)]">{activeProjectName}</span>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-3">
            <h1 className="font-mono text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              {activeProjectName}
            </h1>
            <div className="flex items-center gap-2 text-xs">
              <a
                href={`/learnings?project=${encodeURIComponent(activeProjectName)}`}
                className={btnSecondarySm}
                onClick={(e) =>
                  openLink(e, `/learnings?project=${encodeURIComponent(activeProjectName)}`)
                }
              >
                Project learnings
              </a>
            </div>
          </div>
        </header>

        <div className="overflow-x-auto border-b border-[var(--border-subtle)]">
          <div className="flex items-center gap-1" role="tablist" aria-label="Project sections">
            {tabs.map((t) => {
              const active = tab === t.id;
              return (
                <button
                  key={t.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  className={[
                    "relative flex items-center gap-1.5 px-3 py-2 text-[13px] font-medium whitespace-nowrap border-b-2 transition-colors duration-150",
                    active
                      ? "border-[var(--accent-emerald)] text-[var(--text-primary)]"
                      : "border-transparent text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
                  ].join(" ")}
                  onClick={() => setTab(t.id)}
                >
                  <span>{t.label}</span>
                  {t.count !== undefined ? (
                    <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
                      {t.count}
                    </span>
                  ) : null}
                </button>
              );
            })}
          </div>
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading project...
          </div>
        ) : data ? (
          <>
            {tab === "overview" ? (
              <div className="space-y-5">
                {data.brief ? (
                  <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5 space-y-3">
                    <div className="flex items-center justify-between text-xs text-[var(--text-muted)]">
                      <span className="font-semibold text-[var(--text-primary)]">
                        Synthesized project brief
                      </span>
                      <span className="font-mono">updated {fmtDate(data.brief.updated_at)}</span>
                    </div>
                    <MarkdownText text={data.brief.brief_md} />
                  </section>
                ) : (
                  <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                    No synthesized brief stored for this project yet.
                  </div>
                )}

                {data.github_repos.length > 0 ? (
                  <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-2">
                    <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                      Linked repositories
                    </h2>
                    <div className="space-y-1.5">
                      {data.github_repos.map((repo) => (
                        <div key={repo.full_name} className="text-xs">
                          <span className="font-mono font-medium text-[var(--text-primary)]">
                            {repo.full_name}
                          </span>
                          {repo.description ? (
                            <span className="ml-2 text-[var(--text-secondary)]">
                              {repo.description}
                            </span>
                          ) : null}
                        </div>
                      ))}
                    </div>
                  </section>
                ) : null}
              </div>
            ) : null}

            {tab === "documents" ? (
              <div className="space-y-3">
                {data.doc_types.length > 0 ? (
                  <select
                    aria-label="Filter documents by type"
                    className={selectCls}
                    value={docType}
                    onChange={(e) => setDocType(e.target.value)}
                  >
                    <option value="">All document types</option>
                    {data.doc_types.map((dt) => (
                      <option key={dt} value={dt}>
                        {dt}
                      </option>
                    ))}
                  </select>
                ) : null}

                {data.documents.length === 0 ? (
                  <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                    No documents found.
                  </div>
                ) : (
                  <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                    <table className="w-full border-collapse text-left text-[13px]">
                      <thead>
                        <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                          <th className="px-4 py-2.5">Title</th>
                          <th className="px-3 py-2.5">Type</th>
                          <th className="px-3 py-2.5 text-right">Rev</th>
                          <th className="px-4 py-2.5 text-right">Updated</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[var(--border-subtle)]">
                        {data.documents.map((doc) => {
                          const href = `/document?id=${encodeURIComponent(doc.id)}`;
                          return (
                            <tr
                              key={doc.id}
                              className="cursor-pointer hover:bg-[var(--bg-elevated)]/50 transition-colors duration-150"
                              onClick={() => onNavigate(href)}
                            >
                              <td className="px-4 py-2.5">
                                <a
                                  href={href}
                                  className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    openLink(e, href);
                                  }}
                                >
                                  {doc.title}
                                </a>
                                <div className="font-mono text-[11px] text-[var(--text-muted)]">
                                  {doc.id}
                                </div>
                              </td>
                              <td className="px-3 py-2.5">
                                <span className={tonePill("neutral")}>{doc.doc_type}</span>
                              </td>
                              <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                                v{doc.current_revision}
                              </td>
                              <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                                {fmtDate(doc.updated_at)}
                              </td>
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
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No notes found.
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                  <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                        <th className="px-4 py-2.5">Note</th>
                        <th className="px-3 py-2.5">Type</th>
                        <th className="px-4 py-2.5 text-right">Updated</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.notes.map((n) => {
                        const href = `/note?id=${encodeURIComponent(n.id)}`;
                        return (
                          <tr
                            key={n.id}
                            className="cursor-pointer hover:bg-[var(--bg-elevated)]/50 transition-colors duration-150"
                            onClick={() => onNavigate(href)}
                          >
                            <td className="px-4 py-2.5">
                              <a
                                href={href}
                                className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openLink(e, href);
                                }}
                              >
                                {n.name}
                              </a>
                              {n.summary ? (
                                <div className="text-xs text-[var(--text-muted)] line-clamp-1">
                                  {n.summary}
                                </div>
                              ) : null}
                            </td>
                            <td className="px-3 py-2.5">
                              <span className={tonePill("neutral")}>{n.note_type}</span>
                            </td>
                            <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                              {fmtDate(n.updated_at)}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "reviews" ? (
              data.reviews.length === 0 ? (
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No code reviews for this project.
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                  <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                        <th className="px-4 py-2.5">Review</th>
                        <th className="px-3 py-2.5">Status</th>
                        <th className="px-3 py-2.5 text-right">Rev</th>
                        <th className="px-4 py-2.5 text-right">Updated</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.reviews.map((r) => {
                        const href = `/reviews/${encodeURIComponent(r.id)}`;
                        return (
                          <tr
                            key={r.id}
                            className="cursor-pointer hover:bg-[var(--bg-elevated)]/50 transition-colors duration-150"
                            onClick={() => onNavigate(href)}
                          >
                            <td className="px-4 py-2.5">
                              <a
                                href={href}
                                className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openLink(e, href);
                                }}
                              >
                                {r.title}
                              </a>
                              <div className="font-mono text-[11px] text-[var(--text-muted)]">
                                {r.branch} → {r.base_ref}
                              </div>
                            </td>
                            <td className="px-3 py-2.5">
                              <span className={tonePill("neutral")}>{r.status}</span>
                            </td>
                            <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                              v{r.current_revision}
                            </td>
                            <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                              {fmtDate(r.updated_at)}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "tutorials" ? (
              data.tutorials.length === 0 ? (
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No tutorials for this project.
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                  <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                        <th className="px-4 py-2.5">Tutorial</th>
                        <th className="px-3 py-2.5">Status</th>
                        <th className="px-3 py-2.5 text-right">Steps</th>
                        <th className="px-4 py-2.5 text-right">Updated</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.tutorials.map((t) => {
                        const href = `/tutorials/${encodeURIComponent(t.id)}`;
                        return (
                          <tr
                            key={t.id}
                            className="cursor-pointer hover:bg-[var(--bg-elevated)]/50 transition-colors duration-150"
                            onClick={() => onNavigate(href)}
                          >
                            <td className="px-4 py-2.5">
                              <a
                                href={href}
                                className="font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openLink(e, href);
                                }}
                              >
                                {t.title}
                              </a>
                            </td>
                            <td className="px-3 py-2.5">
                              <span className={tonePill("neutral")}>{t.status}</span>
                            </td>
                            <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                              {t.completed_step_count}/{t.step_count}
                            </td>
                            <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                              {fmtDate(t.updated_at)}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "resources" ? (
              data.resources.length === 0 ? (
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No curated resources for this project.
                </div>
              ) : (
                <div className="space-y-2.5">
                  {data.resources.map((r) => (
                    <div
                      key={r.id}
                      className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-1"
                    >
                      {isSafeHttpURL(r.url) ? (
                        <a
                          href={r.url}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1.5 text-sm font-semibold text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                        >
                          <span>{r.title}</span>
                          <ExternalLink size={12} />
                        </a>
                      ) : (
                        <div className="text-sm font-semibold text-[var(--text-primary)]">
                          {r.title}
                        </div>
                      )}
                      <p className="text-xs text-[var(--text-secondary)]">{r.when_to_read}</p>
                    </div>
                  ))}
                </div>
              )
            ) : null}

            {tab === "github" ? (
              data.github_items.length === 0 ? (
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No synced GitHub items.
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                  <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                        <th className="px-4 py-2.5">Item</th>
                        <th className="px-3 py-2.5">Kind</th>
                        <th className="px-3 py-2.5">State</th>
                        <th className="px-4 py-2.5 text-right">Updated</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.github_items.map((item) => (
                        <tr key={item.id} className="hover:bg-[var(--bg-elevated)]/40">
                          <td className="px-4 py-2.5">
                            {isSafeHttpURL(item.url) ? (
                              <a
                                href={item.url}
                                target="_blank"
                                rel="noopener noreferrer"
                                className="inline-flex items-center gap-1.5 font-medium text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)]"
                              >
                                <span className="font-mono text-xs text-[var(--text-muted)]">
                                  #{item.number}
                                </span>
                                <span>{item.title}</span>
                                <ExternalLink size={11} />
                              </a>
                            ) : (
                              <span>
                                #{item.number} {item.title}
                              </span>
                            )}
                          </td>
                          <td className="px-3 py-2.5">
                            <span className={tonePill("neutral")}>{item.kind}</span>
                          </td>
                          <td className="px-3 py-2.5">
                            <span
                              className={tonePill(
                                item.state.toLowerCase() === "open" ? "emerald" : "neutral",
                              )}
                            >
                              {item.state}
                            </span>
                          </td>
                          <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                            {fmtDate(item.github_updated_at)}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "benchmarks" ? (
              data.benchmarks.length === 0 ? (
                <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                  No benchmarks recorded.
                </div>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                  <table className="w-full border-collapse text-left text-[13px]">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                        <th className="px-4 py-2.5">Suite / Metric</th>
                        <th className="px-3 py-2.5 text-right">Value</th>
                        <th className="px-3 py-2.5 text-right">Delta</th>
                        <th className="px-3 py-2.5">Commit</th>
                        <th className="px-4 py-2.5 text-right">Recorded</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.benchmarks.map((b) => (
                        <tr key={b.id}>
                          <td className="px-4 py-2.5">
                            <div className="font-mono text-xs font-medium text-[var(--text-primary)]">
                              {b.suite} / {b.metric}
                            </div>
                            {b.notes ? (
                              <div className="text-xs text-[var(--text-muted)]">{b.notes}</div>
                            ) : null}
                          </td>
                          <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-primary)]">
                            {b.value} {b.unit}
                          </td>
                          <td className="px-3 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-secondary)]">
                            {b.delta_pct !== undefined && b.delta_pct !== null
                              ? `${b.delta_pct > 0 ? "+" : ""}${b.delta_pct.toFixed(1)}%`
                              : "-"}
                          </td>
                          <td className="px-3 py-2.5 font-mono text-xs text-[var(--text-muted)]">
                            {b.git_commit ? b.git_commit.slice(0, 7) : "-"}
                          </td>
                          <td className="px-4 py-2.5 text-right font-mono text-xs tabular-nums text-[var(--text-muted)]">
                            {fmtDate(b.recorded_at)}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )
            ) : null}

            {tab === "jobs" ? (
              <div className="space-y-3">
                <div className={segmentedWrap} role="tablist" aria-label="Filter project jobs">
                  {(["", "running", "pending", "failed", "done"] as const).map((st) => (
                    <button
                      key={st || "all"}
                      type="button"
                      role="tab"
                      aria-selected={jobStatus === st}
                      className={segmentedItem(jobStatus === st)}
                      onClick={() => setJobStatus(st)}
                    >
                      {st === "" ? "All" : `${data.job_counts?.[st] ?? 0} ${st}`}
                    </button>
                  ))}
                </div>
                {data.jobs.length === 0 ? (
                  <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-12 text-center text-[13px] text-[var(--text-secondary)]">
                    No matching jobs.
                  </div>
                ) : (
                  <div className="overflow-x-auto rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
                    <table className="w-full border-collapse text-left text-[13px]">
                      <thead>
                        <tr className="border-b border-[var(--border-subtle)] text-xs font-medium text-[var(--text-muted)]">
                          <th className="px-4 py-2.5">ID</th>
                          <th className="px-3 py-2.5">Status</th>
                          <th className="px-3 py-2.5">Type</th>
                          <th className="px-3 py-2.5">Target</th>
                          <th className="px-3 py-2.5 text-right">Attempts</th>
                          <th className="px-3 py-2.5 text-right">Updated</th>
                          <th className="px-4 py-2.5">Error</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-[var(--border-subtle)]">
                        {data.jobs.map((j) => (
                          <tr key={j.id}>
                            <td className="px-4 py-2.5 font-mono text-xs tabular-nums text-[var(--text-muted)]">
                              {j.id}
                            </td>
                            <td className="px-3 py-2.5">
                              <span className={tonePill(jobTone(j.status))}>{j.status}</span>
                            </td>
                            <td className="px-3 py-2.5 font-mono text-xs text-[var(--text-primary)]">
                              {j.job_type}
                            </td>
                            <td className="px-3 py-2.5">{renderJobTarget(j)}</td>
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
            ) : null}
          </>
        ) : (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Project not found.
          </div>
        )}
      </div>
    </AppShell>
  );
}
