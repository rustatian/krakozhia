import { structuredPatch } from "diff";
import type {
  FileChangeType,
  Review,
  ReviewCodeReference,
  ReviewCommentThread,
  ReviewFile,
  ReviewRevisionInfo,
  ReviewSummaryResponse,
} from "../types";

export interface OrderedFiles {
  changedFiles: ReviewFile[];
  contextFiles: ReviewFile[];
}

export interface InterRevisionFilePair {
  path: string;
  oldPath?: string;
  changeType: FileChangeType;
  language?: string;
  beforeContent: string;
  afterContent: string;
  addedLines: number;
  deletedLines: number;
  omittedReason?: string;
  headFile: ReviewFile | null;
  isUnchangedBetweenRevisions: boolean;
}

export interface CompareStepSummary {
  fromRevision: number;
  toRevision: number;
  headSHA: string;
  stepSummaryMD: string;
}

export type OverviewDisplayMode =
  | {
      kind: "compare";
      fromRevision: number;
      toRevision: number;
      steps: CompareStepSummary[];
    }
  | {
      kind: "base_latest";
      latestRevision: number;
    }
  | {
      kind: "base_historical";
      latestRevision: number;
      previousRevision: number;
      stepSummaryMD: string;
    };

export function getLatestOverviewRevision(
  revisions: ReviewRevisionInfo[],
  fallbackRevision: number,
): number {
  let latestReady = 0;
  let maxRevision = 0;
  for (const r of revisions) {
    if (r.revision > maxRevision) {
      maxRevision = r.revision;
    }
    if (r.status === "ready" && r.revision > latestReady) {
      latestReady = r.revision;
    }
  }
  if (latestReady > 0) {
    return latestReady;
  }
  return fallbackRevision > 0 ? fallbackRevision : maxRevision;
}

export function collectCompareStepSummaries(
  revisions: ReviewRevisionInfo[],
  fromRevision: number,
  toRevision: number,
): CompareStepSummary[] {
  if (fromRevision <= 0 || toRevision <= fromRevision) {
    return [];
  }
  const candidates = revisions
    .filter((r) => r.revision > fromRevision && r.revision <= toRevision)
    .sort((a, b) => a.revision - b.revision);

  const steps: CompareStepSummary[] = [];
  let prevRev = fromRevision;
  for (const item of candidates) {
    if (item.status === "draft") {
      continue;
    }
    steps.push({
      fromRevision: prevRev,
      toRevision: item.revision,
      headSHA: item.head_sha,
      stepSummaryMD: (item.step_summary_md ?? "").trim(),
    });
    prevRev = item.revision;
  }
  return steps;
}

export function resolveOverviewDisplayMode(params: {
  revisions: ReviewRevisionInfo[];
  currentRevision: number;
  compareRevision: number;
  fallbackLatestRevision: number;
  currentStepSummaryMD?: string;
}): OverviewDisplayMode {
  const {
    revisions,
    currentRevision,
    compareRevision,
    fallbackLatestRevision,
    currentStepSummaryMD,
  } = params;

  if (compareRevision > 0 && compareRevision < currentRevision) {
    return {
      kind: "compare",
      fromRevision: compareRevision,
      toRevision: currentRevision,
      steps: collectCompareStepSummaries(revisions, compareRevision, currentRevision),
    };
  }

  const latestRevision = getLatestOverviewRevision(revisions, fallbackLatestRevision);
  if (currentRevision >= latestRevision) {
    return { kind: "base_latest", latestRevision };
  }

  const currentEntry = revisions.find((r) => r.revision === currentRevision);
  const stepSummaryMD = (currentStepSummaryMD ?? currentEntry?.step_summary_md ?? "").trim();
  let prevReady = 0;
  let prevAny = 0;
  for (const r of revisions) {
    if (r.revision >= currentRevision) {
      continue;
    }
    if (r.revision > prevAny) {
      prevAny = r.revision;
    }
    if (r.status === "ready" && r.revision > prevReady) {
      prevReady = r.revision;
    }
  }
  const previousRevision = prevReady > 0 ? prevReady : prevAny;

  return {
    kind: "base_historical",
    latestRevision,
    previousRevision,
    stepSummaryMD,
  };
}

export function orderReviewFiles(
  files: ReviewFile[],
  readingOrder: string[],
): OrderedFiles {
  const changedByPath = new Map<string, ReviewFile>();
  const rawChanged: ReviewFile[] = [];
  const rawContext: ReviewFile[] = [];

  for (const file of files) {
    if (file.change_type === "context") {
      rawContext.push(file);
    } else {
      changedByPath.set(file.path, file);
      rawChanged.push(file);
    }
  }

  const orderedChanged: ReviewFile[] = [];
  const used = new Set<string>();

  for (const targetPath of readingOrder) {
    const found = changedByPath.get(targetPath);
    if (found && !used.has(targetPath)) {
      orderedChanged.push(found);
      used.add(targetPath);
    }
  }

  for (const file of rawChanged) {
    if (!used.has(file.path)) {
      orderedChanged.push(file);
      used.add(file.path);
    }
  }

  const contextByPath = new Map(rawContext.map((f) => [f.path, f]));
  const orderedContext: ReviewFile[] = [];
  const usedContext = new Set<string>();

  for (const targetPath of readingOrder) {
    const found = contextByPath.get(targetPath);
    if (found && !usedContext.has(targetPath)) {
      orderedContext.push(found);
      usedContext.add(targetPath);
    }
  }

  for (const file of rawContext) {
    if (!usedContext.has(file.path)) {
      orderedContext.push(file);
      usedContext.add(file.path);
    }
  }

  return { changedFiles: orderedChanged, contextFiles: orderedContext };
}

function countInterRevisionLineDiff(
  path: string,
  oldPath: string | undefined,
  changeType: FileChangeType,
  beforeContent: string,
  afterContent: string,
): { added: number; deleted: number } {
  if (beforeContent === afterContent) {
    return { added: 0, deleted: 0 };
  }
  const left = changeType === "added" ? "" : beforeContent;
  const right = changeType === "deleted" ? "" : afterContent;
  try {
    const patch = structuredPatch(oldPath || path, path, left, right, "", "", {
      context: 0,
    });
    let added = 0;
    let deleted = 0;
    for (const hunk of patch.hunks) {
      for (const line of hunk.lines) {
        if (line.startsWith("+")) {
          added += 1;
        } else if (line.startsWith("-")) {
          deleted += 1;
        }
      }
    }
    return { added, deleted };
  } catch {
    return { added: 0, deleted: 0 };
  }
}

