import { useEffect, useMemo, useState, type CSSProperties } from "react";
import { createHighlighterCore, type HighlighterCore, type ThemedToken } from "shiki/core";
import { createJavaScriptRegexEngine } from "shiki/engine/javascript";
import gruvboxDarkMedium from "shiki/themes/gruvbox-dark-medium.mjs";
import gruvboxLightMedium from "shiki/themes/gruvbox-light-medium.mjs";
import langBash from "shiki/langs/bash.mjs";
import langC from "shiki/langs/c.mjs";
import langCpp from "shiki/langs/cpp.mjs";
import langCss from "shiki/langs/css.mjs";
import langDiff from "shiki/langs/diff.mjs";
import langDocker from "shiki/langs/docker.mjs";
import langFish from "shiki/langs/fish.mjs";
import langGo from "shiki/langs/go.mjs";
import langGraphql from "shiki/langs/graphql.mjs";
import langHcl from "shiki/langs/hcl.mjs";
import langHtml from "shiki/langs/html.mjs";
import langIni from "shiki/langs/ini.mjs";
import langJava from "shiki/langs/java.mjs";
import langJavascript from "shiki/langs/javascript.mjs";
import langJson from "shiki/langs/json.mjs";
import langJsx from "shiki/langs/jsx.mjs";
import langKotlin from "shiki/langs/kotlin.mjs";
import langLua from "shiki/langs/lua.mjs";
import langMake from "shiki/langs/make.mjs";
import langMarkdown from "shiki/langs/markdown.mjs";
import langNix from "shiki/langs/nix.mjs";
import langPhp from "shiki/langs/php.mjs";
import langProto from "shiki/langs/proto.mjs";
import langPython from "shiki/langs/python.mjs";
import langRuby from "shiki/langs/ruby.mjs";
import langRust from "shiki/langs/rust.mjs";
import langSql from "shiki/langs/sql.mjs";
import langSwift from "shiki/langs/swift.mjs";
import langToml from "shiki/langs/toml.mjs";
import langTsx from "shiki/langs/tsx.mjs";
import langTypescript from "shiki/langs/typescript.mjs";
import langXml from "shiki/langs/xml.mjs";
import langYaml from "shiki/langs/yaml.mjs";
import langZig from "shiki/langs/zig.mjs";

export type UITheme = "dark" | "light";

export const GRUVBOX_DARK_THEME = "gruvbox-dark-medium";
export const GRUVBOX_LIGHT_THEME = "gruvbox-light-medium";

export function shikiThemeName(theme: UITheme): string {
  return theme === "light" ? GRUVBOX_LIGHT_THEME : GRUVBOX_DARK_THEME;
}

export const SUPPORTED_LANGUAGES = [
  "bash",
  "c",
  "cpp",
  "css",
  "diff",
  "docker",
  "fish",
  "go",
  "graphql",
  "hcl",
  "html",
  "ini",
  "java",
  "javascript",
  "json",
  "jsx",
  "kotlin",
  "lua",
  "make",
  "markdown",
  "nix",
  "php",
  "proto",
  "python",
  "ruby",
  "rust",
  "sql",
  "swift",
  "toml",
  "tsx",
  "typescript",
  "xml",
  "yaml",
  "zig",
] as const;

const SUPPORTED_LANG_SET = new Set<string>(SUPPORTED_LANGUAGES);

const EXT_TO_LANG: Record<string, string> = {
  go: "go",
  rs: "rust",
  ts: "typescript",
  mts: "typescript",
  cts: "typescript",
  tsx: "tsx",
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "jsx",
  c: "c",
  h: "c",
  cc: "cpp",
  cpp: "cpp",
  cxx: "cpp",
  hpp: "cpp",
  hh: "cpp",
  py: "python",
  sql: "sql",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  fish: "fish",
  json: "json",
  jsonc: "json",
  yml: "yaml",
  yaml: "yaml",
  toml: "toml",
  md: "markdown",
  markdown: "markdown",
  html: "html",
  htm: "html",
  css: "css",
  scss: "css",
  tf: "hcl",
  tfvars: "hcl",
  hcl: "hcl",
  proto: "proto",
  php: "php",
  java: "java",
  kt: "kotlin",
  kts: "kotlin",
  rb: "ruby",
  swift: "swift",
  zig: "zig",
  xml: "xml",
  svg: "xml",
  diff: "diff",
  patch: "diff",
  ini: "ini",
  conf: "ini",
  cfg: "ini",
  service: "ini",
  mk: "make",
  nix: "nix",
  lua: "lua",
  gql: "graphql",
  graphql: "graphql",
};

