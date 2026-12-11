import { useEffect, useMemo, useState, type CSSProperties } from "react";
import {
  getFiletypeFromFileName,
  getHighlighterIfLoaded,
  getSharedHighlighter,
  type ThemedToken,
} from "@pierre/diffs";

const MAX_TOKEN_CACHE_ENTRIES = 96;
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

export function tokenStyle(tok: ThemedToken): CSSProperties | undefined {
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

export function useHighlightedLines(
  code: string,
  filePath: string,
  theme: "dark" | "light",
): ThemedToken[][] | null {
  const lang = getFiletypeFromFileName(filePath);
  const themeName = theme === "light" ? "pierre-light" : "pierre-dark";
  const cacheKey = `${themeName}\0${lang}\0${code}`;

  const syncTokens = useMemo(() => {
    if (!code || lang === "text") {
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
      const res = loaded.codeToTokens(code, { lang, theme: themeName });
      cacheTokens(cacheKey, res.tokens);
      return res.tokens;
    } catch {
      return null;
    }
  }, [cacheKey, code, lang, themeName]);

  const [asyncState, setAsyncState] = useState<{
    key: string;
    tokens: ThemedToken[][];
  } | null>(null);

  useEffect(() => {
    if (!code || syncTokens !== null || lang === "text") {
      return;
    }
    let cancelled = false;
    void getSharedHighlighter({ themes: [themeName], langs: [lang] })
      .then((highlighter) => {
        if (cancelled) {
          return;
        }
        const res = highlighter.codeToTokens(code, {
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
  }, [cacheKey, code, lang, syncTokens, themeName]);

  return syncTokens ?? (asyncState?.key === cacheKey ? asyncState.tokens : null);
}