export function pairInterRevisionFiles(
  baseFiles: ReviewFile[],
  headFiles: ReviewFile[],
): InterRevisionFilePair[] {
  const baseChanged = new Map<string, ReviewFile>();
  for (const f of baseFiles) {
    if (f.change_type !== "context") {
      baseChanged.set(f.path, f);
    }
  }

  const pairs: InterRevisionFilePair[] = [];
  const handled = new Set<string>();

  for (const hf of headFiles) {
    if (hf.change_type === "context") {
      continue;
    }
    handled.add(hf.path);
    const bf = baseChanged.get(hf.path);

    if (bf) {
      const bfDeleted = bf.change_type === "deleted";
      const hfDeleted = hf.change_type === "deleted";
      const beforeContent = bfDeleted ? "" : bf.after_content;
      const afterContent = hfDeleted ? "" : hf.after_content;
      const beforeSHA = bfDeleted ? "" : (bf.after_sha ?? "");
      const afterSHA = hfDeleted ? "" : (hf.after_sha ?? "");
      const omittedReason = hf.omitted_reason || bf.omitted_reason;

      let changeType: FileChangeType = "modified";
      if (bfDeleted && !hfDeleted) {
        changeType = "added";
      } else if (hfDeleted) {
        changeType = "deleted";
      }

      let sameContent = false;
      if (!omittedReason) {
        sameContent = beforeContent === afterContent && bfDeleted === hfDeleted;
      } else if (bfDeleted && hfDeleted) {
        sameContent = true;
      } else if (beforeSHA !== "" && afterSHA !== "") {
        sameContent = beforeSHA === afterSHA && bfDeleted === hfDeleted;
      } else {
        sameContent =
          (bf.omitted_reason ?? "") === (hf.omitted_reason ?? "") &&
          bf.change_type === hf.change_type &&
          bf.added_lines === hf.added_lines &&
          bf.deleted_lines === hf.deleted_lines;
      }

      let counts = { added: 0, deleted: 0 };
      if (!sameContent && !omittedReason) {
        counts = countInterRevisionLineDiff(
          hf.path,
          undefined,
          changeType,
          beforeContent,
          afterContent,
        );
      }

      pairs.push({
        path: hf.path,
        oldPath: undefined,
        changeType,
        language: hf.language,
        beforeContent,
        afterContent,
        addedLines: counts.added,
        deletedLines: counts.deleted,
        omittedReason,
        headFile: hf,
        isUnchangedBetweenRevisions: sameContent,
      });
      continue;
    }

    const beforeContent = hf.change_type === "added" ? "" : hf.before_content;
    const afterContent = hf.change_type === "deleted" ? "" : hf.after_content;
    const omittedReason = hf.omitted_reason;
    const counts = omittedReason
      ? { added: hf.added_lines, deleted: hf.deleted_lines }
      : countInterRevisionLineDiff(
          hf.path,
          hf.old_path,
          hf.change_type,
          beforeContent,
          afterContent,
        );

    pairs.push({
      path: hf.path,
      oldPath: hf.old_path,
      changeType: hf.change_type,
      language: hf.language,
      beforeContent,
      afterContent,
      addedLines: counts.added,
      deletedLines: counts.deleted,
      omittedReason,
      headFile: hf,
      isUnchangedBetweenRevisions: false,
    });
  }

  for (const bf of baseFiles) {
    if (bf.change_type === "context" || handled.has(bf.path)) {
      continue;
    }
    // A file present in Rev A diff and absent in Rev B diff was reverted back to base_sha.
    const beforeContent = bf.change_type === "deleted" ? "" : bf.after_content;
    const afterContent = bf.change_type === "added" ? "" : bf.before_content;
    let revertType: FileChangeType = "modified";
    if (bf.change_type === "added") {
      revertType = "deleted";
    } else if (bf.change_type === "deleted") {
      revertType = "added";
    }
    const counts = bf.omitted_reason
      ? { added: bf.deleted_lines, deleted: bf.added_lines }
      : countInterRevisionLineDiff(
          bf.path,
          bf.old_path,
          revertType,
          beforeContent,
          afterContent,
        );
    pairs.push({
      path: bf.path,
      oldPath: bf.old_path,
      changeType: revertType,
      language: bf.language,
      beforeContent,
      afterContent,
      addedLines: counts.added,
      deletedLines: counts.deleted,
      omittedReason: bf.omitted_reason,
      headFile: null,
      isUnchangedBetweenRevisions: false,
    });
  }

  return pairs;
}

export function countCommentsByFile(
  threads: ReviewCommentThread[],
): Record<string, { open: number; total: number }> {
  const counts: Record<string, { open: number; total: number }> = {};
  for (const thread of threads) {
    const filePath = thread.root.file_path;
    if (!filePath) {
      continue;
    }
    const entry = (counts[filePath] ??= { open: 0, total: 0 });
    entry.total += 1;
    if (thread.root.status === "open") {
      entry.open += 1;
    }
  }
  return counts;
}

export interface ResolvedCodeReference {
  key: string;
  filePath: string;
  symbol?: string;
  startLine: number;
  endLine: number;
  snippet: string;
  highlightStart?: number;
  highlightEnd?: number;
  inReview: boolean;
}

const MAX_SNIPPET_LINES = 45;
const SYMBOL_CONTEXT_LINES = 6;
const SINGLE_LINE_CONTEXT = 2;
const MAX_DECL_SNIPPET_LINES = 16;
const MAX_AUTO_CROSS_FILE_REFS = 6;

const FILE_EXTENSION_SET = new Set([
  "rs",
  "c",
  "h",
  "cc",
  "cpp",
  "cxx",
  "hpp",
  "hh",
  "go",
  "ts",
  "tsx",
  "js",
  "jsx",
  "mts",
  "cts",
  "py",
  "md",
  "sql",
  "json",
  "yaml",
  "yml",
  "toml",
  "css",
  "html",
  "sh",
  "txt",
  "lock",
  "php",
  "mod",
  "sum",
  "swift",
  "proto",
  "rb",
  "java",
  "kt",
  "mjs",
  "cjs",
  "vue",
  "xml",
]);

const GENERIC_BARE_SYMBOLS = new Set([
  "new",
  "run",
  "get",
  "set",
  "err",
  "ok",
  "id",
  "main",
  "init",
  "open",
  "close",
  "read",
  "write",
  "test",
  "from",
  "into",
  "clone",
  "default",
  "drop",
  "fmt",
  "len",
  "push",
  "pop",
  "call",
  "start",
  "stop",
  "String",
  "Error",
  "Option",
  "Result",
  "Vec",
  "Box",
  "Arc",
  "Mutex",
]);

const C_CONTROL_KEYWORDS = new Set([
  "if",
  "else",
  "for",
  "while",
  "switch",
  "return",
  "sizeof",
  "typeof",
  "typedef",
  "struct",
  "enum",
  "union",
]);

export interface InlineTextSegment {
  text: string;
  code: boolean;
}

