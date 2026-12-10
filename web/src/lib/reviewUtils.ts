import type {
  FileChangeType,
  ReviewCodeReference,
  ReviewCommentThread,
  ReviewFile,
  ReviewWhyNote,
} from "../types";

export interface OrderedFiles {
  changedFiles: ReviewFile[];
  contextFiles: ReviewFile[];
}

export interface WalkthroughItem {
  noteId: number;
  fileId: number | null;
  filePath: string;
  side: ReviewWhyNote["side"];
  startLine: number;
  endLine: number;
  category: string;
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

export function buildWalkthroughItems(
  orderedFiles: ReviewFile[],
  whyNotes: ReviewWhyNote[],
): WalkthroughItem[] {
  const fileIndex = new Map<string, number>();
  const fileIDByPath = new Map<string, number>();
  orderedFiles.forEach((f, idx) => {
    fileIndex.set(f.path, idx);
    fileIDByPath.set(f.path, f.id);
  });

  const sorted = [...whyNotes].sort((a, b) => {
    const idxA = fileIndex.get(a.file_path) ?? Number.MAX_SAFE_INTEGER;
    const idxB = fileIndex.get(b.file_path) ?? Number.MAX_SAFE_INTEGER;
    if (idxA !== idxB) {
      return idxA - idxB;
    }
    if (a.order_index !== b.order_index) {
      return a.order_index - b.order_index;
    }
    if (a.start_line !== b.start_line) {
      return a.start_line - b.start_line;
    }
    return a.id - b.id;
  });

  return sorted.map((note) => ({
    noteId: note.id,
    fileId: fileIDByPath.get(note.file_path) ?? null,
    filePath: note.file_path,
    side: note.side,
    startLine: note.start_line,
    endLine: note.end_line,
    category: note.category ?? "",
  }));
}

export function mapSideToPierre(
  side: "after" | "before",
): "additions" | "deletions" {
  return side === "before" ? "deletions" : "additions";
}

export function mapPierreSideToStore(
  side: "additions" | "deletions",
): "after" | "before" {
  return side === "deletions" ? "before" : "after";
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
    const beforeContent = bf ? (bf.change_type === "deleted" ? "" : bf.after_content) : hf.before_content;
    const afterContent = hf.change_type === "deleted" ? "" : hf.after_content;
    const omittedReason = hf.omitted_reason || bf?.omitted_reason;
    const sameContent = !omittedReason && beforeContent === afterContent && (bf?.change_type === hf.change_type);

    pairs.push({
      path: hf.path,
      oldPath: hf.old_path,
      changeType: bf ? hf.change_type : hf.change_type,
      language: hf.language,
      beforeContent,
      afterContent,
      addedLines: hf.added_lines,
      deletedLines: hf.deleted_lines,
      omittedReason,
      headFile: hf,
      isUnchangedBetweenRevisions: sameContent,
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
    pairs.push({
      path: bf.path,
      oldPath: bf.old_path,
      changeType: revertType,
      language: bf.language,
      beforeContent,
      afterContent,
      addedLines: bf.deleted_lines,
      deletedLines: bf.added_lines,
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

function getReadableContent(file: ReviewFile): string {
  if (file.omitted_reason) {
    return "";
  }
  if (file.change_type === "deleted") {
    return file.before_content || file.after_content || "";
  }
  return file.after_content || file.before_content || "";
}

function splitContentLines(content: string): string[] {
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

export function extractInlineCodeRefs(
  body: string,
  files: ReviewFile[],
  explicitRefs?: ReviewCodeReference[],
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
      const snippet = ref.snippet.replaceAll("\r\n", "\n").trimEnd();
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
  const hasExplicitOrSeenRange = (filePath: string, start: number, end: number) =>
    results.some(
      (existing) =>
        existing.filePath === filePath &&
        rangesOverlap(
          existing.highlightStart ?? existing.startLine,
          existing.highlightEnd ?? existing.endLine,
          start,
          end,
        ),
    );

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
      if (hasExplicitOrSeenRange(file.path, s, e)) {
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
      if (hasExplicitOrSeenRange(file.path, symLine, symLine)) {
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

  return results;
}
