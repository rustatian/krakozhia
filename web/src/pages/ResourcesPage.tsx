import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { ExternalLink, Pencil, Plus, Trash2, X } from "lucide-react";
import { AppShell } from "../components/AppShell";
import {
  btnDangerSm,
  btnGhostSm,
  btnPrimarySm,
  inputCls,
  isSafeHttpURL,
  selectCls,
  textareaCls,
  tonePill,
} from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import { deleteUIResource, fetchResources, saveUIResource } from "../uiApi";
import type { KBResource, UIResourcesResponse } from "../uiTypes";

interface ResourcesPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

interface ResourceFormState {
  id: string;
  editing: boolean;
  title: string;
  url: string;
  project: string;
  languages: string;
  topics: string;
  whenToRead: string;
  notes: string;
}

const EMPTY_FORM: ResourceFormState = {
  id: "",
  editing: false,
  title: "",
  url: "",
  project: "",
  languages: "",
  topics: "",
  whenToRead: "",
  notes: "",
};

export function ResourcesPage({
  theme,
  onToggleTheme,
  onNavigate,
}: ResourcesPageProps) {
  const initParams = new URLSearchParams(window.location.search);
  const [project, setProject] = useState(() => initParams.get("project") || "");
  const [language, setLanguage] = useState(() => initParams.get("language") || "");
  const [topic, setTopic] = useState(() => initParams.get("topic") || "");
  const [query, setQuery] = useState(() => initParams.get("q") || "");

  const [data, setData] = useState<UIResourcesResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [formOpen, setFormOpen] = useState(false);
  const [form, setForm] = useState<ResourceFormState>(EMPTY_FORM);
  const [saving, setSaving] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const reqGuardRef = useRef<LatestRequestGuard | null>(null);
  reqGuardRef.current ??= createLatestRequestGuard();

  const load = useCallback(async () => {
    const req = reqGuardRef.current!.next();
    setLoading(true);
    try {
      const res = await fetchResources({ project, language, topic, query, signal: req.signal });
      if (!req.isCurrent()) {
        return;
      }
      setData(res);
      setError(null);
    } catch (err) {
      if (!req.isCurrent()) {
        return;
      }
      setError(err instanceof Error ? err.message : "Failed to load resources");
    } finally {
      if (req.isCurrent()) {
        setLoading(false);
      }
    }
  }, [project, language, topic, query]);

  useEffect(() => {
    const guard = reqGuardRef.current!;
    const timer = window.setTimeout(() => {
      void load();
    }, query ? 150 : 0);
    return () => {
      window.clearTimeout(timer);
      guard.abort();
    };
  }, [load, query]);

  function startEdit(res: KBResource) {
    setForm({
      id: res.id,
      editing: true,
      title: res.title,
      url: res.url,
      project: res.project,
      languages: (res.languages ?? []).join(", "),
      topics: (res.topics ?? []).join(", "),
      whenToRead: res.when_to_read,
      notes: res.notes ?? "",
    });
    setFormOpen(true);
    window.scrollTo({ top: 0, behavior: "smooth" });
  }

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError(null);
    try {
      await saveUIResource({
        id: form.id.trim() || undefined,
        project: form.project,
        languages: form.languages
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        topics: form.topics
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        title: form.title.trim(),
        url: form.url.trim(),
        when_to_read: form.whenToRead.trim(),
        notes: form.notes.trim(),
      });
      setForm(EMPTY_FORM);
      setFormOpen(false);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save resource");
    } finally {
      setSaving(false);
    }
  }

  async function handleDelete(id: string) {
    setBusyId(id);
    setError(null);
    try {
      await deleteUIResource(id);
      if (form.editing && form.id === id) {
        setForm(EMPTY_FORM);
        setFormOpen(false);
      }
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete resource");
    } finally {
      setBusyId(null);
    }
  }

  return (
    <AppShell
      activeSite="resources"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        <button
          type="button"
          className={btnPrimarySm}
          onClick={() => {
            setForm(EMPTY_FORM);
            setFormOpen((v) => !v);
          }}
        >
          <Plus size={13} />
          <span>Add resource</span>
        </button>
      }
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="space-y-1">
          <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
            Reading resources
          </h1>
          <p className="text-[13px] text-[var(--text-secondary)]">
            Curated external documentation injected into coding sessions by project, language, and topic.
          </p>
        </div>

        {formOpen ? (
          <form
            onSubmit={(e) => void handleSave(e)}
            className="rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)] p-4 space-y-3"
          >
            <div className="flex items-center justify-between">
              <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                {form.editing ? `Edit resource (${form.id})` : "Add reading resource"}
              </h2>
              <button
                type="button"
                className={btnGhostSm}
                onClick={() => {
                  setForm(EMPTY_FORM);
                  setFormOpen(false);
                }}
              >
                <X size={14} />
              </button>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  ID (optional)
                </span>
                <input
                  type="text"
                  disabled={form.editing}
                  className={`${inputCls} w-full font-mono disabled:opacity-60`}
                  placeholder="auto-generated-from-title"
                  value={form.id}
                  onChange={(e) => setForm((f) => ({ ...f, id: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Project
                </span>
                <select
                  className={`${selectCls} w-full`}
                  value={form.project}
                  onChange={(e) => setForm((f) => ({ ...f, project: e.target.value }))}
                >
                  <option value="">general</option>
                  {form.project && !(data?.projects ?? []).includes(form.project) ? (
                    <option value={form.project}>{form.project}</option>
                  ) : null}
                  {(data?.projects ?? []).map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Title
                </span>
                <input
                  type="text"
                  required
                  className={`${inputCls} w-full`}
                  value={form.title}
                  onChange={(e) => setForm((f) => ({ ...f, title: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  URL
                </span>
                <input
                  type="url"
                  required
                  className={`${inputCls} w-full font-mono`}
                  value={form.url}
                  onChange={(e) => setForm((f) => ({ ...f, url: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Languages (comma-separated)
                </span>
                <input
                  type="text"
                  className={`${inputCls} w-full font-mono`}
                  placeholder="go, rust"
                  value={form.languages}
                  onChange={(e) => setForm((f) => ({ ...f, languages: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Topics (comma-separated)
                </span>
                <input
                  type="text"
                  className={`${inputCls} w-full font-mono`}
                  placeholder="performance, concurrency"
                  value={form.topics}
                  onChange={(e) => setForm((f) => ({ ...f, topics: e.target.value }))}
                />
              </label>
            </div>

            <label className="block space-y-1">
              <span className="block text-xs font-medium text-[var(--text-secondary)]">
                When to read
              </span>
              <textarea
                rows={2}
                required
                className={textareaCls}
                placeholder="Read when optimizing hot Go loops"
                value={form.whenToRead}
                onChange={(e) => setForm((f) => ({ ...f, whenToRead: e.target.value }))}
              />
            </label>

            <label className="block space-y-1">
              <span className="block text-xs font-medium text-[var(--text-secondary)]">
                Notes (optional)
              </span>
              <textarea
                rows={3}
                className={textareaCls}
                value={form.notes}
                onChange={(e) => setForm((f) => ({ ...f, notes: e.target.value }))}
              />
            </label>

            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                className={btnGhostSm}
                disabled={saving}
                onClick={() => {
                  setForm(EMPTY_FORM);
                  setFormOpen(false);
                }}
              >
                Cancel
              </button>
              <button type="submit" className={btnPrimarySm} disabled={saving}>
                {saving ? "Saving..." : form.editing ? "Update resource" : "Save resource"}
              </button>
            </div>
          </form>
        ) : null}

        <div className="flex flex-wrap items-center gap-2">
          <select
            className={selectCls}
            aria-label="Filter by project"
            value={project}
            onChange={(e) => setProject(e.target.value)}
          >
            <option value="">All projects</option>
            <option value="general">General</option>
            {(data?.projects ?? []).map((p) => (
              <option key={p} value={p}>
                {p}
              </option>
            ))}
          </select>

          <select
            className={selectCls}
            aria-label="Filter by language"
            value={language}
            onChange={(e) => setLanguage(e.target.value)}
          >
            <option value="">All languages</option>
            <option value="none">No language</option>
            {(data?.languages ?? []).map((l) => (
              <option key={l} value={l}>
                {l}
              </option>
            ))}
          </select>

          <select
            className={selectCls}
            aria-label="Filter by topic"
            value={topic}
            onChange={(e) => setTopic(e.target.value)}
          >
            <option value="">All topics</option>
            {(data?.topics ?? []).map((t) => (
              <option key={t} value={t}>
                {t}
              </option>
            ))}
          </select>

          <input
            type="search"
            className={`${inputCls} w-56`}
            placeholder="Search resources..."
            aria-label="Search resources"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading resources...
          </div>
        ) : !data || data.resources.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            No matching resources.
          </div>
        ) : (
          <div className="space-y-3">
            {data.resources.map((res) => (
              <article
                key={res.id}
                className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-2"
              >
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="space-y-1 min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className={tonePill("sky")}>{res.project || "general"}</span>
                      {(res.languages ?? []).map((lang) => (
                        <span key={lang} className={tonePill("neutral")}>
                          {lang}
                        </span>
                      ))}
                      {(res.topics ?? []).map((t) => (
                        <span key={t} className={tonePill("emerald")}>
                          {t}
                        </span>
                      ))}
                      <span className="font-mono text-[11px] text-[var(--text-muted)]">
                        {fmtDate(res.updated_at)}
                      </span>
                    </div>
                    {isSafeHttpURL(res.url) ? (
                      <a
                        href={res.url}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="inline-flex items-center gap-1.5 text-sm font-semibold text-[var(--text-primary)] hover:text-[var(--accent-emerald-text)] transition-colors duration-150"
                      >
                        <span>{res.title}</span>
                        <ExternalLink size={12} />
                      </a>
                    ) : (
                      <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                        {res.title}
                      </h2>
                    )}
                  </div>

                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      className={btnGhostSm}
                      onClick={() => startEdit(res)}
                      aria-label={`Edit ${res.title}`}
                    >
                      <Pencil size={13} />
                    </button>
                    <button
                      type="button"
                      className={btnDangerSm}
                      disabled={busyId === res.id}
                      onClick={() => void handleDelete(res.id)}
                      aria-label={`Delete ${res.title}`}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </div>

                <p className="text-[13px] text-[var(--text-secondary)]">
                  <strong className="font-medium text-[var(--text-primary)]">When to read: </strong>
                  {res.when_to_read}
                </p>

                {res.notes ? (
                  <p className="text-xs text-[var(--text-muted)] whitespace-pre-wrap">
                    {res.notes}
                  </p>
                ) : null}
              </article>
            ))}
          </div>
        )}
      </div>
    </AppShell>
  );
}
