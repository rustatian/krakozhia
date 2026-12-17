import { useEffect, useRef, useState } from "react";
import { Check, Loader2, Save } from "lucide-react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import {
  btnPrimarySm,
  segmentedItem,
  segmentedWrap,
  textareaCls,
  tonePill,
} from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { canEditInstructions, mergeSavedInstructionsRecord } from "../lib/uiHelpers";
import { fetchInstructions, saveUIInstructions } from "../uiApi";
import type { KBGlobalInstructions } from "../uiTypes";

interface InstructionsPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

type ViewMode = "rendered" | "raw" | "edit";

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

export function InstructionsPage({
  theme,
  onToggleTheme,
  onNavigate,
}: InstructionsPageProps) {
  const [requestedRevision, setRequestedRevision] = useState(
    () => Number(new URLSearchParams(window.location.search).get("revision") ?? "0") || 0,
  );
  const [instructions, setInstructions] = useState<KBGlobalInstructions | null>(null);
  const [mode, setMode] = useState<ViewMode>("rendered");
  const [draft, setDraft] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const skipNextFetchRef = useRef(false);

  useEffect(() => {
    if (skipNextFetchRef.current) {
      skipNextFetchRef.current = false;
      return;
    }
    let cancelled = false;
    setLoading(true);
    fetchInstructions(requestedRevision)
      .then((res) => {
        if (!cancelled) {
          setInstructions(res.instructions);
          setDraft(res.instructions?.content_md ?? "");
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setInstructions(null);
          setError(err instanceof Error ? err.message : "Failed to load instructions");
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [requestedRevision]);

  const canEdit = canEditInstructions(loading, Boolean(instructions), Boolean(error));

  async function handleSave() {
    if (!draft.trim() || saving) {
      return;
    }
    setSaving(true);
    setError(null);
    setSavedNotice(null);
    try {
      const saved = await saveUIInstructions(draft);
      let reloaded: KBGlobalInstructions | null = null;
      try {
        const res = await fetchInstructions(saved.revision);
        reloaded = res.instructions;
      } catch {
        // Preserve known metadata or omit unavailable metadata if the follow-up reload fails.
      }
      const nextRecord = mergeSavedInstructionsRecord(saved, draft, instructions, reloaded);
      if (requestedRevision > 0) {
        const url = new URL(window.location.href);
        url.searchParams.delete("revision");
        window.history.replaceState(null, "", `${url.pathname}${url.search}${url.hash}`);
        skipNextFetchRef.current = true;
        setRequestedRevision(0);
      }
      setInstructions(nextRecord);
      setDraft(nextRecord.content_md);
      setSavedNotice(
        saved.unchanged
          ? `Revision ${saved.revision} is already up to date (unchanged).`
          : `Saved Revision ${saved.revision}.`,
      );
      setMode("rendered");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save global instructions");
    } finally {
      setSaving(false);
    }
  }

  return (
    <AppShell
      activeSite="instructions"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        <div className={segmentedWrap} role="tablist" aria-label="Instructions view mode">
          <button
            type="button"
            role="tab"
            aria-selected={mode === "rendered"}
            className={segmentedItem(mode === "rendered")}
            onClick={() => setMode("rendered")}
          >
            Rendered
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "raw"}
            className={segmentedItem(mode === "raw")}
            onClick={() => setMode("raw")}
          >
            Raw
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "edit"}
            disabled={!canEdit}
            className={`${segmentedItem(mode === "edit")} disabled:opacity-40 disabled:cursor-not-allowed`}
            onClick={() => {
              if (!canEdit) {
                return;
              }
              if (instructions && !draft) {
                setDraft(instructions.content_md);
              }
              setMode("edit");
            }}
          >
            Edit
          </button>
        </div>
      }
    >
      <div className="mx-auto max-w-4xl px-4 sm:px-6 py-8 space-y-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
              Global instructions
            </h1>
            <p className="text-[13px] text-[var(--text-secondary)]">
              Versioned standing rules injected into coding agent sessions and review audits.
            </p>
          </div>

          {instructions ? (
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <span className={tonePill("emerald")}>Revision {instructions.revision}</span>
              {instructions.source_agent ? (
                <span className="font-mono text-[var(--text-muted)]">
                  agent: {instructions.source_agent}
                </span>
              ) : null}
              {instructions.created_at ? (
                <span className="text-[var(--text-muted)]">
                  updated {fmtDate(instructions.created_at)}
                </span>
              ) : null}
            </div>
          ) : null}
        </div>

        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {savedNotice ? (
          <div className="flex items-center gap-2 rounded-lg border border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] px-3.5 py-2 text-xs text-[var(--accent-emerald-text)]">
            <Check size={13} />
            <span>{savedNotice}</span>
          </div>
        ) : null}

        {loading ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading global instructions...
          </div>
        ) : mode === "edit" ? (
          <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-3">
            <textarea
              rows={22}
              className={`${textareaCls} font-mono text-xs leading-relaxed`}
              placeholder="Write global standing instructions in Markdown..."
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              disabled={saving}
            />
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs text-[var(--text-muted)]">
                Saves as a new revision via <code className="font-mono">POST /ui/api/instructions</code> (secret-scanned).
              </span>
              <button
                type="button"
                className={btnPrimarySm}
                disabled={saving || !draft.trim()}
                onClick={() => void handleSave()}
              >
                {saving ? <Loader2 size={12} className="animate-spin" /> : <Save size={12} />}
                <span>{saving ? "Saving..." : "Save new revision"}</span>
              </button>
            </div>
          </section>
        ) : !instructions ? (
          error ? null : (
            <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
              No global instructions uploaded yet. Switch to Edit to create Revision 1.
            </div>
          )
        ) : (
          <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5">
            {mode === "raw" ? (
              <pre className="overflow-x-auto whitespace-pre-wrap font-mono text-xs leading-relaxed text-[var(--text-primary)]">
                {instructions.content_md}
              </pre>
            ) : (
              <MarkdownText text={instructions.content_md} />
            )}
          </section>
        )}
      </div>
    </AppShell>
  );
}