const AUTO_CODE_SCANNER =
  /(https?:\/\/[^\s<>"')]+)|\b([A-Za-z_][A-Za-z0-9_]*(?:(?:::|\.)[A-Za-z_][A-Za-z0-9_]*)*(?:\(\))?)/g;

function hasCodeTokenShape(token: string): boolean {
  if (token.endsWith("()") || token.includes("::") || token.includes(".")) {
    return true;
  }
  const underscoreIdx = token.indexOf("_", 1);
  if (underscoreIdx > 0 && underscoreIdx < token.length - 1) {
    return true;
  }
  return /[a-z][0-9]*[A-Z]/.test(token);
}

function hasFileExtension(token: string): boolean {
  const dotIdx = token.lastIndexOf(".");
  if (dotIdx <= 0 || dotIdx >= token.length - 1) {
    return false;
  }
  return FILE_EXTENSION_SET.has(token.slice(dotIdx + 1).toLowerCase());
}

function shouldHighlightAutoCodeToken(
  token: string,
  prevChar: string,
  nextChar: string,
  afterNextChar: string,
): boolean {
  if (!hasCodeTokenShape(token)) {
    return false;
  }
  if (prevChar && /[A-Za-z0-9_./-]/.test(prevChar)) {
    return false;
  }
  if (nextChar && /[A-Za-z0-9_/-]/.test(nextChar)) {
    return false;
  }
  if (!token.endsWith("()")) {
    if (nextChar === ":" && afterNextChar && /[0-9]/.test(afterNextChar)) {
      return false;
    }
    if (nextChar === "." && afterNextChar && /[A-Za-z0-9_]/.test(afterNextChar)) {
      return false;
    }
    if (
      !token.includes("::") &&
      token.includes(".") &&
      (hasFileExtension(token) || /^[A-Za-z](?:\.[A-Za-z])+$/.test(token))
    ) {
      return false;
    }
  }
  return true;
}

export function splitAutoCodeTokens(text: string): InlineTextSegment[] {
  if (!text) {
    return [];
  }
  const segments: InlineTextSegment[] = [];
  let lastIndex = 0;

  const pushSegment = (segment: InlineTextSegment) => {
    const prev = segments[segments.length - 1];
    if (prev && !prev.code && !segment.code) {
      prev.text += segment.text;
      return;
    }
    segments.push(segment);
  };

  for (const match of text.matchAll(AUTO_CODE_SCANNER)) {
    const idx = match.index ?? 0;
    const url = match[1];
    const codeToken = match[2];

    if (url) {
      if (idx > lastIndex) {
        pushSegment({ text: text.slice(lastIndex, idx), code: false });
      }
      pushSegment({ text: url, code: false });
      lastIndex = idx + url.length;
      continue;
    }
    if (!codeToken) {
      continue;
    }
    const prevChar = idx > 0 ? text[idx - 1] : "";
    const nextIdx = idx + codeToken.length;
    const nextChar = nextIdx < text.length ? text[nextIdx] : "";
    const afterNextChar = nextIdx + 1 < text.length ? text[nextIdx + 1] : "";
    if (!shouldHighlightAutoCodeToken(codeToken, prevChar, nextChar, afterNextChar)) {
      continue;
    }
    if (idx > lastIndex) {
      pushSegment({ text: text.slice(lastIndex, idx), code: false });
    }
    pushSegment({ text: codeToken, code: true });
    lastIndex = nextIdx;
  }

  if (lastIndex < text.length) {
    pushSegment({ text: text.slice(lastIndex), code: false });
  }
  return segments;
}

export interface SymbolDeclaration {
  symbol: string;
  qualified?: string;
  filePath: string;
  line: number;
  endLine: number;
  snippet: string;
  isHeaderDecl?: boolean;
}

interface CodeScanOptions {
  isPython: boolean;
  isRust: boolean;
  isJSOrTS: boolean;
  allowBacktickString: boolean;
  stopOnBalancedLine: boolean;
}

interface ScannedCodeLine {
  clean: string;
  braceDelta: number;
  parenDelta: number;
  bracketDelta: number;
  hasBrace: boolean;
  inBlockComment: boolean;
}

function looksLikeJSRegexPrefix(cleanPrefix: string): boolean {
  const trimmed = cleanPrefix.trimEnd();
  if (!trimmed) {
    return true;
  }
  const last = trimmed[trimmed.length - 1];
  if ("=([,:!?&|;{}~+-*%^<>".includes(last)) {
    return true;
  }
  return /(?:^|[^\w$])(?:return|throw|case|in|of|typeof|void|delete|await|yield)$/.test(
    trimmed,
  );
}

function scanCodeLine(
  line: string,
  opts: CodeScanOptions,
  initialInBlockComment: boolean,
): ScannedCodeLine {
  let clean = "";
  let braceDelta = 0;
  let parenDelta = 0;
  let bracketDelta = 0;
  let hasBrace = false;
  let inBlockComment = opts.isPython ? false : initialInBlockComment;
  let quote: "" | '"' | "'" | "`" = "";
  let inRegex = false;
  let inRegexClass = false;

  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    const next = line[i + 1] ?? "";

    if (!opts.isPython && inBlockComment) {
      if (ch === "*" && next === "/") {
        inBlockComment = false;
        clean += "  ";
        i += 1;
      } else {
        clean += " ";
      }
      continue;
    }

    if (quote) {
      clean += ch;
      const allowEscape = quote !== "`" || opts.isJSOrTS;
      if (allowEscape && ch === "\\" && i + 1 < line.length) {
        clean += line[i + 1];
        i += 1;
        continue;
      }
      if (ch === quote) {
        quote = "";
      }
      continue;
    }

    if (inRegex) {
      clean += ch;
      if (ch === "\\" && i + 1 < line.length) {
        clean += line[i + 1];
        i += 1;
        continue;
      }
      if (ch === "[") {
        inRegexClass = true;
      } else if (ch === "]" && inRegexClass) {
        inRegexClass = false;
      } else if (ch === "/" && !inRegexClass) {
        inRegex = false;
      }
      continue;
    }

    if (opts.isPython) {
      if (ch === "#") {
        break;
      }
    } else {
      if (ch === "/" && next === "/") {
        break;
      }
      if (ch === "/" && next === "*") {
        inBlockComment = true;
        clean += "  ";
        i += 1;
        continue;
      }
      if (opts.isJSOrTS && ch === "/" && looksLikeJSRegexPrefix(clean)) {
        inRegex = true;
        clean += ch;
        continue;
      }
    }

    if (ch === '"') {
      quote = '"';
      clean += ch;
      continue;
    }
    if (ch === "'") {
      if (opts.isRust) {
        const rustChar =
          /^'(?:\\[nrt0\\'"]|\\x[0-9a-fA-F]{2}|\\u\{[0-9a-fA-F]{1,6}\}|[^'\\])'/.exec(
            line.slice(i),
          );
        if (rustChar) {
          clean += rustChar[0];
          i += rustChar[0].length - 1;
          continue;
        }
        clean += ch;
        continue;
      }
      quote = "'";
      clean += ch;
      continue;
    }
    if (ch === "`" && opts.allowBacktickString) {
      quote = "`";
      clean += ch;
      continue;
    }

    clean += ch;
    if (ch === "{") {
      braceDelta += 1;
      hasBrace = true;
    } else if (ch === "}") {
      braceDelta -= 1;
    } else if (ch === "(") {
      parenDelta += 1;
    } else if (ch === ")") {
      parenDelta -= 1;
    } else if (ch === "[") {
      bracketDelta += 1;
    } else if (ch === "]") {
      bracketDelta -= 1;
    }
  }

  return {
    clean,
    braceDelta,
    parenDelta,
    bracketDelta,
    hasBrace,
    inBlockComment,
  };
}

function endsWithContinuation(trimmedClean: string): boolean {
  if (!trimmedClean) {
    return false;
  }
  if (trimmedClean.endsWith("=>")) {
    return true;
  }
  const last = trimmedClean[trimmedClean.length - 1];
  return (
    last === "(" ||
    last === "[" ||
    last === "=" ||
    last === "," ||
    last === "|" ||
    last === "&" ||
    last === "+" ||
    last === ":" ||
    last === "?" ||
    last === "." ||
    last === "<"
  );
}

function parseRustImplTarget(cleanLine: string): string | null {
  const startMatch = /^\s*impl\b/.exec(cleanLine);
  if (!startMatch) {
    return null;
  }
  const braceIdx = cleanLine.indexOf("{");
  if (braceIdx < 0) {
    return null;
  }
  let pos = startMatch[0].length;
  const header = cleanLine.slice(0, braceIdx);

  while (pos < header.length && /\s/.test(header[pos])) {
    pos += 1;
  }
  if (header[pos] === "<") {
    let angle = 0;
    while (pos < header.length) {
      if (header[pos] === "<") {
        angle += 1;
      } else if (header[pos] === ">") {
        angle -= 1;
        if (angle === 0) {
          pos += 1;
          break;
        }
      }
      pos += 1;
    }
  }

  let angle = 0;
  let paren = 0;
  let targetStart = pos;
  for (let i = pos; i + 4 <= header.length; i += 1) {
    const ch = header[i];
    if (ch === "<") {
      angle += 1;
    } else if (ch === ">" && angle > 0) {
      angle -= 1;
    } else if (ch === "(") {
      paren += 1;
    } else if (ch === ")" && paren > 0) {
      paren -= 1;
    } else if (
      angle === 0 &&
      paren === 0 &&
      (i === pos || /[\s>]/.test(header[i - 1])) &&
      /^for\s/.test(header.slice(i))
    ) {
      targetStart = i + 4;
      break;
    }
  }

  const targetSlice = header.slice(targetStart).trim();
  const pathMatch = /^([A-Za-z_][A-Za-z0-9_:]*)/.exec(targetSlice);
  if (!pathMatch) {
    return null;
  }
  const fullPath = pathMatch[1];
  const scopeIdx = fullPath.lastIndexOf("::");
  return scopeIdx >= 0 ? fullPath.slice(scopeIdx + 2) : fullPath;
}

