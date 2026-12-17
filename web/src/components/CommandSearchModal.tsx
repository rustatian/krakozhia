import { useEffect, useRef, useState } from "react";
import {
  BookMarked,
  BookOpen,
  ExternalLink,
  FileText,
  GitPullRequest,
  Loader2,
  Search,
  StickyNote,
  X,
} from "lucide-react";
import { createLatestRequestGuard, type LatestRequestGuard } from "../lib/reviewUtils";
import { searchKnowledgeUI } from "../uiApi";
import type { KBSearchHit, KBSearchRequest } from "../uiTypes";
import { isSafeHttpURL, segmentedItem, segmentedWrap, tonePill } from "./ui";

interface CommandSearchModalProps {
  open: boolean;
  onClose: () => void;
  onNavigate: (url: string) => void;
}

const KIND_TABS: Array<{ value: NonNullable<KBSearchRequest["kind"]>; label: string }> = [
  { value: "", label: "All" },
  { value: "doc", label: "Docs" },
  { value: "note", label: "Notes" },
  { value: "learning", label: "Learnings" },
  { value: "resource", label: "Resources" },
  { value: "github", label: "GitHub" },
];

function KindIcon({ kind }: { kind: string }) {
  switch (kind) {
    case "doc":
      return <FileText size={14} className="shrink-0 text-[var(--text-muted)]" />;
    case "note":
      return <StickyNote size={14} className="shrink-0 text-[var(--text-muted)]" />;
    case "learning":
      return <BookOpen size={14} className="shrink-0 text-[var(--accent-emerald-text)]" />;
    case "resource":
      return <BookMarked size={14} className="shrink-0 text-[var(--accent-sky-text)]" />;
    case "github":
      return <GitPullRequest size={14} className="shrink-0 text-[var(--accent-violet-text)]" />;
    default:
      return <Search size={14} className="shrink-0 text-[var(--text-muted)]" />;
  }
}

