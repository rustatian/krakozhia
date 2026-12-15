import { useCallback, useEffect, useRef, useState } from "react";
import { Pencil, Plus, Trash2 } from "lucide-react";
import { AppShell } from "../components/AppShell";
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

function isSafeHttpURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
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

  async function handleSave(e: React.FormEvent) {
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
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Resources</span>
        </>
      }
      topbarRight={
        <button
          type="button"
          className="btn-primary btn-sm"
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
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Curated Reading Resources</h1>
            <p className="list-subtitle">
              Authoritative external references injected into sessions by project, language, and topic.
            </p>
          </div>
        </div>

        <div className="kb-toolbar">
          <div className="list-filters">
            <select
              className="control-select"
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
              className="control-select"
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
              className="control-select"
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
              className="control-input"
              placeholder="Search resources..."
              aria-label="Search resources"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        </div>

        {error ? <div className="banner-error">{error}</div> : null}

        {formOpen ? (
          <section className="kb-card" style={{ marginBottom: 16 }}>
            <div className="kb-card-head">
              <h2>{form.editing ? `Edit Resource: ${form.id}` : "Add Curated Resource"}</h2>
            </div>
            <form className="kb-form-grid" onSubmit={(e) => void handleSave(e)}>
              <label className="kb-field">
                <span className="kb-field-label">Title</span>
                <input
                  type="text"
                  className="control-input"
                  required
                  value={form.title}
                  placeholder="The Rust Performance Book: Benchmarking"
                  onChange={(e) => setForm((f) => ({ ...f, title: e.target.value }))}
                />
              </label>
              <label className="kb-field">
                <span className="kb-field-label">URL</span>
                <input
                  type="url"
                  className="control-input"
                  required
                  value={form.url}
                  placeholder="https://nnethercote.github.io/perf-book/benchmarking.html"
                  onChange={(e) => setForm((f) => ({ ...f, url: e.target.value }))}
                />
              </label>
              <label className="kb-field">
                <span className="kb-field-label">Project</span>
                <select
                  className="control-select"
                  value={form.project}
                  onChange={(e) => setForm((f) => ({ ...f, project: e.target.value }))}
                >
                  <option value="">general (all projects)</option>
                  {(data?.projects ?? []).map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                </select>
              </label>
              <label className="kb-field">
                <span className="kb-field-label">Languages</span>
                <input
                  type="text"
                  className="control-input"
                  value={form.languages}
                  placeholder="rust, go (empty = all)"
                  onChange={(e) => setForm((f) => ({ ...f, languages: e.target.value }))}
                />
              </label>
              <label className="kb-field">
                <span className="kb-field-label">Topics</span>
                <input
                  type="text"
                  className="control-input"
                  value={form.topics}
                  placeholder="benchmarking, performance"
                  onChange={(e) => setForm((f) => ({ ...f, topics: e.target.value }))}
                />
              </label>
              <label className="kb-field">
                <span className="kb-field-label">
                  ID {!form.editing ? "(optional)" : ""}
                </span>
                <input
                  type="text"
                  className="control-input mono"
                  value={form.id}
                  readOnly={form.editing}
                  placeholder="auto-generated from title"
                  onChange={(e) => setForm((f) => ({ ...f, id: e.target.value }))}
                />
              </label>
              <label className="kb-field kb-field--wide">
                <span className="kb-field-label">When to read</span>
                <textarea
                  className="composer-textarea"
                  rows={2}
                  required
                  value={form.whenToRead}
                  placeholder="Read before writing, running, or interpreting benchmarks."
                  onChange={(e) => setForm((f) => ({ ...f, whenToRead: e.target.value }))}
                />
              </label>
              <label className="kb-field kb-field--wide">
                <span className="kb-field-label">Notes (optional)</span>
                <textarea
                  className="composer-textarea"
                  rows={2}
                  value={form.notes}
                  placeholder="Key takeaways, caveats, or section anchors to check."
                  onChange={(e) => setForm((f) => ({ ...f, notes: e.target.value }))}
                />
              </label>
              <div className="kb-field--wide action-group">
                <button type="submit" className="btn-primary" disabled={saving}>
                  {saving ? "Saving..." : form.editing ? "Update resource" : "Save resource"}
                </button>
                <button
                  type="button"
                  className="btn-ghost"
                  onClick={() => {
                    setForm(EMPTY_FORM);
                    setFormOpen(false);
                  }}
                >
                  Cancel
                </button>
              </div>
            </form>
          </section>
        ) : null}

        {loading && !data ? (
          <div className="empty-state">Loading resources...</div>
        ) : !data || data.resources.length === 0 ? (
          <div className="empty-state">No matching curated resources.</div>
        ) : (
          <div className="kb-card-list">
            {data.resources.map((res) => (
              <article key={res.id} className="kb-card kb-learning-card">
                <div className="kb-learning-actions">
                  <button
                    type="button"
                    className="icon-btn"
                    title={`Edit ${res.id}`}
                    aria-label={`Edit ${res.id}`}
                    onClick={() => startEdit(res)}
                  >
                    <Pencil size={13} />
                  </button>
                  <button
                    type="button"
                    className="icon-btn kb-btn-err"
                    title={`Delete ${res.id}`}
                    aria-label={`Delete ${res.id}`}
                    disabled={busyId === res.id}
                    onClick={() => void handleDelete(res.id)}
                  >
                    <Trash2 size={13} />
                  </button>
                </div>
                <div className="kb-learning-body">
                  <div className="kb-pill-row">
                    <span className="status-pill status-pill--open">
                      {res.project || "general"}
                    </span>
                    {(res.languages ?? []).map((lang) => (
                      <span key={lang} className="meta-chip">
                        {lang}
                      </span>
                    ))}
                    {(res.topics ?? []).map((tp) => (
                      <span key={tp} className="why-category">
                        {tp}
                      </span>
                    ))}
                    <span className="mono-cell">{res.id}</span>
                    <span className="muted-cell">{fmtDate(res.updated_at)}</span>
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
                  <div className="mono-cell kb-resource-url">
                    {isSafeHttpURL(res.url) ? (
                      <a href={res.url} target="_blank" rel="noopener noreferrer">
                        {res.url}
                      </a>
                    ) : (
                      res.url
                    )}
                  </div>
                  <div className="kb-item-content">{res.when_to_read}</div>
                  {res.notes ? (
                    <div className="kb-subbox">
                      <div className="kb-subbox-label">Notes</div>
                      <div className="kb-subbox-body">{res.notes}</div>
                    </div>
                  ) : null}
                </div>
              </article>
            ))}
          </div>
        )}
      </div>
    </AppShell>
  );
}