function extractDeclSnippet(
  lines: string[],
  startIdx: number,
  opts: CodeScanOptions,
): { endLine: number; snippet: string } {
  if (lines.length === 0 || startIdx < 0 || startIdx >= lines.length) {
    return { endLine: startIdx + 1, snippet: "" };
  }
  const maxIdx = Math.min(lines.length - 1, startIdx + MAX_DECL_SNIPPET_LINES - 1);

  if (opts.isPython) {
    const baseIndent = lines[startIdx].search(/\S/);
    let endIdx = startIdx;
    for (let i = startIdx + 1; i <= maxIdx; i += 1) {
      const trimmed = lines[i].trim();
      if (!trimmed) {
        endIdx = i;
        continue;
      }
      const indent = lines[i].search(/\S/);
      if (indent <= baseIndent) {
        break;
      }
      endIdx = i;
    }
    return {
      endLine: endIdx + 1,
      snippet: lines.slice(startIdx, endIdx + 1).join("\n"),
    };
  }

  let braceDepth = 0;
  let parenDepth = 0;
  let bracketDepth = 0;
  let seenOpenBrace = false;
  let inBlockComment = false;
  let endIdx = startIdx;

  for (let i = startIdx; i <= maxIdx; i += 1) {
    endIdx = i;
    const scanned = scanCodeLine(lines[i], opts, inBlockComment);
    inBlockComment = scanned.inBlockComment;
    const trimmed = scanned.clean.trim();

    if (!seenOpenBrace && trimmed.startsWith("#define") && !trimmed.endsWith("\\")) {
      break;
    }
    if (scanned.hasBrace) {
      seenOpenBrace = true;
    }
    braceDepth += scanned.braceDelta;
    parenDepth = Math.max(0, parenDepth + scanned.parenDelta);
    bracketDepth = Math.max(0, bracketDepth + scanned.bracketDelta);

    if (seenOpenBrace && braceDepth <= 0) {
      break;
    }
    if (!seenOpenBrace && trimmed.endsWith(";")) {
      break;
    }
    if (
      opts.stopOnBalancedLine &&
      !seenOpenBrace &&
      parenDepth === 0 &&
      bracketDepth === 0 &&
      !inBlockComment &&
      trimmed !== "" &&
      !endsWithContinuation(trimmed)
    ) {
      break;
    }
  }

  return {
    endLine: endIdx + 1,
    snippet: lines.slice(startIdx, endIdx + 1).join("\n"),
  };
}

