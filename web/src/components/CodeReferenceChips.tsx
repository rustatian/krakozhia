import { Fragment, useEffect, useMemo, useState, type CSSProperties } from "react";
import {
  getFiletypeFromFileName,
  getHighlighterIfLoaded,
  getSharedHighlighter,
  type ThemedToken,
} from "@pierre/diffs";
import { ChevronDown, ChevronRight, ExternalLink } from "lucide-react";
import type { ResolvedCodeReference } from "../lib/reviewUtils";

interface CodeReferenceChipsProps {
  refs: ResolvedCodeReference[];
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}

const MAX_TOKEN_CACHE_ENTRIES = 64;
const tokenCache = new Map<string, ThemedToken[][]>();

function cacheTokens(key: string, lines: ThemedToken[][]): void {
  if (tokenCache.has(key)) {
    tokenCache.delete(key);
  } else if (tokenCache.size >= MAX_TOKEN_CACHE_ENTRIES) {
    const oldest = tokenCache.keys().next().value;
    if (oldest !== undefined) {
      tokenCache.delete(oldest);
    }
  }
  tokenCache.set(key, lines);
}

function tokenStyle(tok: ThemedToken): CSSProperties | undefined {
  if (!tok.color && !tok.fontStyle) {
    return undefined;
  }
  const style: CSSProperties = {};
  if (tok.color) {
    style.color = tok.color;
  }
  if (tok.fontStyle) {
    if ((tok.fontStyle & 1) !== 0) {
      style.fontStyle = "italic";
    }
    if ((tok.fontStyle & 2) !== 0) {
      style.fontWeight = 600;
    }
    const decorations: string[] = [];
    if ((tok.fontStyle & 4) !== 0) {
      decorations.push("underline");
    }
    if ((tok.fontStyle & 8) !== 0) {
      decorations.push("line-through");
    }
    if (decorations.length > 0) {
      style.textDecoration = decorations.join(" ");
    }
  }
  return style;
}

export interface CodeReferenceChipProps {
  refItem: ResolvedCodeReference;
  isOpen: boolean;
  compact?: boolean;
  onToggle: () => void;
}

export function CodeReferenceChip({
  refItem,
  isOpen,
  compact = false,
  onToggle,
}: CodeReferenceChipProps) {
  const lineLabel =
    refItem.startLine > 0
      ? refItem.endLine > refItem.startLine
        ? `L${refItem.startLine}-${refItem.endLine}`
        : `L${refItem.startLine}`
      : "";
  const baseName = refItem.filePath.includes("/")
    ? refItem.filePath.slice(refItem.filePath.lastIndexOf("/") + 1)
    : refItem.filePath;
  const iconSize = compact ? 11 : 12;
  const classes = [
    "code-ref-chip",
    compact ? "code-ref-chip--compact" : "",
    isOpen ? "code-ref-chip--open" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <button
      type="button"
      className={classes}
      aria-expanded={isOpen}
      title={refItem.filePath}
      onClick={onToggle}
    >
      {isOpen ? <ChevronDown size={iconSize} /> : <ChevronRight size={iconSize} />}
      <span className="code-ref-path">{baseName}</span>
      {refItem.symbol ? <span className="code-ref-symbol">{refItem.symbol}</span> : null}
      {lineLabel ? <span className="code-ref-lines">{lineLabel}</span> : null}
    </button>
  );
}

export interface CodeReferenceDrawerProps {
  activeRef: ResolvedCodeReference;
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}

