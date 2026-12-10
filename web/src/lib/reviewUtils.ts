import type {
  FileChangeType,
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