export function buildCrossFileSymbolIndex(
  files: ReviewFile[],
): Map<string, SymbolDeclaration[]> {
  const index = new Map<string, SymbolDeclaration[]>();

  const addDecl = (decl: SymbolDeclaration) => {
    const bareList = index.get(decl.symbol) ?? [];
    bareList.push(decl);
    index.set(decl.symbol, bareList);
    if (decl.qualified && decl.qualified !== decl.symbol) {
      const qualList = index.get(decl.qualified) ?? [];
      qualList.push(decl);
      index.set(decl.qualified, qualList);
    }
  };

  for (const file of files) {
    const content = getReadableContent(file);
    if (!content) {
      continue;
    }
    const lines = splitContentLines(content);
    if (lines.length === 0) {
      continue;
    }
    const dotIdx = file.path.lastIndexOf(".");
    const ext = dotIdx >= 0 ? file.path.slice(dotIdx + 1).toLowerCase() : "";
    const isRust = ext === "rs";
    const isGo = ext === "go";
    const isTS =
      ext === "ts" ||
      ext === "tsx" ||
      ext === "js" ||
      ext === "jsx" ||
      ext === "mts" ||
      ext === "cts" ||
      ext === "mjs" ||
      ext === "cjs";
    const isPy = ext === "py";
    const isC =
      ext === "c" ||
      ext === "h" ||
      ext === "cc" ||
      ext === "cpp" ||
      ext === "cxx" ||
      ext === "hpp" ||
      ext === "hh";
    const isHeader = ext === "h" || ext === "hpp" || ext === "hh";

    if (!isRust && !isGo && !isTS && !isPy && !isC) {
      continue;
    }

    const scanOpts: CodeScanOptions = {
      isPython: isPy,
      isRust,
      isJSOrTS: isTS,
      allowBacktickString: isGo || isTS,
      stopOnBalancedLine: isGo || isTS,
    };

    const recordDecl = (
      symbol: string,
      lineIdx: number,
      extra?: { qualified?: string; isHeaderDecl?: boolean },
    ) => {
      const { endLine, snippet } = extractDeclSnippet(lines, lineIdx, scanOpts);
      addDecl({
        symbol,
        qualified: extra?.qualified,
        filePath: file.path,
        line: lineIdx + 1,
        endLine,
        snippet,
        isHeaderDecl: extra?.isHeaderDecl,
      });
    };

    let braceDepth = 0;
    let rustImplType: string | null = null;
    let rustImplDepth = 0;
    let inBlockComment = false;
    let prevCleanTrimmed = "";

    for (let i = 0; i < lines.length; i += 1) {
      const rawLine = lines[i];
      const scanned = scanCodeLine(rawLine, scanOpts, inBlockComment);
      inBlockComment = scanned.inBlockComment;
      const cleanLine = scanned.clean;
      const trimmedClean = cleanLine.trim();

      if (!trimmedClean) {
        if (!isPy) {
          braceDepth = Math.max(0, braceDepth + scanned.braceDelta);
          if (rustImplType && braceDepth < rustImplDepth) {
            rustImplType = null;
            rustImplDepth = 0;
          }
        }
        prevCleanTrimmed = "";
        continue;
      }

      if (isRust) {
        if (scanned.hasBrace) {
          const target = parseRustImplTarget(cleanLine);
          if (target) {
            rustImplType = target;
            rustImplDepth = braceDepth + 1;
          }
        }

        const fnMatch =
          /^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?(?:extern\s+"[^"]+"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(
            cleanLine,
          );
        if (fnMatch) {
          recordDecl(fnMatch[1], i, {
            qualified: rustImplType ? `${rustImplType}::${fnMatch[1]}` : undefined,
          });
        } else {
          const itemMatch =
            /^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait|type|const|static)\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(
              cleanLine,
            ) ?? /^\s*(?:pub\s+)?macro_rules!\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(cleanLine);
          if (itemMatch && (!rustImplType || braceDepth === 0)) {
            recordDecl(itemMatch[1], i);
          }
        }
      } else if (isGo) {
        const funcMatch =
          /^\s*func\s+(?:\(\s*[A-Za-z_][A-Za-z0-9_]*\s+\*?([A-Za-z_][A-Za-z0-9_]*)\s*\)\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*[\[({]/.exec(
            cleanLine,
          );
        if (funcMatch) {
          const recv = funcMatch[1];
          const sym = funcMatch[2];
          recordDecl(sym, i, { qualified: recv ? `${recv}.${sym}` : undefined });
        } else if (braceDepth === 0) {
          const typeOrVal =
            /^\s*(?:type|const|var)\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(cleanLine);
          if (typeOrVal) {
            recordDecl(typeOrVal[1], i);
          }
        }
      } else if (isTS) {
        const tsDecl =
          /^\s*(?:export\s+(?:default\s+)?)?(?:async\s+)?(?:function\*?|class|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)\b/.exec(
            cleanLine,
          ) ??
          /^\s*(?:export\s+)?const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::[^=]+)?=/.exec(cleanLine);
        if (tsDecl && braceDepth === 0) {
          recordDecl(tsDecl[1], i);
        }
      } else if (isPy) {
        const pyDecl = /^\s*(?:async\s+)?(?:def|class)\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(
          cleanLine,
        );
        if (pyDecl) {
          recordDecl(pyDecl[1], i);
        }
      } else if (isC && braceDepth === 0) {
        const defineMatch = /^\s*#\s*define\s+([A-Za-z_][A-Za-z0-9_]*)\b/.exec(cleanLine);
        if (defineMatch) {
          recordDecl(defineMatch[1], i, { isHeaderDecl: isHeader });
        } else {
          const typeMatch =
            /^\s*(?:typedef\s+)?(?:struct|enum|class)\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:\{|$)/.exec(
              cleanLine,
            );
          if (typeMatch) {
            recordDecl(typeMatch[1], i, { isHeaderDecl: isHeader });
          } else if (!trimmedClean.startsWith("#") && cleanLine.includes("(")) {
            const cFuncSameLine =
              /^(?:[A-Za-z_*][A-Za-z0-9_*]*\s+)+\*?([A-Za-z_][A-Za-z0-9_]*)\s*\(/.exec(
                cleanLine,
              );
            const cFuncNextLine =
              !cFuncSameLine &&
              i > 0 &&
              prevCleanTrimmed !== "" &&
              /^(?:[A-Za-z_*][A-Za-z0-9_*]*\s+)*[A-Za-z_*][A-Za-z0-9_*]*$/.test(prevCleanTrimmed)
                ? /^\*?([A-Za-z_][A-Za-z0-9_]*)\s*\(/.exec(cleanLine)
                : null;
            const match = cFuncSameLine ?? cFuncNextLine;
            if (match && !C_CONTROL_KEYWORDS.has(match[1])) {
              let kind: "def" | "decl" | null = null;
              let probeBlock = inBlockComment;
              for (let j = i; j <= Math.min(lines.length - 1, i + 4); j += 1) {
                const probeScanned = j === i ? scanned : scanCodeLine(lines[j], scanOpts, probeBlock);
                probeBlock = probeScanned.inBlockComment;
                const bracePos = probeScanned.clean.indexOf("{");
                const semiPos = probeScanned.clean.indexOf(";");
                if (bracePos >= 0 && (semiPos < 0 || bracePos < semiPos)) {
                  kind = "def";
                  break;
                }
                if (semiPos >= 0) {
                  kind = isHeader ? "decl" : null;
                  break;
                }
              }
              if (kind !== null) {
                recordDecl(match[1], cFuncNextLine ? i - 1 : i, {
                  isHeaderDecl: kind === "decl",
                });
              }
            }
          }
        }
      }

      prevCleanTrimmed = trimmedClean;
      if (!isPy) {
        braceDepth = Math.max(0, braceDepth + scanned.braceDelta);
        if (rustImplType && braceDepth < rustImplDepth) {
          rustImplType = null;
          rustImplDepth = 0;
        }
      }
    }
  }

  return index;
}

function resolveReviewFile(rawPath: string, files: ReviewFile[]): ReviewFile | null {
  const clean = rawPath.replace(/^\.\//, "").trim();
  if (!clean) {
    return null;
  }
  const exact = files.find((f) => f.path === clean);
  if (exact) {
    return exact;
  }
  const suffix = `/${clean}`;
  const suffixMatches = files.filter((f) => f.path.endsWith(suffix));
  return suffixMatches.length === 1 ? suffixMatches[0] : null;
}

export function getReadableContent(file: ReviewFile): string {
  if (file.omitted_reason) {
    return "";
  }
  if (file.change_type === "deleted") {
    return file.before_content || file.after_content || "";
  }
  return file.after_content || file.before_content || "";
}

export function splitContentLines(content: string): string[] {
  if (!content) {
    return [];
  }
  const normalized = content.replaceAll("\r\n", "\n");
  const trimmed = normalized.endsWith("\n") ? normalized.slice(0, -1) : normalized;
  return trimmed ? trimmed.split("\n") : [];
}

function sliceLinesWithWindow(
  lines: string[],
  startLine: number,
  endLine: number,
  expandSingleLine: number,
): {
  snippet: string;
  startLine: number;
  endLine: number;
  highlightStart: number;
  highlightEnd: number;
} | null {
  if (lines.length === 0 || startLine < 1 || startLine > lines.length) {
    return null;
  }
  const targetStart = startLine;
  const rawEnd = endLine >= startLine ? endLine : startLine;
  const targetEnd = Math.min(rawEnd, lines.length);

  let viewStart = targetStart;
  let viewEnd = Math.min(lines.length, targetEnd, targetStart + MAX_SNIPPET_LINES - 1);
  if (targetStart === targetEnd && expandSingleLine > 0) {
    viewStart = Math.max(1, targetStart - expandSingleLine);
    viewEnd = Math.min(lines.length, targetEnd + expandSingleLine);
  }

  return {
    snippet: lines.slice(viewStart - 1, viewEnd).join("\n"),
    startLine: viewStart,
    endLine: viewEnd,
    highlightStart: targetStart,
    highlightEnd: targetEnd,
  };
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function findSymbolLine(lines: string[], symbol: string): number {
  const cleanSym = symbol.replace(/\(\)$/, "").trim();
  const tail = cleanSym.includes("::")
    ? cleanSym.slice(cleanSym.lastIndexOf("::") + 2)
    : cleanSym.includes(".")
      ? cleanSym.slice(cleanSym.lastIndexOf(".") + 1)
      : cleanSym;
  if (!tail || tail.length < 2) {
    return 0;
  }

  const escaped = escapeRegExp(tail);
  const declRe = new RegExp(
    `\\b(?:fn|struct|enum|trait|type|const|static|impl|class|interface|func|def)\\s+${escaped}\\b`,
  );
  for (let i = 0; i < lines.length; i += 1) {
    if (declRe.test(lines[i])) {
      return i + 1;
    }
  }
  const wordRe = new RegExp(`\\b${escaped}\\b`);
  for (let i = 0; i < lines.length; i += 1) {
    if (wordRe.test(lines[i])) {
      return i + 1;
    }
  }
  return 0;
}

function rangesOverlap(aStart: number, aEnd: number, bStart: number, bEnd: number): boolean {
  if (aStart <= 0 || bStart <= 0) {
    return false;
  }
  const ae = aEnd >= aStart ? aEnd : aStart;
  const be = bEnd >= bStart ? bEnd : bStart;
  return aStart <= be && bStart <= ae;
}

export interface ExtractInlineCodeRefsOptions {
  currentFilePath?: string;
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  maxAutoCrossFileRefs?: number;
}

function collectCandidateCodeTokens(prose: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];

  const pushCandidate = (raw: string) => {
    const clean = raw.replace(/\(\)$/, "").trim();
    if (!clean || clean.length < 3 || seen.has(clean)) {
      return;
    }
    if (!/^[A-Za-z_][A-Za-z0-9_.:]*$/.test(clean)) {
      return;
    }
    if (clean.includes(".") && hasFileExtension(clean)) {
      return;
    }
    seen.add(clean);
    out.push(clean);
  };

  const backtickRe = /`([^`]+)`/g;
  let lastIndex = 0;
  for (const match of prose.matchAll(backtickRe)) {
    const idx = match.index ?? 0;
    if (idx > lastIndex) {
      for (const seg of splitAutoCodeTokens(prose.slice(lastIndex, idx))) {
        if (seg.code) {
          pushCandidate(seg.text);
        }
      }
    }
    const inner = match[1].trim();
    if (!inner.includes(" ")) {
      pushCandidate(inner);
    }
    lastIndex = idx + match[0].length;
  }
  if (lastIndex < prose.length) {
    for (const seg of splitAutoCodeTokens(prose.slice(lastIndex))) {
      if (seg.code) {
        pushCandidate(seg.text);
      }
    }
  }

  return out;
}

function matchesQualifier(decl: SymbolDeclaration, qualifier: string): boolean {
  if (!decl.qualified) {
    return true;
  }
  const scopeIdx = decl.qualified.indexOf("::");
  const dotIdx = decl.qualified.indexOf(".");
  const owner =
    scopeIdx >= 0
      ? decl.qualified.slice(0, scopeIdx)
      : dotIdx >= 0
        ? decl.qualified.slice(0, dotIdx)
        : decl.qualified;
  return owner.toLowerCase() === qualifier.toLowerCase();
}

function pickCrossFileDeclaration(
  token: string,
  symbolIndex: Map<string, SymbolDeclaration[]>,
  currentFilePath?: string,
): SymbolDeclaration | null {
  const resolveList = (key: string, allowGeneric: boolean): SymbolDeclaration | null => {
    if (!allowGeneric && GENERIC_BARE_SYMBOLS.has(key)) {
      return null;
    }
    const entries = symbolIndex.get(key);
    if (!entries || entries.length === 0) {
      return null;
    }
    if (currentFilePath && entries.some((e) => e.filePath === currentFilePath)) {
      return null;
    }
    const other = currentFilePath
      ? entries.filter((e) => e.filePath !== currentFilePath)
      : entries;
    if (other.length === 0) {
      return null;
    }
    const preferred = other.some((e) => !e.isHeaderDecl)
      ? other.filter((e) => !e.isHeaderDecl)
      : other;
    if (preferred.length !== 1) {
      return null;
    }
    return preferred[0];
  };

  const exact = resolveList(token, token.includes("::") || token.includes("."));
  if (exact) {
    return exact;
  }
  if (token.includes("::")) {
    const parts = token.split("::").filter(Boolean);
    if (parts.length >= 2) {
      const qualifier = parts[parts.length - 2];
      const member = parts[parts.length - 1];
      const byMember = resolveList(member, false);
      if (byMember && matchesQualifier(byMember, qualifier)) {
        return byMember;
      }
      return resolveList(qualifier, false);
    }
  } else if (token.includes(".")) {
    const dotIdx = token.lastIndexOf(".");
    const prefix = token.slice(0, dotIdx);
    const lastSegIdx = prefix.lastIndexOf(".");
    const qualifier = lastSegIdx >= 0 ? prefix.slice(lastSegIdx + 1) : prefix;
    const member = token.slice(dotIdx + 1);
    const byMember = resolveList(member, false);
    if (byMember && matchesQualifier(byMember, qualifier)) {
      return byMember;
    }
  }
  return null;
}

export function normalizeCodeReferenceSnippet(raw: string): string {
  const normalized = raw.replaceAll("\r\n", "\n").replaceAll("\r", "\n");
  if (
    normalized.includes("\n") ||
    (!normalized.includes("\\n") && !normalized.includes("\\t") && !normalized.includes("\\r"))
  ) {
    return normalized.trimEnd();
  }

  let out = "";
  let inDoubleQuote = false;
  let inBacktick = false;
  let inLineComment = false;
  let outerNewlines = 0;
  let outerTabs = 0;

  for (let i = 0; i < normalized.length; ) {
    const ch = normalized[i];
    const next = normalized[i + 1] ?? "";

    if (inDoubleQuote) {
      if (ch === "\\" && i + 1 < normalized.length) {
        out += ch + next;
        i += 2;
        continue;
      }
      out += ch;
      if (ch === '"') {
        inDoubleQuote = false;
      }
      i += 1;
      continue;
    }

    if (inBacktick) {
      out += ch;
      if (ch === "`") {
        inBacktick = false;
      }
      i += 1;
      continue;
    }

    if (ch === "\\") {
      if (normalized.startsWith("\\r\\n", i)) {
        out += "\n";
        outerNewlines += 1;
        inLineComment = false;
        i += 4;
        continue;
      }
      if (next === "n" || next === "r") {
        out += "\n";
        outerNewlines += 1;
        inLineComment = false;
        i += 2;
        continue;
      }
      if (next === "t") {
        out += "\t";
        outerTabs += 1;
        i += 2;
        continue;
      }
      out += ch;
      i += 1;
      continue;
    }

    if (!inLineComment) {
      if (ch === "/" && next === "/") {
        inLineComment = true;
        out += "//";
        i += 2;
        continue;
      }
      // Preserve single-character literals like '\n' or '"' without treating comment apostrophes as delimiters.
      if (ch === "'") {
        if (i + 2 < normalized.length && next !== "'" && next !== "\\" && normalized[i + 2] === "'") {
          out += normalized.slice(i, i + 3);
          i += 3;
          continue;
        }
        if (i + 3 < normalized.length && next === "\\" && normalized[i + 3] === "'") {
          out += normalized.slice(i, i + 4);
          i += 4;
          continue;
        }
      }
      if (ch === '"') {
        inDoubleQuote = true;
      } else if (ch === "`") {
        inBacktick = true;
      }
    }

    out += ch;
    i += 1;
  }

  const leadingTab = /^ *\\t/.test(normalized);
  if (outerNewlines > 0 || (leadingTab && outerTabs > 0)) {
    return out.trimEnd();
  }
  return normalized.trimEnd();
}

