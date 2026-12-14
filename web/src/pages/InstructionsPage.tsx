import { useEffect, useState } from "react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import type { UITheme } from "../lib/highlight";
import { fetchInstructions } from "../uiApi";
import type { KBGlobalInstructions } from "../uiTypes";

interface InstructionsPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

export function InstructionsPage({
  theme,
  onToggleTheme,
  onNavigate,
}: InstructionsPageProps) {
  const revision = Number(new URLSearchParams(window.location.search).get("revision") ?? "0") || 0;
  const [instructions, setInstructions] = useState<KBGlobalInstructions | null>(null);
  const [rawMode, setRawMode] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    fetchInstructions(revision)
      .then((res) => {
        if (!cancelled) {
          setInstructions(res.instructions);
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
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
  }, [revision]);

  return (
    <AppShell
      activeSite="instructions"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <span className="topbar-title">Global Instructions</span>
        </>
      }
      topbarRight={
        instructions ? (
          <div className="segmented" role="group" aria-label="Instructions view mode">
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
        <div className="list-header-row">
          <div>
            <h1 className="list-h1">Global Instructions</h1>
            <p className="list-subtitle">
              Standing rules injected into coding agent sessions.
            </p>
          </div>
        </div>

        {error ? <div className="banner-error">{error}</div> : null}

        {loading ? (
          <div className="empty-state">Loading global instructions...</div>
        ) : !instructions ? (
          <div className="empty-state">No global instructions uploaded yet.</div>
        ) : (
          <section className="kb-card">
            <div className="kb-pill-row" style={{ marginBottom: 12 }}>
              <span className="status-pill status-pill--open">
                Revision {instructions.revision}
              </span>
              {instructions.source_agent ? (
                <span className="mono-chip">agent: {instructions.source_agent}</span>
              ) : null}
              <span className="muted-cell">updated {fmtDate(instructions.created_at)}</span>
            </div>
            {rawMode ? (
              <pre className="kb-prose-pre mono">{instructions.content_md}</pre>
            ) : (
              <MarkdownText text={instructions.content_md} />
            )}
          </section>
        )}
      </div>
    </AppShell>
  );
}
