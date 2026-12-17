import { useEffect, useState } from "react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import { segmentedItem, segmentedWrap, tonePill } from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { fetchNote } from "../uiApi";
import type { KBNote } from "../uiTypes";

interface NotePageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

export function NotePage({
  theme,
  onToggleTheme,
  onNavigate,
}: NotePageProps) {
  const noteID = new URLSearchParams(window.location.search).get("id") ?? "";
  const [note, setNote] = useState<KBNote | null>(null);
  const [rawMode, setRawMode] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!noteID) {
      setError("Note id query parameter is required.");
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    fetchNote(noteID)
      .then((res) => {
        if (!cancelled) {
          setNote(res.note);
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load note");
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
  }, [noteID]);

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
      topbarRight={
        note ? (
          <div className={segmentedWrap} role="group" aria-label="Note view mode">
            <button
              type="button"
              className={segmentedItem(!rawMode)}
              onClick={() => setRawMode(false)}
            >
              Rendered
            </button>
            <button
              type="button"
              className={segmentedItem(rawMode)}
              onClick={() => setRawMode(true)}
            >
              Raw
            </button>
          </div>
        ) : null
      }
    >
      <div className="mx-auto max-w-4xl px-4 sm:px-6 py-8 space-y-6">
        {error ? (
          <div className="rounded-lg border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2.5 text-[13px] text-[var(--accent-rose-text)]">
            {error}
          </div>
        ) : null}

        {loading && !note ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading note...
          </div>
        ) : note ? (
          <>
            <header className="space-y-2.5">
              <div className="flex flex-wrap items-center gap-1.5 text-xs text-[var(--text-muted)]">
                <a
                  href="/"
                  className="hover:text-[var(--text-primary)]"
                  onClick={(e) => openLink(e, "/")}
                >
                  Projects
                </a>
                <span>/</span>
                <a
                  href={`/projects/${encodeURIComponent(note.project)}?tab=notes`}
                  className="font-mono hover:text-[var(--text-primary)]"
                  onClick={(e) =>
                    openLink(e, `/projects/${encodeURIComponent(note.project)}?tab=notes`)
                  }
                >
                  {note.project}
                </a>
              </div>

              <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
                {note.name}
              </h1>

              <div className="flex flex-wrap items-center gap-2 text-xs">
                <span className="font-mono text-[var(--text-muted)]">{note.id}</span>
                <span className={tonePill("neutral")}>{note.note_type}</span>
                <span className="text-[var(--text-muted)]">updated {fmtDate(note.updated_at)}</span>
              </div>

              {note.tags && note.tags.length > 0 ? (
                <div className="flex flex-wrap gap-1.5 pt-1">
                  {note.tags.map((t) => (
                    <span key={t} className={tonePill("neutral")}>
                      {t}
                    </span>
                  ))}
                </div>
              ) : null}
            </header>

            {note.summary ? (
              <section className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-3 text-[13px] text-[var(--text-secondary)]">
                <strong className="font-semibold text-[var(--text-primary)]">Summary: </strong>
                {note.summary}
              </section>
            ) : null}

            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5">
              {rawMode ? (
                <pre className="overflow-x-auto whitespace-pre-wrap font-mono text-xs leading-relaxed text-[var(--text-primary)]">
                  {note.content}
                </pre>
              ) : (
                <MarkdownText text={note.content} />
              )}
            </section>
          </>
        ) : null}
      </div>
    </AppShell>
  );
}
