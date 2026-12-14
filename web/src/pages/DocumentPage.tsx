import { useEffect, useState } from "react";
import { AppShell } from "../components/AppShell";
import { MarkdownText } from "../components/MarkdownText";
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
      topbarLeft={
        <>
          <span className="crumb-sep">/</span>
          <a href="/" className="crumb-link" onClick={(e) => openLink(e, "/")}>
            Projects
          </a>
          {doc ? (
            <>
              <span className="crumb-sep">/</span>
              <a
                href={`/projects/${encodeURIComponent(doc.project)}?tab=documents`}
                className="crumb-link"
                onClick={(e) =>
                  openLink(e, `/projects/${encodeURIComponent(doc.project)}?tab=documents`)
                }
              >
                {doc.project}
              </a>
              <span className="crumb-sep">/</span>
              <span className="topbar-title">{doc.name}</span>
            </>
          ) : null}
        </>
      }
      topbarRight={
        doc ? (
          <div className="segmented" role="group" aria-label="Document view mode">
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
        {loading && !data ? (
          <div className="empty-state">Loading document...</div>
        ) : doc ? (
          <div className="kb-stack">
            <div>
              <h1 className="list-h1">{doc.title}</h1>
              <div className="kb-pill-row">
                <span className="mono-chip">{doc.id}</span>
                <span className="meta-chip">{doc.doc_type}</span>
                <span className="meta-chip">
                  Rev {doc.revision}/{doc.current_revision}
                </span>
                {doc.source_agent ? (
                  <span className="mono-chip">agent: {doc.source_agent}</span>
                ) : null}
                <span className="muted-cell">updated {fmtDate(doc.updated_at)}</span>
              </div>
              {doc.tags && doc.tags.length > 0 ? (
                <div className="kb-tag-wrap" style={{ marginTop: 8 }}>
                  {doc.tags.map((t) => (
                    <span key={t} className="why-category">
                      {t}
                    </span>
                  ))}
                </div>
              ) : null}
            </div>

            {doc.summary ? (
              <section className="kb-card">
                <strong>Summary: </strong>
                <span>{doc.summary}</span>
              </section>
            ) : null}

            {data.links.length > 0 ? (
              <section className="kb-card">
                <div className="kb-card-head">
                  <h2>Advisory Links</h2>
                </div>
                <ul className="kb-repo-list">
                  {data.links.map((l) => (
                    <li key={l.id}>
                      <span className="meta-chip">{l.relation}</span>{" "}
                      {l.source_kind === "doc" ? (
                        <a
                          href={`/document?id=${encodeURIComponent(l.source_id)}`}
                          className="project-link mono"
                          onClick={(e) =>
                            openLink(e, `/document?id=${encodeURIComponent(l.source_id)}`)
                          }
                        >
                          {l.source_id}
                        </a>
                      ) : l.source_kind === "note" ? (
                        <a
                          href={`/note?id=${encodeURIComponent(l.source_id)}`}
                          className="project-link mono"
                          onClick={(e) =>
                            openLink(e, `/note?id=${encodeURIComponent(l.source_id)}`)
                          }
                        >
                          {l.source_id}
                        </a>
                      ) : (
                        <code className="mono">
                          {l.source_kind}:{l.source_id}
                        </code>
                      )}
                      {l.note ? <span className="muted-cell"> ({l.note})</span> : null}
                    </li>
                  ))}
                </ul>
              </section>
            ) : null}

            <section className="kb-card">
              <div className="kb-card-head">
                <h2>Content</h2>
              </div>
              {rawMode ? (
                <pre className="kb-prose-pre mono">{doc.content_md}</pre>
              ) : (
                <MarkdownText text={doc.content_md} />
              )}
            </section>

            {data.chunks.length > 0 ? (
              <section className="kb-card">
                <div className="kb-card-head">
                  <h2>Indexed Chunks ({data.chunks.length})</h2>
                </div>
                <div className="table-surface">
                  <table className="reviews-table">
                    <thead>
                      <tr>
                        <th className="col-num">#</th>
                        <th>Heading</th>
                        <th>Context Prefix</th>
                      </tr>
                    </thead>
                    <tbody>
                      {data.chunks.map((c) => (
                        <tr key={c.id}>
                          <td className="col-num mono-cell">{c.section_index}</td>
                          <td>{c.heading_path}</td>
                          <td className="muted-cell">{c.context_prefix || "-"}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </section>
            ) : null}
          </div>
        ) : null}
      </div>
    </AppShell>
  );
}
