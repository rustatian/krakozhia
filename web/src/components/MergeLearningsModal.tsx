import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { RefreshCw, Sparkles, X } from "lucide-react";
import {
  LEARNING_CATEGORIES,
  MAX_RECOMMENDED_LEARNING_RUNES,
  countUnicodeChars,
  deletedSourceIdsOnApply,
  parseLanguageInput,
} from "../lib/learningMergeUtils";
import { applyUILearningMerge, draftUILearningMerge } from "../uiApi";
import type { KBLearning, UILearningMergeApplyResponse } from "../uiTypes";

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
      className="modal-backdrop"
      role="presentation"
      onClick={() => {
        if (!applying) {
          draftAbortRef.current?.abort();
          onClose();
        }
      }}
    >
      <div
        className="modal-card modal-card--wide"
        role="dialog"
        aria-modal="true"
        aria-labelledby="merge-learnings-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-head">
          <div className="modal-title-group">
            <Sparkles size={16} />
            <h2 id="merge-learnings-modal-title">
              Merge {sourceIds.length} learnings with local AI
            </h2>
          </div>
          <button
            type="button"
            className="icon-btn"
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

        <form onSubmit={(e) => void handleApply(e)} className="modal-body modal-body--scroll">
          {loadingDraft && !form ? (
            <div className="merge-loading-state">
              <p className="modal-desc">
                Synthesizing 1 merged learning from{" "}
                <span className="mono">{sourceIds.join(", ")}</span> using the local AI model...
              </p>
            </div>
          ) : null}

          {error ? (
            <div className="inline-error">
              <span>{error}</span>
              {!form ? (
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  style={{ marginLeft: 10 }}
                  onClick={() => void requestDraft(instructions)}
                  disabled={loadingDraft}
                >
                  Retry
                </button>
              ) : null}
            </div>
          ) : null}

          {sources.length > 0 ? (
            <details className="merge-sources" open>
              <summary className="merge-sources-summary">
                Source learnings ({sources.length})
              </summary>
              <div className="merge-source-list">
                {sources.map((src) => (
                  <div key={src.id} className="merge-source-item">
                    <div className="kb-pill-row" style={{ marginTop: 0 }}>
                      <span className={`status-pill status-pill--learn-${src.status}`}>
                        {src.status}
                      </span>
                      <span className="meta-chip">{src.category}</span>
                      <span className="status-pill status-pill--open">
                        {src.project || "general"}
                      </span>
                      {(src.languages ?? []).map((lang) => (
                        <span key={lang} className="meta-chip">
                          {lang}
                        </span>
                      ))}
                      <span className="mono-cell">{src.id}</span>
                    </div>
                    <div className="merge-source-title">{src.title}</div>
                    <div className="merge-source-content">{src.content}</div>
                  </div>
                ))}
              </div>
            </details>
          ) : null}

          {form ? (
            <>
              <div className="kb-form-grid">
                <div className="kb-field kb-field--wide">
                  <label htmlFor="merge-learning-id" className="kb-field-label">
                    ID (slug)
                  </label>
                  <input
                    id="merge-learning-id"
                    type="text"
                    className="control-input mono"
                    required
                    disabled={busy}
                    value={form.id}
                    onChange={(e) => setForm((f) => (f ? { ...f, id: e.target.value } : f))}
                  />
                  <div className="merge-id-picks">
                    <span className="muted-cell">Reuse ID:</span>
                    {sourceIds.map((srcId) => (
                      <button
                        key={srcId}
                        type="button"
                        className={
                          form.id.trim() === srcId
                            ? "btn-ghost btn-sm active-toggle mono"
                            : "btn-ghost btn-sm mono"
                        }
                        disabled={busy}
                        onClick={() => setForm((f) => (f ? { ...f, id: srcId } : f))}
                      >
                        {srcId}
                      </button>
                    ))}
                  </div>
                </div>

                <label className="kb-field">
                  <span className="kb-field-label">Status</span>
                  <select
                    className="control-select"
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

                <label className="kb-field">
                  <span className="kb-field-label">Category</span>
                  <select
                    className="control-select"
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

                <label className="kb-field">
                  <span className="kb-field-label">Project</span>
                  <select
                    className="control-select"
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

                <label className="kb-field">
                  <span className="kb-field-label">Languages</span>
                  <input
                    type="text"
                    className="control-input mono"
                    placeholder="go, rust (empty = all)"
                    disabled={busy}
                    value={form.languages}
                    onChange={(e) => setForm((f) => (f ? { ...f, languages: e.target.value } : f))}
                  />
                </label>

                <label className="kb-field kb-field--wide">
                  <span className="kb-field-label">Title</span>
                  <input
                    type="text"
                    className="control-input"
                    required
                    disabled={busy}
                    value={form.title}
                    onChange={(e) => setForm((f) => (f ? { ...f, title: e.target.value } : f))}
                  />
                </label>

                <label className="kb-field kb-field--wide">
                  <div className="merge-content-head">
                    <span className="kb-field-label">Content</span>
                    <span
                      className={
                        overBudget ? "merge-char-count merge-char-count--warn" : "merge-char-count"
                      }
                    >
                      {charCount} / {MAX_RECOMMENDED_LEARNING_RUNES} chars
                    </span>
                  </div>
                  <textarea
                    className="composer-textarea"
                    rows={5}
                    required
                    disabled={busy}
                    value={form.content}
                    onChange={(e) => setForm((f) => (f ? { ...f, content: e.target.value } : f))}
                  />
                </label>
              </div>

              {form.evidence ? (
                <div className="kb-subbox">
                  <div className="kb-subbox-label">Combined evidence (preserved automatically)</div>
                  <div className="kb-subbox-body">{form.evidence}</div>
                </div>
              ) : null}

              <div className="merge-regen-row">
                <input
                  type="text"
                  className="control-input merge-regen-input"
                  placeholder="Optional instruction for AI regeneration (for example: keep gh pr ready flag)..."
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
                  className="btn-ghost"
                  disabled={busy}
                  onClick={() => void requestDraft(instructions)}
                >
                  <RefreshCw size={13} />
                  <span>{loadingDraft ? "Generating..." : "Regenerate"}</span>
                </button>
              </div>

              {deletedIds.length > 0 ? (
                <p className="merge-delete-note">
                  Applying deletes {deletedIds.length} superseded{" "}
                  {deletedIds.length === 1 ? "learning" : "learnings"} and repoints their links:{" "}
                  <span className="mono">{deletedIds.join(", ")}</span>
                </p>
              ) : null}
            </>
          ) : null}

          <div className="modal-actions">
            <button
              type="button"
              className="btn-ghost"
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
              className="btn-primary"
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
