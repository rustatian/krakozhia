import { useEffect, useState } from "react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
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
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <a href="/" className="crumb-link" onClick={(e) => openLink(e, "/")}>
            Projects
          </a>
          {note ? (
            <>
              <span className="crumb-sep">/</span>
              <a
                href={`/projects/${encodeURIComponent(note.project)}?tab=notes`}
                className="crumb-link"
                onClick={(e) =>
                  openLink(e, `/projects/${encodeURIComponent(note.project)}?tab=notes`)
                }
              >
                {note.project}
              </a>
              <span className="crumb-sep">/</span>
              <span className="topbar-title">{note.name}</span>
            </>
          ) : null}
        </>
      }
      topbarRight={
        note ? (
          <div className="segmented" role="group" aria-label="Note view mode">
            <button
              type="button"
              className={!rawMode ? "segmented-item active" : "segmented-item"}
              onClick={() => setRawMode(false)}
            >
              Rendered
            </button>
            <button
              type="button"
              className={rawMode ? "segmented-item active" : "segmented-item"}
              onClick={() => setRawMode(true)}
            >
              Raw
            </button>
          </div>
        ) : null
      }
    >
      <div className="page-container">
        {error ? <div className="banner-error">{error}</div> : null}
        {loading && !note ? (
          <div className="empty-state">Loading note...</div>
        ) : note ? (
          <div className="kb-stack">
            <div>
              <h1 className="list-h1">{note.name}</h1>
              <div className="kb-pill-row">
                <span className="mono-chip">{note.id}</span>
                <span className="meta-chip">{note.note_type}</span>
                <span className="muted-cell">updated {fmtDate(note.updated_at)}</span>
              </div>
              {note.tags && note.tags.length > 0 ? (
                <div className="kb-tag-wrap" style={{ marginTop: 8 }}>
                  {note.tags.map((t) => (
                    <span key={t} className="why-category">
                      {t}
                    </span>
                  ))}
                </div>
              ) : null}
            </div>
            {note.summary ? (
              <section className="kb-card">
                <strong>Summary: </strong>
                <span>{note.summary}</span>
              </section>
            ) : null}
            <section className="kb-card">
              {rawMode ? (
                <pre className="kb-prose-pre mono">{note.content}</pre>
              ) : (
                <MarkdownText text={note.content} />
              )}
            </section>
          </div>
        ) : null}
      </div>
    </AppShell>
  );
}
