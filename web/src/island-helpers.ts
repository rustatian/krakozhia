export type DiffSide = "deletions" | "additions";

export interface ReviewFileIndexItem {
  id: number;
  path: string;
  old_path?: string;
  change_type: "added" | "modified" | "deleted" | "renamed" | "context";
  added_lines: number;
  deleted_lines: number;
  omitted_reason?: string;
  viewed: boolean;
  finding_count: number;
  open_comment_count: number;
}

export interface FileTreeFilterResult {
  paths: string[];
  gitStatus: Array<{
    path: string;
    status: "added" | "deleted" | "modified" | "renamed" | "ignored";
  }>;
}

export interface ServerAnnotationDescriptor {
  id: string;
  kind: "finding" | "comment" | "note";
  file_path: string;
  side: "before" | "after" | "general";
  line: number;
  category?: string;
  html: string;
}

export interface DiffAnnotationBucket {
  side: DiffSide;
  lineNumber: number;
  items: ServerAnnotationDescriptor[];
}

export function normalizeReviewSide(side: string | undefined): DiffSide {
  return side === "before" || side === "deletions" ? "deletions" : "additions";
}

export function toServerSide(side: DiffSide | undefined): "before" | "after" {
  return side === "deletions" ? "before" : "after";
}

export function shouldDefaultFocusedMode(fileCount: number): boolean {
  return fileCount > 12;
}

export function buildReviewTreeEntries(
  files: readonly ReviewFileIndexItem[],
  opts: { findingsOnly: boolean; compareMode: boolean },
): FileTreeFilterResult {
  const paths: string[] = [];
  const gitStatus: FileTreeFilterResult["gitStatus"] = [];
  for (const f of files) {
    if (!opts.compareMode && opts.findingsOnly && f.finding_count <= 0) {
      continue;
    }
    paths.push(f.path);
    const status =
      f.change_type === "added"
        ? "added"
        : f.change_type === "deleted"
          ? "deleted"
          : f.change_type === "renamed"
            ? "renamed"
            : f.change_type === "context"
              ? "ignored"
              : "modified";
    gitStatus.push({ path: f.path, status });
  }
  return { paths, gitStatus };
}

export function groupFileAnnotations(
  annotations: readonly ServerAnnotationDescriptor[],
  filePath: string,
  opts?: { plainFileOnly?: boolean; skipRiskOnly?: boolean },
): DiffAnnotationBucket[] {
  const byKey = new Map<string, DiffAnnotationBucket>();
  const ordered: DiffAnnotationBucket[] = [];

  for (const item of annotations) {
    if (item.file_path !== filePath) {
      continue;
    }
    if (opts?.skipRiskOnly && item.kind === "note" && item.category !== "skip_risk") {
      continue;
    }
    const side: DiffSide = opts?.plainFileOnly
      ? "additions"
      : normalizeReviewSide(item.side);
    const lineNumber = item.line > 0 ? item.line : 0;
    const key = `${side}:${lineNumber}`;
    let bucket = byKey.get(key);
    if (!bucket) {
      bucket = { side, lineNumber, items: [] };
      byKey.set(key, bucket);
      ordered.push(bucket);
    }
    bucket.items.push(item);
  }
  return ordered;
}

export function isValidTheme(raw: string | null | undefined): raw is "dark" | "light" {
  return raw === "dark" || raw === "light";
}