const CHAR_BACKSLASH = 92;
const CHAR_UNDERSCORE = 95;
const CHAR_COLON = 58;
const CHAR_SLASH = 47;

function isASCIIUpper(code: number): boolean {
  return code >= 65 && code <= 90;
}

function isASCIILower(code: number): boolean {
  return code >= 97 && code <= 122;
}

function isASCIIDigit(code: number): boolean {
  return code >= 48 && code <= 57;
}

function isASCIIWord(code: number): boolean {
  return isASCIIUpper(code) || isASCIILower(code) || isASCIIDigit(code) || code === CHAR_UNDERSCORE;
}

function hasASCIILower(s: string): boolean {
  for (let i = 0; i < s.length; i += 1) {
    if (isASCIILower(s.charCodeAt(i))) {
      return true;
    }
  }
  return false;
}

function isDisallowedNamespaceLeftChar(code: number): boolean {
  return (
    isASCIIWord(code) ||
    code === CHAR_COLON ||
    code === CHAR_BACKSLASH ||
    code === CHAR_SLASH
  );
}

function readASCIIIdent(s: string, pos: number): { ident: string; nextPos: number } | null {
  if (pos >= s.length) {
    return null;
  }
  const first = s.charCodeAt(pos);
  if (!isASCIIUpper(first) && !isASCIILower(first) && first !== CHAR_UNDERSCORE) {
    return null;
  }
  let end = pos + 1;
  while (end < s.length && isASCIIWord(s.charCodeAt(end))) {
    end += 1;
  }
  return { ident: s.slice(pos, end), nextPos: end };
}

function findClosingQuote(s: string, openPos: number, quote: string): number {
  for (let i = openPos + 1; i < s.length; ) {
    const ch = s[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === quote) {
      return i;
    }
    i += 1;
  }
  return -1;
}

function isPossessiveApostrophe(s: string, pos: number): boolean {
  if (pos > 0 && isASCIIWord(s.charCodeAt(pos - 1))) {
    return true;
  }
  const next = s[pos + 1];
  if (next === "s" || next === "S") {
    return pos + 2 === s.length || !isASCIIWord(s.charCodeAt(pos + 2));
  }
  return false;
}

function classifyNamespaceSegment(
  ident: string,
  priorCount: number,
): { accepted: boolean; terminal: boolean } {
  const firstCode = ident.charCodeAt(0);
  if (isASCIIUpper(firstCode) && ident.length >= 2) {
    return { accepted: true, terminal: false };
  }
  if (
    (isASCIILower(firstCode) || firstCode === CHAR_UNDERSCORE) &&
    ident.length >= 3 &&
    ident.includes("_")
  ) {
    return { accepted: true, terminal: true };
  }
  if (priorCount >= 2 && isASCIILower(firstCode) && ident.length >= 2) {
    return { accepted: true, terminal: true };
  }
  return { accepted: false, terminal: false };
}

function parseEscapedNamespaceToken(
  seg: string,
  start: number,
): { replacement: string; nextPos: number } | null {
  let pos = start;
  while (pos < seg.length && seg.charCodeAt(pos) === CHAR_BACKSLASH) {
    pos += 1;
  }
  const leadCount = pos - start;

  const first = readASCIIIdent(seg, pos);
  if (!first || !isASCIIUpper(first.ident.charCodeAt(0)) || first.ident.length < 2) {
    return null;
  }
  pos = first.nextPos;
  const segments = [first.ident];
  let hasDoubleInternal = false;

  while (pos < seg.length && seg.charCodeAt(pos) === CHAR_BACKSLASH) {
    const sepStart = pos;
    while (pos < seg.length && seg.charCodeAt(pos) === CHAR_BACKSLASH) {
      pos += 1;
    }
    const sepCount = pos - sepStart;
    const nextIdent = readASCIIIdent(seg, pos);
    if (!nextIdent) {
      pos = sepStart;
      break;
    }
    const { accepted, terminal } = classifyNamespaceSegment(nextIdent.ident, segments.length);
    if (!accepted) {
      pos = sepStart;
      break;
    }
    pos = nextIdent.nextPos;
    segments.push(nextIdent.ident);
    if (sepCount >= 2) {
      hasDoubleInternal = true;
    }
    if (terminal) {
      break;
    }
  }

  if (pos < seg.length && seg.charCodeAt(pos) === CHAR_BACKSLASH) {
    return null;
  }
  if (segments.length >= 2 && !hasDoubleInternal) {
    return null;
  }
  if (segments.length === 1 && (leadCount < 2 || !hasASCIILower(segments[0]))) {
    return null;
  }

  const prefix = leadCount > 0 ? "\\" : "";
  return { replacement: prefix + segments.join("\\"), nextPos: pos };
}

