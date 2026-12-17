import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Archive, Check, Plus, Sparkles, Trash2, X } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { MergeLearningsModal } from "../components/MergeLearningsModal";
import {
  btnDangerSm,
  btnEmeraldSm,
  btnGhostSm,
  btnPrimarySm,
  btnSecondarySm,
  inputCls,
  segmentedItem,
  segmentedWrap,
  selectCls,
  textareaCls,
  tonePill,
  type SemanticTone,
} from "../components/ui";
import type { UITheme } from "../lib/highlight";
import {
  LEARNING_CATEGORIES,
  MAX_MERGE_LEARNINGS,
  isMergeableLearningStatus,
  parseLanguageInput,
  toggleCardOverlapGroup,
  toggleMergeSelection,
  toggleOverlapSelection,
} from "../lib/learningMergeUtils";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import { slugifyLearningID } from "../lib/uiHelpers";
import {
  deleteUILearning,
  fetchLearnings,
  saveUILearning,
  updateUILearningLanguages,
  updateUILearningProject,
  updateUILearningStatus,
} from "../uiApi";
import type { UILearningsResponse } from "../uiTypes";

interface LearningsPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

const STATUS_TABS = [
  { value: "active", label: "Active" },
  { value: "candidate", label: "Candidate" },
  { value: "promoted", label: "Promoted" },
  { value: "archived", label: "Archived" },
  { value: "rejected", label: "Rejected" },
  { value: "all", label: "All" },
];

interface NewLearningFormState {
  id: string;
  project: string;
  languages: string;
  category: string;
  title: string;
  content: string;
  evidence: string;
  status: "active" | "candidate";
}

const EMPTY_NEW_FORM: NewLearningFormState = {
  id: "",
  project: "",
  languages: "",
  category: "engineering",
  title: "",
  content: "",
  evidence: "",
  status: "active",
};

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

function fmtSimPct(dist: number): string {
  const pct = Math.max(0, Math.min(100, Math.round((1 - dist) * 100)));
  return `${pct}% similar`;
}

function learningStatusTone(status: string): SemanticTone {
  switch (status) {
    case "active":
    case "promoted":
      return "emerald";
    case "candidate":
      return "amber";
    case "rejected":
      return "rose";
    default:
      return "neutral";
  }
}

