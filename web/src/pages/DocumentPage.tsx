import { useEffect, useState } from "react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
import { segmentedItem, segmentedWrap, tonePill } from "../components/ui";
import type { UITheme } from "../lib/highlight";
import { fetchDocument } from "../uiApi";
import type { UIDocumentResponse } from "../uiTypes";

interface DocumentPageProps {
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
}

function fmtDate(raw: string): string {
  const d = new Date(raw);
  return Number.isNaN(d.getTime()) ? "-" : d.toISOString().slice(0, 10);
}

export function DocumentPage({
  theme,
  onToggleTheme,
  onNavigate,
}: DocumentPageProps) {
  const params = new URLSearchParams(window.location.search);
  const docID = params.get("id") ?? "";
  const revision = Number(params.get("revision") ?? "0") || 0;

  const [data, setData] = useState<UIDocumentResponse | null>(null);
  const [rawMode, setRawMode] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!docID) {
      setError("Document id query parameter is required.");
      setLoading(false);
      return;
    }
    let cancelled = false;
    setLoading(true);
    fetchDocument(docID, revision)
      .then((res) => {
        if (!cancelled) {
          setData(res);
          setError(null);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed to load document");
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
  }, [docID, revision]);

  function openLink(e: React.MouseEvent<HTMLAnchorElement>, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
      return;
    }
    e.preventDefault();
    onNavigate(href);
  }

  const doc = data?.document;

  return (
    <AppShell
      activeSite="projects"
      theme={theme}
      onToggleTheme={onToggleTheme}
      onNavigate={onNavigate}
      topbarRight={
        doc ? (
          <div className={segmentedWrap} role="group" aria-label="Document view mode">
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

        {loading && !data ? (
          <div className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] py-14 text-center text-[13px] text-[var(--text-secondary)]">
            Loading document...
          </div>
        ) : doc ? (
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
                  href={`/projects/${encodeURIComponent(doc.project)}?tab=documents`}
                  className="font-mono hover:text-[var(--text-primary)]"
                  onClick={(e) =>
                    openLink(e, `/projects/${encodeURIComponent(doc.project)}?tab=documents`)
                  }
                >
                  {doc.project}
                </a>
              </div>

              <h1 className="text-2xl font-semibold tracking-tight text-[var(--text-primary)]">
                {doc.title}
              </h1>

              <div className="flex flex-wrap items-center gap-2 text-xs">
                <span className="font-mono text-[var(--text-muted)]">{doc.id}</span>
                <span className={tonePill("neutral")}>{doc.doc_type}</span>
                <span className={tonePill("sky")}>
                  Rev {doc.revision}/{doc.current_revision}
                </span>
                {doc.source_agent ? (
                  <span className="font-mono text-[var(--text-muted)]">
                    agent: {doc.source_agent}
                  </span>
                ) : null}
                <span className="text-[var(--text-muted)]">updated {fmtDate(doc.updated_at)}</span>
              </div>

              {doc.tags && doc.tags.length > 0 ? (
                <div className="flex flex-wrap gap-1.5 pt-1">
                  {doc.tags.map((t) => (
                    <span key={t} className={tonePill("neutral")}>
                      {t}
                    </span>
                  ))}
                </div>
              ) : null}
            </header>

            {doc.summary ? (
              <section className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-4 py-3 text-[13px] text-[var(--text-secondary)]">
                <strong className="font-semibold text-[var(--text-primary)]">Summary: </strong>
                {doc.summary}
              </section>
            ) : null}

            {data.links.length > 0 ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-4 space-y-2.5">
                <h2 className="text-sm font-semibold text-[var(--text-primary)]">
                  Knowledge graph links
                </h2>
                <ul className="space-y-1.5 text-xs">
                  {data.links.map((l) => (
                    <li key={l.id} className="flex flex-wrap items-center gap-2">
                      <span className={tonePill("neutral")}>{l.relation}</span>
                      {l.source_kind === "doc" ? (
                        <a
                          href={`/document?id=${encodeURIComponent(l.source_id)}`}
                          className="font-mono text-[var(--accent-emerald-text)] hover:underline"
                          onClick={(e) =>
                            openLink(e, `/document?id=${encodeURIComponent(l.source_id)}`)
                          }
                        >
                          {l.source_id}
                        </a>
                      ) : l.source_kind === "note" ? (
                        <a
                          href={`/note?id=${encodeURIComponent(l.source_id)}`}
                          className="font-mono text-[var(--accent-emerald-text)] hover:underline"
                          onClick={(e) =>
                            openLink(e, `/note?id=${encodeURIComponent(l.source_id)}`)
                          }
                        >
                          {l.source_id}
                        </a>
                      ) : (
                        <code className="font-mono text-[var(--text-secondary)]">
                          {l.source_kind}:{l.source_id}
                        </code>
                      )}
                      {l.note ? (
                        <span className="text-[var(--text-muted)]">({l.note})</span>
                      ) : null}
                    </li>
                  ))}
                </ul>
              </section>
            ) : null}

            <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-5">
              {rawMode ? (
                <pre className="overflow-x-auto whitespace-pre-wrap font-mono text-xs leading-relaxed text-[var(--text-primary)]">
                  {doc.content_md}
                </pre>
              ) : (
                <MarkdownText text={doc.content_md} />
              )}
            </section>

            {data.chunks.length > 0 ? (
              <section className="rounded-xl border border-[var(--border-subtle)] bg-[var(--bg-surface)] overflow-hidden">
                <div className="border-b border-[var(--border-subtle)] px-4 py-3 text-sm font-semibold text-[var(--text-primary)]">
                  Indexed chunks ({data.chunks.length})
                </div>
                <div className="overflow-x-auto">
                  <table className="w-full border-collapse text-left text-xs">
                    <thead>
                      <tr className="border-b border-[var(--border-subtle)] text-[var(--text-muted)]">
                        <th className="px-4 py-2 text-right w-12">#</th>
                        <th className="px-3 py-2">Heading</th>
                        <th className="px-4 py-2">Context prefix</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border-subtle)]">
                      {data.chunks.map((c) => (
                        <tr key={c.id}>
                          <td className="px-4 py-2 text-right font-mono tabular-nums text-[var(--text-muted)]">
                            {c.section_index}
                          </td>
                          <td className="px-3 py-2 text-[var(--text-primary)]">
                            {c.heading_path}
                          </td>
                          <td className="px-4 py-2 text-[var(--text-secondary)]">
                            {c.context_prefix || "-"}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </section>
            ) : null}
          </>
        ) : null}
      </div>
    </AppShell>
  );
}
