import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Loader2, RefreshCw, Sparkles, X } from "lucide-react";
import {
  LEARNING_CATEGORIES,
  MAX_RECOMMENDED_LEARNING_RUNES,
  countUnicodeChars,
  deletedSourceIdsOnApply,
  parseLanguageInput,
} from "../lib/learningMergeUtils";
import { applyUILearningMerge, draftUILearningMerge } from "../uiApi";
import type { KBLearning, UILearningMergeApplyResponse } from "../uiTypes";
import {
  btnGhost,
  btnGhostSm,
  btnPrimary,
  btnSecondary,
  btnSecondarySm,
  inputCls,
  selectCls,
  textareaCls,
  tonePill,
} from "./ui";

interface MergeLearningsModalProps {
  sourceIds: string[];
  projects: string[];
  onClose: () => void;
  onApplied: (res: UILearningMergeApplyResponse) => void;
}

interface DraftFormState {
  id: string;
  project: string;
  languages: string;
  category: string;
  title: string;
  content: string;
  evidence: string;
  status: "candidate" | "active";
}

export function MergeLearningsModal({
  sourceIds,
  projects,
  onClose,
  onApplied,
}: MergeLearningsModalProps) {
  const [sources, setSources] = useState<KBLearning[]>([]);
  const [form, setForm] = useState<DraftFormState | null>(null);
  const [instructions, setInstructions] = useState("");
  const [loadingDraft, setLoadingDraft] = useState(true);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const draftAbortRef = useRef<AbortController | null>(null);

  const requestDraft = useCallback(
    async (hint: string) => {
      draftAbortRef.current?.abort();
      const controller = new AbortController();
      draftAbortRef.current = controller;
      setLoadingDraft(true);
      setError(null);
      try {
        const res = await draftUILearningMerge(sourceIds, hint.trim(), controller.signal);
        if (controller.signal.aborted) {
          return;
        }
        setSources(res.sources);
        setForm({
          id: res.draft.id,
          project: res.draft.project,
          languages: (res.draft.languages ?? []).join(", "),
          category: res.draft.category,
          title: res.draft.title,
          content: res.draft.content,
          evidence: res.draft.evidence,
          status: res.draft.status,
        });
      } catch (err) {
        if (controller.signal.aborted) {
          return;
        }
        setError(err instanceof Error ? err.message : "Failed to draft merged learning");
      } finally {
        if (!controller.signal.aborted) {
          setLoadingDraft(false);
        }
      }
    },
    [sourceIds],
  );

  useEffect(() => {
    void requestDraft("");
    return () => {
      draftAbortRef.current?.abort();
    };
  }, [requestDraft]);

  const busy = loadingDraft || applying;

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape" && !applying) {
        draftAbortRef.current?.abort();
        onClose();
      }
    }
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [applying, onClose]);

  async function handleApply(e: FormEvent) {
    e.preventDefault();
    if (!form || busy || !form.id.trim() || !form.title.trim() || !form.content.trim()) {
      return;
    }
    setApplying(true);
    setError(null);
    try {
      const res = await applyUILearningMerge({
        source_ids: sourceIds,
        id: form.id.trim(),
        project: form.project,
        languages: parseLanguageInput(form.languages),
        category: form.category,
        title: form.title.trim(),
        content: form.content.trim(),
        status: form.status,
      });
      onApplied(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to apply learning merge");
      setApplying(false);
    }
  }

  const charCount = form ? countUnicodeChars(form.content) : 0;
  const overBudget = charCount > MAX_RECOMMENDED_LEARNING_RUNES;
  const deletedIds = form ? deletedSourceIdsOnApply(sourceIds, form.id) : [];
  const projectOptionSet = new Set(projects);
  for (const src of sources) {
    if (src.project) {
      projectOptionSet.add(src.project);
    }
  }
  if (form?.project) {
    projectOptionSet.add(form.project);
  }
  const projectOptions = Array.from(projectOptionSet).sort();

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-4 backdrop-blur-xs"
      role="presentation"
      onClick={() => {
        if (!applying) {
          draftAbortRef.current?.abort();
          onClose();
        }
      }}
    >
      <div
        className="flex max-h-[88vh] w-full max-w-3xl flex-col overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)] shadow-2xl"
        role="dialog"
        aria-modal="true"
        aria-labelledby="merge-learnings-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-4 py-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-[var(--text-primary)]">
            <Sparkles size={15} className="text-[var(--accent-emerald-text)]" />
            <h2 id="merge-learnings-modal-title">
              Merge {sourceIds.length} learnings with local AI
            </h2>
          </div>
          <button
            type="button"
            className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
            onClick={() => {
              draftAbortRef.current?.abort();
              onClose();
            }}
            disabled={applying}
            aria-label="Close modal"
          >
            <X size={15} />
          </button>
        </div>

        <form
          onSubmit={(e) => void handleApply(e)}
          className="flex-1 overflow-y-auto p-4 space-y-4"
        >
          {loadingDraft && !form ? (
            <div className="flex items-center gap-2.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-4 py-6 text-[13px] text-[var(--text-secondary)]">
              <Loader2 size={15} className="animate-spin text-[var(--accent-emerald-text)]" />
              <span>
                Synthesizing one merged learning from{" "}
                <span className="font-mono text-[var(--text-primary)]">{sourceIds.join(", ")}</span>...
              </span>
            </div>
          ) : null}

          {error ? (
            <div className="flex items-center justify-between gap-2 rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3 py-2 text-xs text-[var(--accent-rose-text)]">
              <span>{error}</span>
              {!form ? (
                <button
                  type="button"
                  className={btnGhostSm}
                  onClick={() => void requestDraft(instructions)}
                  disabled={loadingDraft}
                >
                  Retry
                </button>
              ) : null}
            </div>
          ) : null}

          {sources.length > 0 ? (
            <details className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)]" open>
              <summary className="cursor-pointer px-3 py-2 text-xs font-semibold text-[var(--text-secondary)] select-none">
                Source learnings ({sources.length})
              </summary>
              <div className="divide-y divide-[var(--border-subtle)] border-t border-[var(--border-subtle)]">
                {sources.map((src) => (
                  <div key={src.id} className="p-3 space-y-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className={tonePill(src.status === "active" ? "emerald" : "amber")}>
                        {src.status}
                      </span>
                      <span className={tonePill("neutral")}>{src.category}</span>
                      <span className={tonePill("sky")}>{src.project || "general"}</span>
                      {(src.languages ?? []).map((lang) => (
                        <span key={lang} className={tonePill("neutral")}>
                          {lang}
                        </span>
                      ))}
                      <span className="font-mono text-[11px] text-[var(--text-muted)]">
                        {src.id}
                      </span>
                    </div>
                    <div className="text-[13px] font-medium text-[var(--text-primary)]">
                      {src.title}
                    </div>
                    <div className="text-xs text-[var(--text-secondary)]">{src.content}</div>
                  </div>
                ))}
              </div>
            </details>
          ) : null}

          {form ? (
            <>
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div className="sm:col-span-2 space-y-1.5">
                  <label
                    htmlFor="merge-learning-id"
                    className="block text-xs font-medium text-[var(--text-secondary)]"
                  >
                    ID (slug)
                  </label>
                  <input
                    id="merge-learning-id"
                    type="text"
                    className={`${inputCls} w-full font-mono`}
                    required
                    disabled={busy}
                    value={form.id}
                    onChange={(e) => setForm((f) => (f ? { ...f, id: e.target.value } : f))}
                  />
                  <div className="flex flex-wrap items-center gap-1.5 text-xs text-[var(--text-muted)]">
                    <span>Reuse ID:</span>
                    {sourceIds.map((srcId) => (
                      <button
                        key={srcId}
                        type="button"
                        className={
                          form.id.trim() === srcId
                            ? `${btnSecondarySm} font-mono border-[var(--accent-emerald-border)] text-[var(--accent-emerald-text)]`
                            : `${btnGhostSm} font-mono`
                        }
                        disabled={busy}
                        onClick={() => setForm((f) => (f ? { ...f, id: srcId } : f))}
                      >
                        {srcId}
                      </button>
                    ))}
                  </div>
                </div>

                <label className="space-y-1">
                  <span className="block text-xs font-medium text-[var(--text-secondary)]">
                    Status
                  </span>
                  <select
                    className={`${selectCls} w-full`}
                    disabled={busy}
                    value={form.status}
                    onChange={(e) =>
                      setForm((f) =>
                        f
                          ? { ...f, status: e.target.value === "candidate" ? "candidate" : "active" }
                          : f,
                      )
                    }
                  >
                    <option value="active">active</option>
                    <option value="candidate">candidate</option>
                  </select>
                </label>

                <label className="space-y-1">
                  <span className="block text-xs font-medium text-[var(--text-secondary)]">
                    Category
                  </span>
                  <select
                    className={`${selectCls} w-full`}
                    disabled={busy}
                    value={form.category}
                    onChange={(e) => setForm((f) => (f ? { ...f, category: e.target.value } : f))}
                  >
                    {LEARNING_CATEGORIES.map((cat) => (
                      <option key={cat} value={cat}>
                        {cat}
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
                    disabled={busy}
                    value={form.project}
                    onChange={(e) => setForm((f) => (f ? { ...f, project: e.target.value } : f))}
                  >
                    <option value="">general</option>
                    {projectOptions.map((proj) => (
                      <option key={proj} value={proj}>
                        {proj}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="space-y-1">
                  <span className="block text-xs font-medium text-[var(--text-secondary)]">
                    Languages
                  </span>
                  <input
                    type="text"
                    className={`${inputCls} w-full font-mono`}
                    placeholder="go, rust (empty = all)"
                    disabled={busy}
                    value={form.languages}
                    onChange={(e) => setForm((f) => (f ? { ...f, languages: e.target.value } : f))}
                  />
                </label>

                <label className="sm:col-span-2 space-y-1">
                  <span className="block text-xs font-medium text-[var(--text-secondary)]">
                    Title
                  </span>
                  <input
                    type="text"
                    className={`${inputCls} w-full`}
                    required
                    disabled={busy}
                    value={form.title}
                    onChange={(e) => setForm((f) => (f ? { ...f, title: e.target.value } : f))}
                  />
                </label>

                <label className="sm:col-span-2 space-y-1">
                  <div className="flex items-center justify-between text-xs">
                    <span className="font-medium text-[var(--text-secondary)]">Content</span>
                    <span
                      className={
                        overBudget
                          ? "font-mono text-[var(--accent-amber-text)]"
                          : "font-mono text-[var(--text-muted)]"
                      }
                    >
                      {charCount} / {MAX_RECOMMENDED_LEARNING_RUNES} chars
                    </span>
                  </div>
                  <textarea
                    className={textareaCls}
                    rows={5}
                    required
                    disabled={busy}
                    value={form.content}
                    onChange={(e) => setForm((f) => (f ? { ...f, content: e.target.value } : f))}
                  />
                </label>
              </div>

              {form.evidence ? (
                <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3 space-y-1">
                  <div className="text-[11px] font-medium text-[var(--text-muted)]">
                    Combined evidence (preserved automatically)
                  </div>
                  <div className="text-xs text-[var(--text-secondary)]">{form.evidence}</div>
                </div>
              ) : null}

              <div className="flex flex-wrap items-center gap-2">
                <input
                  type="text"
                  className={`${inputCls} flex-1 min-w-[220px]`}
                  placeholder="Optional instruction for AI regeneration..."
                  aria-label="Optional instruction for AI regeneration"
                  maxLength={500}
                  disabled={busy}
                  value={instructions}
                  onChange={(e) => setInstructions(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      if (!busy) {
                        void requestDraft(instructions);
                      }
                    }
                  }}
                />
                <button
                  type="button"
                  className={btnSecondary}
                  disabled={busy}
                  onClick={() => void requestDraft(instructions)}
                >
                  <RefreshCw size={13} className={loadingDraft ? "animate-spin" : undefined} />
                  <span>{loadingDraft ? "Generating..." : "Regenerate"}</span>
                </button>
              </div>

              {deletedIds.length > 0 ? (
                <p className="text-xs text-[var(--text-secondary)]">
                  Applying deletes {deletedIds.length} superseded{" "}
                  {deletedIds.length === 1 ? "learning" : "learnings"} and repoints their links:{" "}
                  <span className="font-mono text-[var(--text-primary)]">
                    {deletedIds.join(", ")}
                  </span>
                </p>
              ) : null}
            </>
          ) : null}

          <div className="flex items-center justify-end gap-2 border-t border-[var(--border-subtle)] pt-3">
            <button
              type="button"
              className={btnGhost}
              onClick={() => {
                draftAbortRef.current?.abort();
                onClose();
              }}
              disabled={applying}
            >
              Cancel
            </button>
            <button
              type="submit"
              className={btnPrimary}
              disabled={busy || !form || !form.id.trim() || !form.title.trim() || !form.content.trim()}
            >
              {applying ? "Applying..." : "Apply merge"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