export function LearningsPage({
  theme,
  onToggleTheme,
  onNavigate,
}: LearningsPageProps) {
  const initParams = new URLSearchParams(window.location.search);
  const [status, setStatus] = useState(() => initParams.get("status") || "active");
  const [project, setProject] = useState(() => initParams.get("project") || "");
  const [language, setLanguage] = useState(() => initParams.get("language") || "");
  const [query, setQuery] = useState(() => initParams.get("q") || "");
  const [langDrafts, setLangDrafts] = useState<Record<string, string>>({});
  const [data, setData] = useState<UILearningsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmDeleteID, setConfirmDeleteID] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [warningNotice, setWarningNotice] = useState<string | null>(null);
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [mergeModalIds, setMergeModalIds] = useState<string[] | null>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [createForm, setCreateForm] = useState<NewLearningFormState>(EMPTY_NEW_FORM);
  const [creating, setCreating] = useState(false);

  const reqGuardRef = useRef<LatestRequestGuard | null>(null);
  reqGuardRef.current ??= createLatestRequestGuard();
  const selectedSet = new Set(selectedIds);

  const load = useCallback(async () => {
    const req = reqGuardRef.current!.next();
    setLoading(true);
    try {
      const res = await fetchLearnings({ status, project, language, query, signal: req.signal });
      if (!req.isCurrent()) {
        return;
      }
      setData(res);
      setLangDrafts(() => {
        const next: Record<string, string> = {};
        for (const l of res.learnings) {
          next[l.id] = (l.languages ?? []).join(", ");
        }
        return next;
      });
      setError(null);
    } catch (err) {
      if (!req.isCurrent()) {
        return;
      }
      setError(err instanceof Error ? err.message : "Failed to load learnings");
    } finally {
      if (req.isCurrent()) {
        setLoading(false);
      }
    }
  }, [status, project, language, query]);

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

  async function runAction(id: string, fn: () => Promise<unknown>, dropSelection = false) {
    setBusyId(id);
    setError(null);
    try {
      await fn();
      if (dropSelection) {
        setSelectedIds((prev) => prev.filter((item) => item !== id));
      }
      setConfirmDeleteID(null);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Action failed");
    } finally {
      setBusyId(null);
    }
  }

  async function handleCreateSubmit(e: FormEvent) {
    e.preventDefault();
    if (!createForm.title.trim() || !createForm.content.trim() || creating) {
      return;
    }
    const targetID = createForm.id.trim() || slugifyLearningID(createForm.title);
    if (!targetID) {
      setError("Enter an explicit ASCII ID slug because the title contains no ASCII letters or digits.");
      return;
    }
    setCreating(true);
    setError(null);
    setWarningNotice(null);
    try {
      const saved = await saveUILearning({
        id: targetID,
        project: createForm.project,
        languages: parseLanguageInput(createForm.languages),
        category: createForm.category,
        title: createForm.title.trim(),
        content: createForm.content.trim(),
        evidence: createForm.evidence.trim() || undefined,
        status: createForm.status,
        create_only: true,
      });
      if (saved.warning) {
        setWarningNotice(saved.warning);
      }
      setCreateForm(EMPTY_NEW_FORM);
      setCreateOpen(false);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save learning");
    } finally {
      setCreating(false);
    }
  }

  return (
    <AppShell
      activeSite="learnings"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        <button
          type="button"
          className={btnPrimarySm}
          onClick={() => setCreateOpen((v) => !v)}
        >
          <Plus size={13} />
          <span>New learning</span>
        </button>
      }
    >
      <div className="mx-auto max-w-6xl px-4 sm:px-6 py-8 space-y-6">
        <div className="space-y-1">
          <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
            Learnings
          </h1>
          <p className="text-[13px] text-[var(--text-secondary)]">
            Create, approve, scope, merge, archive, or delete engineering rules injected into coding agents and review audits.
          </p>
        </div>

        {createOpen ? (
          <form
            onSubmit={(e) => void handleCreateSubmit(e)}
            className="rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)] p-4 space-y-3"
          >
            <div className="flex items-center justify-between">
              <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                Create learning
              </h2>
              <button
                type="button"
                className={btnGhostSm}
                onClick={() => setCreateOpen(false)}
              >
                <X size={14} />
              </button>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  ID slug (optional)
                </span>
                <input
                  type="text"
                  className={`${inputCls} w-full font-mono`}
                  placeholder="auto-generated-from-title"
                  value={createForm.id}
                  onChange={(e) => setCreateForm((f) => ({ ...f, id: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Category
                </span>
                <select
                  className={`${selectCls} w-full`}
                  value={createForm.category}
                  onChange={(e) => setCreateForm((f) => ({ ...f, category: e.target.value }))}
                >
                  {LEARNING_CATEGORIES.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Project
                </span>
                <select
                  className={`${selectCls} w-full`}
                  value={createForm.project}
                  onChange={(e) => setCreateForm((f) => ({ ...f, project: e.target.value }))}
                >
                  <option value="">general</option>
                  {(data?.projects ?? []).map((p) => (
                    <option key={p} value={p}>
                      {p}
                    </option>
                  ))}
                </select>
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Status
                </span>
                <select
                  className={`${selectCls} w-full`}
                  value={createForm.status}
                  onChange={(e) =>
                    setCreateForm((f) => ({
                      ...f,
                      status: e.target.value === "candidate" ? "candidate" : "active",
                    }))
                  }
                >
                  <option value="active">active</option>
                  <option value="candidate">candidate</option>
                </select>
              </label>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Title
                </span>
                <input
                  type="text"
                  required
                  className={`${inputCls} w-full`}
                  placeholder="Short imperative rule title"
                  value={createForm.title}
                  onChange={(e) => setCreateForm((f) => ({ ...f, title: e.target.value }))}
                />
              </label>
              <label className="space-y-1">
                <span className="block text-xs font-medium text-[var(--text-secondary)]">
                  Languages (comma-separated, empty = all)
                </span>
                <input
                  type="text"
                  className={`${inputCls} w-full font-mono`}
                  placeholder="go, rust, typescript"
                  value={createForm.languages}
                  onChange={(e) => setCreateForm((f) => ({ ...f, languages: e.target.value }))}
                />
              </label>
            </div>

            <label className="block space-y-1">
              <span className="block text-xs font-medium text-[var(--text-secondary)]">
                Rule content
              </span>
              <textarea
                rows={3}
                required
                className={textareaCls}
                placeholder="Write a concise, enforceable engineering rule..."
                value={createForm.content}
                onChange={(e) => setCreateForm((f) => ({ ...f, content: e.target.value }))}
              />
            </label>

            <label className="block space-y-1">
              <span className="block text-xs font-medium text-[var(--text-secondary)]">
                Evidence (optional)
              </span>
              <input
                type="text"
                className={`${inputCls} w-full`}
                placeholder="Incident, PR, or commit reference supporting this rule"
                value={createForm.evidence}
                onChange={(e) => setCreateForm((f) => ({ ...f, evidence: e.target.value }))}
              />
            </label>

            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                className={btnGhostSm}
                disabled={creating}
                onClick={() => setCreateOpen(false)}
              >
                Cancel
              </button>
              <button type="submit" className={btnPrimarySm} disabled={creating}>
                {creating ? "Saving..." : "Save learning"}
              </button>
            </div>
          </form>
        ) : null}

        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className={segmentedWrap} role="tablist" aria-label="Filter learnings by status">
            {STATUS_TABS.map((t) => (
              <button
                key={t.value}
                type="button"
                role="tab"
                aria-selected={status === t.value}
                className={segmentedItem(status === t.value)}
                onClick={() => setStatus(t.value)}
              >
                {t.label}
              </button>
            ))}
          </div>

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

            <input
              type="search"
              className={`${inputCls} w-52`}
              placeholder="Search learnings..."
              aria-label="Search learnings"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        </div>

        {selectedIds.length > 0 ? (
          <div
            className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] px-3.5 py-2.5"
            role="region"
            aria-label="Selected learnings for AI merge"
          >
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="text-xs font-medium text-[var(--accent-emerald-text)]">
                {selectedIds.length} selected
                {selectedIds.length >= MAX_MERGE_LEARNINGS ? ` (max ${MAX_MERGE_LEARNINGS})` : ""}
              </span>
              {selectedIds.map((id) => (
                <button
                  key={id}
                  type="button"
                  className="inline-flex items-center gap-1 rounded border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-primary)]"
                  onClick={() => setSelectedIds((prev) => prev.filter((item) => item !== id))}
                >
                  <span>{id}</span>
                  <X size={10} />
                </button>
              ))}
            </div>
            <div className="flex items-center gap-2">
              <button type="button" className={btnGhostSm} onClick={() => setSelectedIds([])}>
                Clear
              </button>
              <button
                type="button"
                className={btnPrimarySm}
                disabled={selectedIds.length < 2 || busyId !== null}
                onClick={() => setMergeModalIds(selectedIds)}
              >
                <Sparkles size={12} />
                <span>Merge {selectedIds.length} with AI</span>
              </button>
            </div>
          </div>
        ) : null}

        {warningNotice ? (
          <div className="flex items-start justify-between gap-3 rounded-lg border border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-amber-text)]">
            <span>{warningNotice}</span>
            <button
              type="button"
              className="rounded p-0.5 hover:bg-black/10 transition-colors duration-150"
              aria-label="Dismiss warning"
              onClick={() => setWarningNotice(null)}
            >
              <X size={14} />
            </button>
          </div>
        ) : null}

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading learnings...
          </div>
        ) : !data || data.learnings.length === 0 ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            No matching learnings.
          </div>
        ) : (
          <div className="space-y-3">
            {data.learnings.map((l) => {
              const editable = isMergeableLearningStatus(l.status);
              const overlaps = data.overlaps[l.id] ?? [];
              const mergeableOverlapIds = overlaps
                .filter((ov) => isMergeableLearningStatus(ov.status))
                .map((ov) => ov.id);
              const selectedOverlapIds = mergeableOverlapIds.filter((id) => selectedSet.has(id));
              const groupAllSelected =
                editable &&
                selectedSet.has(l.id) &&
                mergeableOverlapIds.length > 0 &&
                selectedOverlapIds.length === mergeableOverlapIds.length;
              const isBusy = busyId === l.id;

              return (
                <article
                  key={l.id}
                  className={[
                    "rounded-xl border bg-[var(--bg-surface)] p-4 space-y-3 transition-colors duration-150",
                    selectedSet.has(l.id)
                      ? "border-[var(--accent-emerald-border)]"
                      : "border-[var(--border-subtle)]",
                  ].join(" ")}
                >
                  <div className="flex flex-wrap items-start justify-between gap-3">
                    <div className="flex items-start gap-2.5 min-w-0">
                      {editable ? (
                        <input
                          type="checkbox"
                          className="mt-1 h-4 w-4 accent-emerald-500"
                          aria-label={`Select ${l.id} for AI merge`}
                          checked={selectedSet.has(l.id)}
                          disabled={
                            isBusy ||
                            (!selectedSet.has(l.id) && selectedIds.length >= MAX_MERGE_LEARNINGS)
                          }
                          onChange={() =>
                            setSelectedIds((prev) => toggleMergeSelection(prev, l.id))
                          }
                        />
                      ) : null}
                      <div className="space-y-1.5 min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className={tonePill(learningStatusTone(l.status))}>
                            {l.status}
                          </span>
                          <span className={tonePill("neutral")}>{l.category}</span>
                          <span className={tonePill("sky")}>{l.project || "general"}</span>
                          {(l.languages ?? []).map((lang) => (
                            <span key={lang} className={tonePill("neutral")}>
                              {lang}
                            </span>
                          ))}
                          <span className="font-mono text-[11px] text-[var(--text-muted)]">
                            {l.id}
                          </span>
                          <span className="text-[11px] text-[var(--text-muted)]">
                            {fmtDate(l.updated_at)}
                          </span>
                        </div>
                        <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                          {l.title}
                        </h2>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5">
                      {l.status === "candidate" ? (
                        <button
                          type="button"
                          className={btnEmeraldSm}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(l.id, () => updateUILearningStatus(l.id, "active"))
                          }
                        >
                          <Check size={12} />
                          <span>Approve</span>
                        </button>
                      ) : null}
                      {l.status === "active" ? (
                        <button
                          type="button"
                          className={btnSecondarySm}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(
                              l.id,
                              () => updateUILearningStatus(l.id, "archived"),
                              true,
                            )
                          }
                        >
                          <Archive size={12} />
                          <span>Archive</span>
                        </button>
                      ) : null}
                      {l.status === "candidate" || l.status === "active" ? (
                        <button
                          type="button"
                          className={btnDangerSm}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(
                              l.id,
                              () => updateUILearningStatus(l.id, "rejected"),
                              true,
                            )
                          }
                        >
                          <X size={12} />
                          <span>Reject</span>
                        </button>
                      ) : null}
                      {confirmDeleteID === l.id ? (
                        <>
                          <button
                            type="button"
                            className={btnDangerSm}
                            disabled={isBusy}
                            onClick={() =>
                              void runAction(l.id, () => deleteUILearning(l.id), true)
                            }
                          >
                            Confirm delete
                          </button>
                          <button
                            type="button"
                            className={btnGhostSm}
                            disabled={isBusy}
                            onClick={() => setConfirmDeleteID(null)}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className={btnGhostSm}
                          disabled={isBusy}
                          aria-label={`Delete learning ${l.id}`}
                          title="Delete learning"
                          onClick={() => setConfirmDeleteID(l.id)}
                        >
                          <Trash2 size={13} />
                        </button>
                      )}
                    </div>
                  </div>

                  <p className="text-[13px] leading-relaxed text-[var(--text-secondary)]">
                    {l.content}
                  </p>

                  {l.evidence ? (
                    <div className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)]/60 px-3 py-2 text-xs text-[var(--text-muted)]">
                      <span className="font-medium text-[var(--text-secondary)]">Evidence: </span>
                      {l.evidence}
                    </div>
                  ) : null}

                  {overlaps.length > 0 ? (
                    <div className="rounded-lg border border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)]/50 p-3 space-y-2">
                      <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                        <span className="font-medium text-[var(--accent-amber-text)]">
                          Similar existing learnings ({overlaps.length})
                        </span>
                        {editable && mergeableOverlapIds.length > 0 ? (
                          <button
                            type="button"
                            className={btnSecondarySm}
                            disabled={
                              isBusy ||
                              (!groupAllSelected && selectedIds.length >= MAX_MERGE_LEARNINGS)
                            }
                            onClick={() =>
                              setSelectedIds((prev) =>
                                toggleCardOverlapGroup(prev, l.id, mergeableOverlapIds),
                              )
                            }
                          >
                            {groupAllSelected ? "Deselect overlap group" : "Select group to merge"}
                          </button>
                        ) : null}
                      </div>
                      <div className="space-y-1">
                        {overlaps.map((ov) => {
                          const canSelectOv = isMergeableLearningStatus(ov.status);
                          const ovChecked = selectedSet.has(ov.id);
                          const ovDisabled =
                            isBusy ||
                            (!ovChecked &&
                              selectedIds.length + (selectedSet.has(l.id) ? 1 : 2) >
                                MAX_MERGE_LEARNINGS);
                          return (
                            <div
                              key={ov.id}
                              className="flex flex-wrap items-center justify-between gap-2 text-xs"
                            >
                              <div className="flex items-center gap-2 min-w-0">
                                {editable && canSelectOv ? (
                                  <input
                                    type="checkbox"
                                    className="h-3.5 w-3.5 accent-emerald-500"
                                    aria-label={`Select overlapping learning ${ov.id} for AI merge`}
                                    checked={ovChecked}
                                    disabled={ovDisabled}
                                    onChange={() =>
                                      setSelectedIds((prev) =>
                                        toggleOverlapSelection(prev, l.id, ov.id),
                                      )
                                    }
                                  />
                                ) : null}
                                <span className="font-mono text-[var(--text-primary)]">
                                  {ov.id}
                                </span>
                                <span className="truncate text-[var(--text-secondary)]">
                                  {ov.title}
                                </span>
                              </div>
                              <span className="font-mono text-[11px] text-[var(--text-muted)]">
                                {ov.status} · {fmtSimPct(ov.distance)}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  ) : null}

                  {editable ? (
                    <div className="flex flex-wrap items-center gap-3 border-t border-[var(--border-subtle)] pt-2.5 text-xs">
                      <label className="inline-flex items-center gap-1.5 text-[var(--text-muted)]">
                        <span>Project:</span>
                        <select
                          className={`${selectCls} h-7 text-xs`}
                          disabled={isBusy}
                          value={l.project}
                          onChange={(e) =>
                            void runAction(l.id, () =>
                              updateUILearningProject(l.id, e.target.value),
                            )
                          }
                        >
                          <option value="">general</option>
                          {(data.projects ?? []).map((p) => (
                            <option key={p} value={p}>
                              {p}
                            </option>
                          ))}
                        </select>
                      </label>

                      <div className="inline-flex items-center gap-1.5 text-[var(--text-muted)]">
                        <span>Languages:</span>
                        <input
                          type="text"
                          aria-label={`Languages for ${l.id}`}
                          className={`${inputCls} h-7 w-44 font-mono text-xs`}
                          placeholder="all"
                          disabled={isBusy}
                          value={langDrafts[l.id] ?? ""}
                          onChange={(e) =>
                            setLangDrafts((prev) => ({ ...prev, [l.id]: e.target.value }))
                          }
                        />
                        <button
                          type="button"
                          className={btnSecondarySm}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(l.id, () =>
                              updateUILearningLanguages(
                                l.id,
                                parseLanguageInput(langDrafts[l.id] ?? ""),
                              ),
                            )
                          }
                        >
                          Save
                        </button>
                      </div>
                    </div>
                  ) : null}
                </article>
              );
            })}
          </div>
        )}
      </div>

      {mergeModalIds ? (
        <MergeLearningsModal
          sourceIds={mergeModalIds}
          projects={data?.projects ?? []}
          onClose={() => setMergeModalIds(null)}
          onApplied={() => {
            setMergeModalIds(null);
            setSelectedIds([]);
            void load();
          }}
        />
      ) : null}
    </AppShell>
  );
}
