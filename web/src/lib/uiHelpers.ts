import type { AgentPresenceStatus, ReviewAuditStatus } from "../types";
import type {
  KBGlobalInstructions,
  KBSearchHit,
  SaveUIInstructionsResponse,
} from "../uiTypes";

export function isSafeHttpURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

export function slugifyLearningID(title: string): string {
  return title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64)
    .replace(/-+$/g, "");
}

export function canInteractWithFixQueue(
  auditStatus: ReviewAuditStatus | undefined,
  agentStatus: AgentPresenceStatus,
  groupedFindingCount: number,
  agentPresenceKnown = true,
): boolean {
  if (groupedFindingCount <= 0) {
    return false;
  }
  if (auditStatus === "awaiting_human") {
    return true;
  }
  return auditStatus === "awaiting_triage" && agentPresenceKnown && agentStatus === "offline";
}

export function canEditInstructions(
  loading: boolean,
  hasInstructions: boolean,
  hasError: boolean,
): boolean {
  return !loading && !(hasError && !hasInstructions);
}

export function mergeSavedInstructionsRecord(
  saved: SaveUIInstructionsResponse,
  draft: string,
  previous: KBGlobalInstructions | null,
  reloaded: KBGlobalInstructions | null,
): KBGlobalInstructions {
  if (reloaded) {
    return reloaded;
  }
  if (saved.unchanged && previous && previous.revision === saved.revision) {
    return {
      ...previous,
      content_hash: saved.content_hash,
    };
  }
  return {
    revision: saved.revision,
    content_hash: saved.content_hash,
    content_md: draft,
    source_agent: "",
    created_at: "",
  };
}

export type SearchHitTarget =
  | { kind: "internal"; href: string }
  | { kind: "external"; href: string }
  | null;

export function resolveSearchHitTarget(hit: KBSearchHit): SearchHitTarget {
  if (hit.kind === "doc") {
    const docID = (hit.document_id?.trim() || hit.id.replace(/#\d+$/, "")).trim();
    if (!docID) {
      return null;
    }
    return { kind: "internal", href: `/document?id=${encodeURIComponent(docID)}` };
  }
  if (hit.kind === "note") {
    return { kind: "internal", href: `/note?id=${encodeURIComponent(hit.id)}` };
  }
  if (hit.kind === "learning") {
    return { kind: "internal", href: `/learnings?q=${encodeURIComponent(hit.id)}` };
  }
  if (hit.kind === "resource") {
    return { kind: "internal", href: `/resources?q=${encodeURIComponent(hit.title || hit.id)}` };
  }
  if (hit.kind === "github" && hit.url && isSafeHttpURL(hit.url)) {
    return { kind: "external", href: hit.url };
  }
  if (hit.project) {
    return { kind: "internal", href: `/projects/${encodeURIComponent(hit.project)}` };
  }
  return null;
}