function normalizeEscapedNamespacesSegment(seg: string, inCodeSpan: boolean): string {
  if (!seg.includes("\\\\")) {
    return seg;
  }
  let out = "";

  for (let i = 0; i < seg.length; ) {
    const ch = seg[i];
    if (ch === '"' || (ch === "'" && (inCodeSpan || !isPossessiveApostrophe(seg, i)))) {
      const end = findClosingQuote(seg, i, ch);
      if (end >= 0) {
        out += seg.slice(i, end + 1);
        i = end + 1;
        continue;
      }
    }
    const code = seg.charCodeAt(i);
    if (
      (code === CHAR_BACKSLASH || isASCIIUpper(code)) &&
      (i === 0 || !isDisallowedNamespaceLeftChar(seg.charCodeAt(i - 1)))
    ) {
      const parsed = parseEscapedNamespaceToken(seg, i);
      if (parsed) {
        out += parsed.replacement;
        i = parsed.nextPos;
        continue;
      }
    }
    out += ch;
    i += 1;
  }

  return out;
}

function findClosingBacktickRun(line: string, start: number, tickLen: number): number {
  for (let i = start; i < line.length; ) {
    if (line[i] !== "`") {
      i += 1;
      continue;
    }
    let runEnd = i + 1;
    while (runEnd < line.length && line[runEnd] === "`") {
      runEnd += 1;
    }
    if (runEnd - i === tickLen) {
      return i;
    }
    i = runEnd;
  }
  return -1;
}

function normalizeEscapedNamespacesLine(line: string): string {
  if (!line.includes("\\\\")) {
    return line;
  }
  let out = "";

  for (let i = 0; i < line.length; ) {
    if (line[i] !== "`") {
      const nextTick = line.indexOf("`", i);
      if (nextTick < 0) {
        out += normalizeEscapedNamespacesSegment(line.slice(i), false);
        break;
      }
      out += normalizeEscapedNamespacesSegment(line.slice(i, nextTick), false);
      i = nextTick;
      continue;
    }

    let runEnd = i + 1;
    while (runEnd < line.length && line[runEnd] === "`") {
      runEnd += 1;
    }
    const tickLen = runEnd - i;
    const closeIdx = findClosingBacktickRun(line, runEnd, tickLen);
    if (closeIdx < 0) {
      out += line.slice(i, runEnd);
      i = runEnd;
      continue;
    }
    out += line.slice(i, runEnd);
    out += normalizeEscapedNamespacesSegment(line.slice(runEnd, closeIdx), true);
    out += line.slice(closeIdx, closeIdx + tickLen);
    i = closeIdx + tickLen;
  }

  return out;
}

/** Collapses repeated backslashes produced when JSON callers over-escape PHP-style namespaces outside fenced blocks and quotes. */
export function normalizeEscapedNamespaces(raw: string): string {
  if (!raw.includes("\\\\")) {
    return raw;
  }
  let out = "";
  let inFence = false;

  for (let pos = 0; pos < raw.length; ) {
    const nl = raw.indexOf("\n", pos);
    const lineEnd = nl < 0 ? raw.length : nl + 1;

    let line = raw.slice(pos, lineEnd);
    let eol = "";
    if (line.endsWith("\r\n")) {
      line = line.slice(0, -2);
      eol = "\r\n";
    } else if (line.endsWith("\n")) {
      line = line.slice(0, -1);
      eol = "\n";
    }

    if (line.replace(/^[ \t]+/, "").startsWith("```")) {
      inFence = !inFence;
    } else if (!inFence) {
      line = normalizeEscapedNamespacesLine(line);
    }
    out += line + eol;
    pos = lineEnd;
  }

  return out;
}

export function extractInlineCodeRefs(
  body: string,
  files: ReviewFile[],
  explicitRefs?: ReviewCodeReference[],
  options?: ExtractInlineCodeRefsOptions,
): ResolvedCodeReference[] {
  const results: ResolvedCodeReference[] = [];
  const seenKeys = new Set<string>();

  const pushRef = (ref: ResolvedCodeReference) => {
    const dedupeKey = `${ref.filePath}:${ref.startLine}:${ref.endLine}:${ref.symbol ?? ""}`;
    if (seenKeys.has(dedupeKey)) {
      return;
    }
    seenKeys.add(dedupeKey);
    results.push(ref);
  };

  if (explicitRefs) {
    for (let i = 0; i < explicitRefs.length; i += 1) {
      const ref = explicitRefs[i];
      const snippet = normalizeCodeReferenceSnippet(ref.snippet);
      if (!snippet.trim()) {
        continue;
      }
      const startLine = ref.start_line && ref.start_line > 0 ? ref.start_line : 0;
      const endLine =
        ref.end_line && ref.end_line >= startLine ? ref.end_line : startLine;
      const matched = resolveReviewFile(ref.file_path, files);
      const canonicalPath = matched ? matched.path : ref.file_path;
      pushRef({
        key: `explicit-${i}-${canonicalPath}-${startLine}-${endLine}`,
        filePath: canonicalPath,
        symbol: ref.symbol,
        startLine,
        endLine,
        snippet,
        inReview: matched !== null,
      });
    }
  }

  // Strip fenced blocks so multi-line snippets pasted inside prose do not spawn duplicate chips.
  const prose = body.replace(/```[\s\S]*?```/g, " ");
  const normalizeSymbol = (sym?: string) => (sym ? sym.replace(/\(\)$/, "").trim() : "");
  const hasExplicitOrSeen = (
    filePath: string,
    start: number,
    end: number,
    ...candidateSymbols: Array<string | undefined>
  ) =>
    results.some((existing) => {
      if (existing.filePath !== filePath) {
        return false;
      }
      if (
        rangesOverlap(
          existing.highlightStart ?? existing.startLine,
          existing.highlightEnd ?? existing.endLine,
          start,
          end,
        )
      ) {
        return true;
      }
      const existingSym = normalizeSymbol(existing.symbol);
      if (!existingSym) {
        return false;
      }
      return candidateSymbols.some((cand) => {
        const cleanCand = normalizeSymbol(cand);
        return cleanCand !== "" && cleanCand === existingSym;
      });
    });

  // Match path:line, path:start-end, and trailing comma ranges like spawn.rs:55-58, 77.
  const pathRangeRe =
    /(?:^|[^\w/:-])`?([A-Za-z0-9_./-]+\.[A-Za-z0-9]{1,12}):(\d+)(?:-(\d+))?((?:\s*,\s*\d+(?:-\d+)?)*)`?/g;
  for (const match of prose.matchAll(pathRangeRe)) {
    const rawPath = match[1];
    const file = resolveReviewFile(rawPath, files);
    if (!file) {
      continue;
    }
    const lines = splitContentLines(getReadableContent(file));
    if (lines.length === 0) {
      continue;
    }

    const ranges: Array<[number, number]> = [];
    const firstStart = Number(match[2]);
    const firstEnd = match[3] ? Number(match[3]) : firstStart;
    ranges.push([firstStart, firstEnd]);

    if (match[4]) {
      for (const extra of match[4].matchAll(/(\d+)(?:-(\d+))?/g)) {
        const s = Number(extra[1]);
        const e = extra[2] ? Number(extra[2]) : s;
        ranges.push([s, e]);
      }
    }

    for (const [s, e] of ranges) {
      if (hasExplicitOrSeen(file.path, s, e)) {
        continue;
      }
      const sliced = sliceLinesWithWindow(lines, s, e, SINGLE_LINE_CONTEXT);
      if (!sliced) {
        continue;
      }
      pushRef({
        key: `line-${file.path}-${s}-${e}`,
        filePath: file.path,
        startLine: sliced.startLine,
        endLine: sliced.endLine,
        snippet: sliced.snippet,
        highlightStart: sliced.highlightStart,
        highlightEnd: sliced.highlightEnd,
        inReview: true,
      });
    }
  }

  // Match `Symbol` / Symbol (path) or Symbol in path when no line range is attached.
  const symbolPathPatterns = [
    /(`?)([A-Za-z_][A-Za-z0-9_.:]*(?:\(\))?)\1\s*\(\s*`?([A-Za-z0-9_./-]+\.[A-Za-z0-9]{1,12})`?(?::\d+(?:-\d+)?)?\s*\)/g,
    /(`?)([A-Za-z_][A-Za-z0-9_.:]*(?:\(\))?)\1\s+in\s+`?([A-Za-z0-9_./-]+\.[A-Za-z0-9]{1,12})`?(?![\w./:-]*:\d)/g,
  ];
  const looksLikeCodeSymbol = (sym: string, quoted: boolean): boolean =>
    quoted || sym.endsWith("()") || /[_.:]/.test(sym) || /[a-z][A-Z]|[A-Z]{2}/.test(sym);

  for (const pattern of symbolPathPatterns) {
    for (const match of prose.matchAll(pattern)) {
      const quoted = match[1] === "`";
      const symbol = match[2];
      const rawPath = match[3];
      if (!looksLikeCodeSymbol(symbol, quoted)) {
        continue;
      }
      const file = resolveReviewFile(rawPath, files);
      if (!file) {
        continue;
      }
      const lines = splitContentLines(getReadableContent(file));
      if (lines.length === 0) {
        continue;
      }
      const symLine = findSymbolLine(lines, symbol);
      if (symLine <= 0) {
        continue;
      }
      if (hasExplicitOrSeen(file.path, symLine, symLine, symbol)) {
        continue;
      }
      const viewStart = Math.max(1, symLine - 1);
      const viewEnd = Math.min(lines.length, symLine + SYMBOL_CONTEXT_LINES);
      pushRef({
        key: `sym-${file.path}-${symbol}-${symLine}`,
        filePath: file.path,
        symbol,
        startLine: viewStart,
        endLine: viewEnd,
        snippet: lines.slice(viewStart - 1, viewEnd).join("\n"),
        highlightStart: symLine,
        highlightEnd: symLine,
        inReview: true,
      });
    }
  }

  if (options?.symbolIndex && options.symbolIndex.size > 0) {
    const maxAuto = options.maxAutoCrossFileRefs ?? MAX_AUTO_CROSS_FILE_REFS;
    let crossFileCount = 0;
    for (const token of collectCandidateCodeTokens(prose)) {
      if (crossFileCount >= maxAuto) {
        break;
      }
      const decl = pickCrossFileDeclaration(
        token,
        options.symbolIndex,
        options.currentFilePath,
      );
      if (!decl || !decl.snippet) {
        continue;
      }
      if (hasExplicitOrSeen(decl.filePath, decl.line, decl.endLine, decl.qualified, decl.symbol)) {
        continue;
      }
      crossFileCount += 1;
      pushRef({
        key: `xsym-${decl.filePath}-${decl.line}-${decl.symbol}`,
        filePath: decl.filePath,
        symbol: decl.qualified ?? decl.symbol,
        startLine: decl.line,
        endLine: decl.endLine,
        snippet: decl.snippet,
        highlightStart: decl.line,
        highlightEnd: decl.line,
        inReview: true,
      });
    }
  }

  return results;
}