const LANG_ALIAS: Record<string, string> = {
  golang: "go",
  rs: "rust",
  ts: "typescript",
  js: "javascript",
  py: "python",
  sh: "bash",
  shell: "bash",
  shellscript: "bash",
  dockerfile: "docker",
  terraform: "hcl",
  protobuf: "proto",
  makefile: "make",
  yml: "yaml",
  md: "markdown",
  "c++": "cpp",
};

export function resolveLanguageId(filePath: string, explicitLang?: string): string {
  if (explicitLang) {
    const clean = explicitLang.trim().toLowerCase();
    const mapped = LANG_ALIAS[clean] ?? clean;
    if (SUPPORTED_LANG_SET.has(mapped)) {
      return mapped;
    }
  }
  const base = (filePath.split("/").pop() ?? "").toLowerCase();
  if (base === "dockerfile" || base.startsWith("dockerfile.")) {
    return "docker";
  }
  if (base === "makefile" || base === "gnumakefile") {
    return "make";
  }
  if (base === "go.mod" || base === "go.sum") {
    return "go";
  }
  const dot = base.lastIndexOf(".");
  if (dot >= 0 && dot < base.length - 1) {
    const ext = base.slice(dot + 1);
    const hit = EXT_TO_LANG[ext];
    if (hit) {
      return hit;
    }
  }
  return "plaintext";
}

let sharedHighlighterPromise: Promise<HighlighterCore> | null = null;
let loadedHighlighter: HighlighterCore | null = null;

export function getSharedShikiHighlighter(): Promise<HighlighterCore> {
  if (loadedHighlighter) {
    return Promise.resolve(loadedHighlighter);
  }
  if (!sharedHighlighterPromise) {
    sharedHighlighterPromise = createHighlighterCore({
      themes: [gruvboxDarkMedium, gruvboxLightMedium],
      langs: [
        langBash,
        langC,
        langCpp,
        langCss,
        langDiff,
        langDocker,
        langFish,
        langGo,
        langGraphql,
        langHcl,
        langHtml,
        langIni,
        langJava,
        langJavascript,
        langJson,
        langJsx,
        langKotlin,
        langLua,
        langMake,
        langMarkdown,
        langNix,
        langPhp,
        langProto,
        langPython,
        langRuby,
        langRust,
        langSql,
        langSwift,
        langToml,
        langTsx,
        langTypescript,
        langXml,
        langYaml,
        langZig,
      ],
      engine: createJavaScriptRegexEngine({ forgiving: true }),
    }).then((hl) => {
      loadedHighlighter = hl;
      return hl;
    });
  }
  return sharedHighlighterPromise;
}

const MAX_TOKEN_CACHE_ENTRIES = 128;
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

export function tokenStyle(
  tok: Pick<ThemedToken, "color" | "fontStyle">,
): CSSProperties | undefined {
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
  theme: UITheme,
): ThemedToken[][] | null {
  const lang = resolveLanguageId(filePath);
  const themeName = shikiThemeName(theme);
  const cacheKey = `${themeName}\0${lang}\0${code}`;

  const syncTokens = useMemo(() => {
    if (!code || lang === "plaintext") {
      return null;
    }
    const cached = tokenCache.get(cacheKey);
    if (cached) {
      return cached;
    }
    if (!loadedHighlighter) {
      return null;
    }
    try {
      const res = loadedHighlighter.codeToTokens(code, { lang, theme: themeName });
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
    if (!code || syncTokens !== null || lang === "plaintext") {
      return;
    }
    let cancelled = false;
    void getSharedShikiHighlighter()
      .then((highlighter) => {
        if (cancelled) {
          return;
        }
        const res = highlighter.codeToTokens(code, { lang, theme: themeName });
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