export function CommandSearchModal({
  open,
  onClose,
  onNavigate,
}: CommandSearchModalProps) {
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState<NonNullable<KBSearchRequest["kind"]>>("");
  const [hits, setHits] = useState<KBSearchHit[]>([]);
  const [meta, setMeta] = useState<{ queryMs: number; degraded: boolean } | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const guardRef = useRef<LatestRequestGuard | null>(null);
  guardRef.current ??= createLatestRequestGuard();

  useEffect(() => {
    if (!open) {
      return;
    }
    setSelectedIndex(0);
    window.setTimeout(() => inputRef.current?.focus(), 0);
  }, [open]);

  useEffect(() => {
    if (!open) {
      return;
    }
    const trimmed = query.trim();
    const guard = guardRef.current!;
    if (!trimmed) {
      guard.abort();
      setHits([]);
      setMeta(null);
      setError(null);
      setLoading(false);
      return;
    }
    const timer = window.setTimeout(() => {
      const req = guard.next();
      setLoading(true);
      searchKnowledgeUI({ query: trimmed, kind, limit: 12 }, req.signal)
        .then((res) => {
          if (!req.isCurrent()) {
            return;
          }
          setHits(res.hits ?? []);
          setMeta({ queryMs: res.query_ms, degraded: res.degraded });
          setSelectedIndex(0);
          setError(null);
        })
        .catch((err) => {
          if (!req.isCurrent()) {
            return;
          }
          setError(err instanceof Error ? err.message : "Search failed");
        })
        .finally(() => {
          if (req.isCurrent()) {
            setLoading(false);
          }
        });
    }, 160);

    return () => {
      window.clearTimeout(timer);
      guard.abort();
    };
  }, [open, query, kind]);

  if (!open) {
    return null;
  }

  function openHit(hit: KBSearchHit) {
    if (hit.kind === "doc") {
      onNavigate(`/document?id=${encodeURIComponent(hit.id)}`);
      onClose();
      return;
    }
    if (hit.kind === "note") {
      onNavigate(`/note?id=${encodeURIComponent(hit.id)}`);
      onClose();
      return;
    }
    if (hit.kind === "learning") {
      onNavigate(`/learnings?q=${encodeURIComponent(hit.id)}`);
      onClose();
      return;
    }
    if (hit.kind === "resource") {
      onNavigate(`/resources?q=${encodeURIComponent(hit.title || hit.id)}`);
      onClose();
      return;
    }
    if (hit.kind === "github" && hit.url && isSafeHttpURL(hit.url)) {
      window.open(hit.url, "_blank", "noopener,noreferrer");
      onClose();
      return;
    }
    if (hit.project) {
      onNavigate(`/projects/${encodeURIComponent(hit.project)}`);
      onClose();
    }
  }

  function handleKeyDown(e: React.KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    } else if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelectedIndex((prev) => (hits.length > 0 ? (prev + 1) % hits.length : 0));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelectedIndex((prev) =>
        hits.length > 0 ? (prev - 1 + hits.length) % hits.length : 0,
      );
    } else if (e.key === "Enter" && hits[selectedIndex]) {
      e.preventDefault();
      openHit(hits[selectedIndex]);
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/65 pt-[11vh] px-4 backdrop-blur-xs"
      role="dialog"
      aria-modal="true"
      aria-label="Search knowledge base"
      onClick={onClose}
      onKeyDown={handleKeyDown}
    >
      <div
        className="w-full max-w-2xl overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center gap-2.5 border-b border-[var(--border-subtle)] px-3.5 py-2.5">
          {loading ? (
            <Loader2 size={16} className="shrink-0 animate-spin text-[var(--accent-emerald-text)]" />
          ) : (
            <Search size={16} className="shrink-0 text-[var(--text-muted)]" />
          )}
          <input
            ref={inputRef}
            type="text"
            className="w-full bg-transparent text-sm text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:outline-none"
            placeholder="Search docs, notes, learnings, resources, or GitHub items..."
            aria-label="Search knowledge base query"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          {query ? (
            <button
              type="button"
              className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
              aria-label="Clear search"
              onClick={() => setQuery("")}
            >
              <X size={14} />
            </button>
          ) : null}
          <kbd className="hidden sm:inline-flex items-center rounded border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-1.5 py-0.5 text-[11px] text-[var(--text-muted)]">
            Esc
          </kbd>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/60 px-3.5 py-2">
          <div className={segmentedWrap} role="tablist" aria-label="Filter search by kind">
            {KIND_TABS.map((t) => (
              <button
                key={t.value || "all"}
                type="button"
                role="tab"
                aria-selected={kind === t.value}
                className={segmentedItem(kind === t.value)}
                onClick={() => setKind(t.value)}
              >
                {t.label}
              </button>
            ))}
          </div>
          {meta ? (
            <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
              {hits.length} results · {Math.round(meta.queryMs)}ms
              {meta.degraded ? " (lexical)" : ""}
            </span>
          ) : null}
        </div>

        <div className="max-h-[55vh] overflow-y-auto p-2">
          {error ? (
            <div className="rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3 py-2 text-xs text-[var(--accent-rose-text)]">
              {error}
            </div>
          ) : !query.trim() ? (
            <div className="px-3 py-8 text-center text-[13px] text-[var(--text-secondary)]">
              Type to search hybrid vector, full-text, and knowledge graph records.
            </div>
          ) : loading && hits.length === 0 ? (
            <div className="px-3 py-8 text-center text-[13px] text-[var(--text-secondary)]">
              Searching knowledge base...
            </div>
          ) : hits.length === 0 ? (
            <div className="px-3 py-8 text-center text-[13px] text-[var(--text-secondary)]">
              No matching records found. Try switching the filter tab (for example Learnings).
            </div>
          ) : (
            <ul className="space-y-1" role="listbox">
              {hits.map((hit, idx) => {
                const active = idx === selectedIndex;
                return (
                  <li key={`${hit.kind}:${hit.id}:${idx}`}>
                    <button
                      type="button"
                      role="option"
                      aria-selected={active}
                      className={[
                        "w-full rounded-lg border px-3 py-2.5 text-left transition-colors duration-150",
                        active
                          ? "border-[var(--border-strong)] bg-[var(--bg-elevated)]"
                          : "border-transparent hover:bg-[var(--bg-elevated)]/60",
                      ].join(" ")}
                      onMouseEnter={() => setSelectedIndex(idx)}
                      onClick={() => openHit(hit)}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex min-w-0 items-center gap-2">
                          <KindIcon kind={hit.kind} />
                          <span className="truncate text-[13px] font-medium text-[var(--text-primary)]">
                            {hit.title || hit.id}
                          </span>
                          {hit.kind === "github" ? (
                            <ExternalLink size={12} className="shrink-0 text-[var(--text-muted)]" />
                          ) : null}
                        </div>
                        <div className="flex shrink-0 items-center gap-1.5">
                          {hit.project ? (
                            <span className="font-mono text-[11px] text-[var(--text-muted)]">
                              {hit.project}
                            </span>
                          ) : null}
                          <span className={tonePill("neutral")}>{hit.kind}</span>
                        </div>
                      </div>
                      {hit.heading_path ? (
                        <div className="mt-0.5 truncate font-mono text-[11px] text-[var(--text-muted)]">
                          {hit.heading_path}
                        </div>
                      ) : null}
                      {hit.snippet ? (
                        <p className="mt-1 line-clamp-2 text-xs text-[var(--text-secondary)]">
                          {hit.snippet}
                        </p>
                      ) : null}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>

        <div className="flex items-center justify-between border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/60 px-3.5 py-2 text-[11px] text-[var(--text-muted)]">
          <span>Use ↑ ↓ to navigate and Enter to open</span>
          <span className="font-mono">POST /ui/api/search</span>
        </div>
      </div>
    </div>
  );
}