/** Updates or removes a review row after a status change based on the active list status filter. */
export function applyReviewListStatusUpdate(
  reviews: ReviewSummaryResponse[],
  updated: Pick<Review, "id" | "status" | "updated_at">,
  statusFilter: string,
): ReviewSummaryResponse[] {
  const matchesFilter =
    statusFilter === "all" ||
    (statusFilter === "" ? updated.status !== "archived" : updated.status === statusFilter);

  if (!matchesFilter) {
    return reviews.filter((r) => r.id !== updated.id);
  }
  return reviews.map((r) =>
    r.id === updated.id ? { ...r, status: updated.status, updated_at: updated.updated_at } : r,
  );
}

/** Returns true when a comment thread card should start folded based on root status. */
export function shouldFoldThreadByDefault(status: string): boolean {
  return status === "resolved";
}

/** Formats a compact reply count label for thread headers. */
export function formatThreadReplyCount(replyCount: number): string {
  if (replyCount <= 0) {
    return "";
  }
  return replyCount === 1 ? "1 reply" : `${replyCount} replies`;
}

/** Returns true when a non-empty comment section contains only resolved threads. */
export function shouldFoldCommentSectionByDefault(
  threads: Pick<ReviewCommentThread, "root">[],
): boolean {
  return threads.length > 0 && threads.every((t) => t.root.status === "resolved");
}

/** Returns true only when the review is not approved or archived and the displayed revision is the ready latest revision. */
export function canApproveReviewRevision(
  review: Pick<Review, "status" | "current_revision">,
  revision: Pick<ReviewRevisionInfo, "revision" | "status">,
): boolean {
  return (
    review.status !== "approved" &&
    review.status !== "archived" &&
    revision.status === "ready" &&
    revision.revision === review.current_revision
  );
}

/** Returns true when the review is active and attached to a named branch that can be synced from GitHub. */
export function canSyncReviewBranch(
  review: Pick<Review, "status" | "branch">,
): boolean {
  const branch = review.branch.trim();
  return review.status !== "archived" && branch !== "" && branch !== "HEAD";
}

export interface ReconnectRefreshTracker {
  onOpen: () => boolean;
  onError: () => void;
}

/** Tracks EventSource lifecycle so reconnects trigger an authoritative state refresh while initial open stays quiet. */
export function createReconnectRefreshTracker(): ReconnectRefreshTracker {
  let opened = false;
  let errored = false;
  return {
    onOpen() {
      const shouldRefresh = opened || errored;
      opened = true;
      errored = false;
      return shouldRefresh;
    },
    onError() {
      errored = true;
    },
  };
}

/** Returns the highest ready revision strictly newer than currentRevision, or null if none exists. */
export function findNewerReadyRevision(
  revisions: Pick<ReviewRevisionInfo, "revision" | "status">[],
  currentRevision: number,
): number | null {
  let latest: number | null = null;
  for (const rev of revisions) {
    if (rev.status === "ready" && rev.revision > currentRevision) {
      if (latest === null || rev.revision > latest) {
        latest = rev.revision;
      }
    }
  }
  return latest;
}

export interface LatestRequestToken {
  signal: AbortSignal;
  isCurrent: () => boolean;
}

export interface LatestRequestGuard {
  next: () => LatestRequestToken;
  abort: () => void;
}

/** Tracks in-flight UI list requests so newer filter selections abort and ignore delayed responses. */
export function createLatestRequestGuard(): LatestRequestGuard {
  let seq = 0;
  let controller: AbortController | null = null;
  return {
    next() {
      controller?.abort();
      controller = new AbortController();
      const mySeq = ++seq;
      return {
        signal: controller.signal,
        isCurrent: () => mySeq === seq,
      };
    },
    abort() {
      seq += 1;
      controller?.abort();
      controller = null;
    },
  };
}

export interface FileFolderGroup<T extends { path: string }> {
  folder: string;
  entries: Array<{
    file: T;
    baseName: string;
    orderIndex: number;
  }>;
}

export function groupFilesByFolder<T extends { path: string }>(
  files: T[],
): FileFolderGroup<T>[] {
  const byFolder = new Map<string, FileFolderGroup<T>>();
  const ordered: FileFolderGroup<T>[] = [];

  files.forEach((file, idx) => {
    const slash = file.path.lastIndexOf("/");
    const folder = slash >= 0 ? file.path.slice(0, slash) : "";
    const baseName = slash >= 0 ? file.path.slice(slash + 1) : file.path;
    let group = byFolder.get(folder);
    if (!group) {
      group = { folder, entries: [] };
      byFolder.set(folder, group);
      ordered.push(group);
    }
    group.entries.push({ file, baseName, orderIndex: idx + 1 });
  });

  return ordered;
}
