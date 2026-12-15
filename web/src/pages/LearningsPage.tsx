import { useCallback, useEffect, useRef, useState } from "react";
import { Archive, Check, Sparkles, X } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { MergeLearningsModal } from "../components/MergeLearningsModal";
import type { UITheme } from "../lib/highlight";
import {
  MAX_MERGE_LEARNINGS,
  isMergeableLearningStatus,
  parseLanguageInput,
  toggleCardOverlapGroup,
  toggleMergeSelection,
  toggleOverlapSelection,
} from "../lib/learningMergeUtils";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import {
  fetchLearnings,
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

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

function fmtSimPct(dist: number): string {
  const pct = Math.max(0, Math.min(100, Math.round((1 - dist) * 100)));
  return `${pct}% similar`;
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
  const [error, setError] = useState<string | null>(null);
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [mergeModalIds, setMergeModalIds] = useState<string[] | null>(null);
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
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Action failed");
    } finally {
      setBusyId(null);
    }
  }

  return (
    <AppShell
      activeSite="learnings"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Learnings</span>
        </>
      }
    >
      <div className="page-container">
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Learnings</h1>
            <p className="list-subtitle">
              Approve, scope, merge, or archive engineering rules injected into agent sessions.
            </p>
          </div>
        </div>

        <div className="kb-toolbar">
          <div className="segmented" role="tablist" aria-label="Filter learnings by status">
            {STATUS_TABS.map((t) => (
              <button
                key={t.value}
                type="button"
                className={status === t.value ? "segmented-item active" : "segmented-item"}
                onClick={() => setStatus(t.value)}
              >
                {t.label}
              </button>
            ))}
          </div>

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

            <input
              type="search"
              className="control-input"
              placeholder="Search learnings..."
              aria-label="Search learnings"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
        </div>

        {selectedIds.length > 0 ? (
          <div className="kb-selection-bar" role="region" aria-label="Selected learnings for AI merge">
            <div className="kb-selection-chips">
              <span className="kb-selection-count">
                {selectedIds.length} selected
                {selectedIds.length >= MAX_MERGE_LEARNINGS ? ` (max ${MAX_MERGE_LEARNINGS})` : ""}
              </span>
              {selectedIds.map((id) => (
                <button
                  key={id}
                  type="button"
                  className="kb-selection-chip mono"
                  title={`Remove ${id} from selection`}
                  onClick={() => setSelectedIds((prev) => prev.filter((item) => item !== id))}
                >
                  <span>{id}</span>
                  <X size={11} />
                </button>
              ))}
            </div>
            <div className="action-group">
              <button
                type="button"
                className="btn-ghost btn-sm"
                onClick={() => setSelectedIds([])}
              >
                Clear
              </button>
              <button
                type="button"
                className="btn-primary btn-sm"
                disabled={selectedIds.length < 2 || busyId !== null}
                onClick={() => setMergeModalIds(selectedIds)}
              >
                <Sparkles size={13} />
                <span>Merge {selectedIds.length} with AI</span>
              </button>
            </div>
          </div>
        ) : null}

        {error ? <div className="banner-error">{error}</div> : null}

        {loading && !data ? (
          <div className="empty-state">Loading learnings...</div>
        ) : !data || data.learnings.length === 0 ? (
          <div className="empty-state">No matching learnings.</div>
        ) : (
          <div className="kb-card-list">
            {data.learnings.map((l) => {
              const editable = isMergeableLearningStatus(l.status);
              const overlaps = data.overlaps[l.id] ?? [];
              const mergeableOverlapIds = overlaps
                .filter((ov) => isMergeableLearningStatus(ov.status))
                .map((ov) => ov.id);
              const selectedOverlapIds = mergeableOverlapIds.filter((id) => selectedSet.has(id));
              const groupAllSelected =
                mergeableOverlapIds.length > 0 &&
                selectedSet.has(l.id) &&
                selectedOverlapIds.length === mergeableOverlapIds.length;
              const isSelected = selectedSet.has(l.id);
              const isBusy = busyId === l.id;
              return (
                <article
                  key={l.id}
                  className={
                    isSelected
                      ? "kb-card kb-learning-card kb-learning-card--selected"
                      : "kb-card kb-learning-card"
                  }
                >
                  {editable ? (
                    <div className="kb-learning-actions">
                      <label className="kb-check-wrap" title="Select for AI merge">
                        <input
                          type="checkbox"
                          className="kb-check"
                          aria-label={`Select ${l.id} for merge`}
                          checked={isSelected}
                          disabled={
                            isBusy || (!isSelected && selectedIds.length >= MAX_MERGE_LEARNINGS)
                          }
                          onChange={() =>
                            setSelectedIds((prev) => toggleMergeSelection(prev, l.id))
                          }
                        />
                      </label>
                      {l.status === "candidate" ? (
                        <button
                          type="button"
                          className="icon-btn kb-btn-ok"
                          title="Approve learning"
                          aria-label={`Approve ${l.id}`}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(l.id, () => updateUILearningStatus(l.id, "active"))
                          }
                        >
                          <Check size={14} />
                        </button>
                      ) : null}
                      {l.status === "active" ? (
                        <button
                          type="button"
                          className="icon-btn"
                          title="Archive learning"
                          aria-label={`Archive ${l.id}`}
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(
                              l.id,
                              () => updateUILearningStatus(l.id, "archived"),
                              true,
                            )
                          }
                        >
                          <Archive size={14} />
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className="icon-btn kb-btn-err"
                        title="Reject learning"
                        aria-label={`Reject ${l.id}`}
                        disabled={isBusy}
                        onClick={() =>
                          void runAction(
                            l.id,
                            () => updateUILearningStatus(l.id, "rejected"),
                            true,
                          )
                        }
                      >
                        <X size={14} />
                      </button>
                    </div>
                  ) : null}

                  <div className="kb-learning-body">
                    <div className="kb-pill-row">
                      <span className={`status-pill status-pill--learn-${l.status}`}>
                        {l.status}
                      </span>
                      <span className="meta-chip">{l.category}</span>

                      {editable ? (
                        <>
                          <select
                            className="control-select control-select--xs"
                            aria-label={`Project for ${l.id}`}
                            value={l.project}
                            disabled={isBusy}
                            onChange={(e) =>
                              void runAction(l.id, () =>
                                updateUILearningProject(l.id, e.target.value),
                              )
                            }
                          >
                            <option value="">general</option>
                            {data.projects.map((p) => (
                              <option key={p} value={p}>
                                {p}
                              </option>
                            ))}
                          </select>
                          <input
                            type="text"
                            className="control-input control-input--xs mono"
                            aria-label={`Languages for ${l.id}`}
                            placeholder="langs (go,rust)"
                            value={langDrafts[l.id] ?? ""}
                            disabled={isBusy}
                            onChange={(e) =>
                              setLangDrafts((prev) => ({ ...prev, [l.id]: e.target.value }))
                            }
                            onBlur={() => {
                              const nextLangs = parseLanguageInput(langDrafts[l.id] ?? "");
                              const cur = (l.languages ?? []).join(",");
                              if (nextLangs.join(",") !== cur) {
                                void runAction(l.id, () =>
                                  updateUILearningLanguages(l.id, nextLangs),
                                );
                              }
                            }}
                            onKeyDown={(e) => {
                              if (e.key === "Enter") {
                                (e.target as HTMLInputElement).blur();
                              }
                            }}
                          />
                        </>
                      ) : (
                        <>
                          <span className="status-pill status-pill--open">
                            {l.project || "general"}
                          </span>
                          {(l.languages ?? []).map((lang) => (
                            <span key={lang} className="meta-chip">
                              {lang}
                            </span>
                          ))}
                        </>
                      )}

                      <span className="mono-cell">{l.id}</span>
                      <span className="muted-cell">{fmtDate(l.updated_at)}</span>
                    </div>

                    <div className="kb-item-title">{l.title}</div>
                    <div className="kb-item-content">{l.content}</div>

                    {l.evidence ? (
                      <div className="kb-subbox">
                        <div className="kb-subbox-label">Evidence</div>
                        <div className="kb-subbox-body">{l.evidence}</div>
                      </div>
                    ) : null}

                    {overlaps.length > 0 ? (
                      <div className="kb-subbox kb-subbox--warn">
                        <div className="kb-overlap-head">
                          <div className="kb-subbox-label">Similar existing learnings</div>
                          {editable && mergeableOverlapIds.length > 0 ? (
                            <div className="action-group">
                              <button
                                type="button"
                                className="btn-ghost btn-sm"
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
                                {groupAllSelected
                                  ? "Deselect group"
                                  : `Select all (${mergeableOverlapIds.length + 1})`}
                              </button>
                              {isSelected && selectedOverlapIds.length > 0 ? (
                                <button
                                  type="button"
                                  className="btn-primary btn-sm"
                                  disabled={isBusy}
                                  onClick={() => setMergeModalIds([l.id, ...selectedOverlapIds])}
                                >
                                  <Sparkles size={12} />
                                  <span>Merge {selectedOverlapIds.length + 1} with AI</span>
                                </button>
                              ) : null}
                            </div>
                          ) : null}
                        </div>
                        {overlaps.map((ov) => {
                          const canSelectOverlap = editable && isMergeableLearningStatus(ov.status);
                          const ovChecked = selectedSet.has(ov.id);
                          const neededSlots = (isSelected ? 0 : 1) + (ovChecked ? 0 : 1);
                          const ovDisabled =
                            isBusy ||
                            (!ovChecked && selectedIds.length + neededSlots > MAX_MERGE_LEARNINGS);
                          return canSelectOverlap ? (
                            <label key={ov.id} className="kb-overlap-row kb-overlap-row--selectable">
                              <input
                                type="checkbox"
                                className="kb-check"
                                aria-label={`Select ${ov.id} to merge with ${l.id}`}
                                checked={ovChecked}
                                disabled={ovDisabled}
                                onChange={() =>
                                  setSelectedIds((prev) => toggleOverlapSelection(prev, l.id, ov.id))
                                }
                              />
                              <span className={`status-pill status-pill--learn-${ov.status}`}>
                                {ov.status}
                              </span>
                              <span className="muted-cell mono">{fmtSimPct(ov.distance)}</span>
                              <span className="mono-cell">{ov.id}</span>
                              <span className="kb-overlap-title">{ov.title}</span>
                            </label>
                          ) : (
                            <div key={ov.id} className="kb-overlap-row">
                              <span className={`status-pill status-pill--learn-${ov.status}`}>
                                {ov.status}
                              </span>
                              <span className="muted-cell mono">{fmtSimPct(ov.distance)}</span>
                              <span className="mono-cell">{ov.id}</span>
                              <span className="kb-overlap-title">{ov.title}</span>
                            </div>
                          );
                        })}
                      </div>
                    ) : null}
                  </div>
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
            const mergedSet = new Set(mergeModalIds);
            setMergeModalIds(null);
            setSelectedIds((prev) => prev.filter((id) => !mergedSet.has(id)));
            void load();
          }}
        />
      ) : null}
    </AppShell>
  );
}