export function CodeReferenceDrawer({
  activeRef,
  theme = "dark",
  onJumpToFile,
}: CodeReferenceDrawerProps) {
  const lang = getFiletypeFromFileName(activeRef.filePath);
  const themeName = theme === "light" ? "pierre-light" : "pierre-dark";
  const cacheKey = `${themeName}\0${lang}\0${activeRef.snippet}`;

  const syncTokens = useMemo(() => {
    if (lang === "text") {
      return null;
    }
    const cached = tokenCache.get(cacheKey);
    if (cached) {
      return cached;
    }
    const loaded = getHighlighterIfLoaded({ theme: themeName, lang });
    if (!loaded) {
      return null;
    }
    try {
      const res = loaded.codeToTokens(activeRef.snippet, { lang, theme: themeName });
      cacheTokens(cacheKey, res.tokens);
      return res.tokens;
    } catch {
      return null;
    }
  }, [cacheKey, lang, themeName, activeRef.snippet]);

  const [asyncState, setAsyncState] = useState<{
    key: string;
    tokens: ThemedToken[][];
  } | null>(null);

  useEffect(() => {
    if (syncTokens !== null || lang === "text") {
      return;
    }
    let cancelled = false;
    void getSharedHighlighter({ themes: [themeName], langs: [lang] })
      .then((highlighter) => {
        if (cancelled) {
          return;
        }
        const res = highlighter.codeToTokens(activeRef.snippet, {
          lang,
          theme: themeName,
        });
        cacheTokens(cacheKey, res.tokens);
        setAsyncState({ key: cacheKey, tokens: res.tokens });
      })
      .catch(() => {
        // Keep plain-text fallback when highlighter initialization fails.
      });
    return () => {
      cancelled = true;
    };
  }, [cacheKey, lang, themeName, activeRef.snippet, syncTokens]);

  const lineTokens =
    syncTokens ?? (asyncState?.key === cacheKey ? asyncState.tokens : null);

  return (
    <div className="code-ref-drawer">
      <div className="code-ref-drawer-head">
        <div className="code-ref-drawer-title">
          <span className="code-ref-drawer-path">{activeRef.filePath}</span>
          {activeRef.symbol ? (
            <span className="code-ref-drawer-sym">{activeRef.symbol}</span>
          ) : null}
          {activeRef.startLine > 0 ? (
            <span className="code-ref-drawer-loc">
              L{activeRef.startLine}
              {activeRef.endLine > activeRef.startLine
                ? `-${activeRef.endLine}`
                : ""}
            </span>
          ) : null}
          {!activeRef.inReview ? (
            <span className="code-ref-drawer-badge">Context snippet</span>
          ) : null}
        </div>
        {activeRef.inReview && onJumpToFile ? (
          <button
            type="button"
            className="btn-link code-ref-jump"
            onClick={() => onJumpToFile(activeRef.filePath)}
          >
            <ExternalLink size={11} />
            <span>Jump to file</span>
          </button>
        ) : null}
      </div>
      <div className="code-ref-code">
        {activeRef.snippet.split("\n").map((line, idx) => {
          const lineNo = activeRef.startLine > 0 ? activeRef.startLine + idx : 0;
          const isHighlighted =
            lineNo > 0 &&
            activeRef.highlightStart !== undefined &&
            activeRef.highlightEnd !== undefined &&
            lineNo >= activeRef.highlightStart &&
            lineNo <= activeRef.highlightEnd;
          const tokens = lineTokens?.[idx];
          return (
            <div
              key={idx}
              className={
                isHighlighted
                  ? "code-ref-line code-ref-line--hl"
                  : "code-ref-line"
              }
            >
              {lineNo > 0 ? (
                <span className="code-ref-ln">{lineNo}</span>
              ) : null}
              <code className="code-ref-text">
                {tokens && tokens.length > 0
                  ? tokens.map((tok, tIdx) => {
                      const style = tok.content.trim() ? tokenStyle(tok) : undefined;
                      return style ? (
                        <span key={tIdx} style={style}>
                          {tok.content}
                        </span>
                      ) : (
                        <Fragment key={tIdx}>{tok.content}</Fragment>
                      );
                    })
                  : line || " "}
              </code>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function CodeReferenceChips({
  refs,
  theme = "dark",
  onJumpToFile,
}: CodeReferenceChipsProps) {
  const [expandedKey, setExpandedKey] = useState<string | null>(null);

  if (refs.length === 0) {
    return null;
  }

  const activeRef = refs.find((r) => r.key === expandedKey) ?? null;

  return (
    <div className="code-refs">
      <div className="code-ref-list">
        {refs.map((ref) => (
          <CodeReferenceChip
            key={ref.key}
            refItem={ref}
            isOpen={expandedKey === ref.key}
            onToggle={() =>
              setExpandedKey((prev) => (prev === ref.key ? null : ref.key))
            }
          />
        ))}
      </div>

      {activeRef ? (
        <CodeReferenceDrawer
          activeRef={activeRef}
          theme={theme}
          onJumpToFile={onJumpToFile}
        />
      ) : null}
    </div>
  );
}
