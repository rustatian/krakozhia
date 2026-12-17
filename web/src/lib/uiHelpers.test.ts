import { describe, expect, it } from "vitest";
import type { AgentPresenceStatus, ReviewAuditStatus } from "../types";
import type {
  KBGlobalInstructions,
  KBSearchHit,
  SaveUIInstructionsResponse,
} from "../uiTypes";
import {
  canEditInstructions,
  canInteractWithFixQueue,
  isSafeHttpURL,
  mergeSavedInstructionsRecord,
  resolveSearchHitTarget,
  slugifyLearningID,
} from "./uiHelpers";

describe("isSafeHttpURL", () => {
  it.each([
    { name: "https_url", raw: "https://example.com/docs?a=1", want: true },
    { name: "http_url", raw: "http://localhost:8080/healthz", want: true },
    { name: "javascript_scheme_blocked", raw: "javascript:alert(1)", want: false },
    { name: "data_scheme_blocked", raw: "data:text/html,<script>1</script>", want: false },
    { name: "empty_or_relative", raw: "/relative/path", want: false },
  ])("$name", ({ raw, want }) => {
    expect(isSafeHttpURL(raw)).toBe(want);
  });
});

describe("slugifyLearningID", () => {
  it.each([
    { name: "standard_title", title: "Use Modern Go Guidelines", want: "use-modern-go-guidelines" },
    { name: "strips_punctuation_and_edges", title: "  !!API / CSRF & Auth?? ", want: "api-csrf-auth" },
    { name: "non_ascii_returns_empty_for_explicit_id", title: "Только кириллица!!!", want: "" },
    {
      name: "caps_at_64_chars_without_trailing_dash",
      title: "a".repeat(63) + " extra words",
      want: "a".repeat(63),
    },
  ])("$name", ({ title, want }) => {
    expect(slugifyLearningID(title)).toBe(want);
  });
});

describe("canInteractWithFixQueue", () => {
  it.each<{
    name: string;
    auditStatus: ReviewAuditStatus | undefined;
    agentStatus: AgentPresenceStatus;
    presenceKnown: boolean;
    count: number;
    want: boolean;
  }>([
    { name: "awaiting_human_with_findings", auditStatus: "awaiting_human", agentStatus: "listening", presenceKnown: true, count: 2, want: true },
    { name: "awaiting_human_unknown_presence_still_allowed", auditStatus: "awaiting_human", agentStatus: "offline", presenceKnown: false, count: 2, want: true },
    { name: "awaiting_human_zero_findings", auditStatus: "awaiting_human", agentStatus: "listening", presenceKnown: true, count: 0, want: false },
    { name: "awaiting_triage_online_blocked", auditStatus: "awaiting_triage", agentStatus: "listening", presenceKnown: true, count: 3, want: false },
    { name: "awaiting_triage_replying_blocked", auditStatus: "awaiting_triage", agentStatus: "replying", presenceKnown: true, count: 3, want: false },
    { name: "awaiting_triage_unknown_presence_blocked", auditStatus: "awaiting_triage", agentStatus: "offline", presenceKnown: false, count: 3, want: false },
    { name: "awaiting_triage_confirmed_offline_allowed", auditStatus: "awaiting_triage", agentStatus: "offline", presenceKnown: true, count: 3, want: true },
    { name: "reviewing_blocked", auditStatus: "reviewing", agentStatus: "offline", presenceKnown: true, count: 2, want: false },
    { name: "fixes_approved_blocked", auditStatus: "fixes_approved", agentStatus: "offline", presenceKnown: true, count: 2, want: false },
    { name: "completed_blocked", auditStatus: "completed", agentStatus: "offline", presenceKnown: true, count: 2, want: false },
  ])("$name", ({ auditStatus, agentStatus, presenceKnown, count, want }) => {
    expect(canInteractWithFixQueue(auditStatus, agentStatus, count, presenceKnown)).toBe(want);
  });
});

describe("resolveSearchHitTarget", () => {
  const base: KBSearchHit = {
    kind: "doc",
    id: "proj/sample#1",
    project: "proj",
    title: "Sample Doc",
    snippet: "body",
    score: 0.9,
  };

  it.each([
    {
      name: "doc_prefers_document_id_over_chunk_id",
      hit: { ...base, kind: "doc", id: "proj/sample#1", document_id: "proj/sample" },
      want: { kind: "internal", href: "/document?id=proj%2Fsample" },
    },
    {
      name: "doc_strips_chunk_suffix_when_document_id_missing",
      hit: { ...base, kind: "doc", id: "proj/sample#3", document_id: undefined },
      want: { kind: "internal", href: "/document?id=proj%2Fsample" },
    },
    {
      name: "note_route",
      hit: { ...base, kind: "note", id: "proj/mem-note" },
      want: { kind: "internal", href: "/note?id=proj%2Fmem-note" },
    },
    {
      name: "learning_route",
      hit: { ...base, kind: "learning", id: "modern-go-rule" },
      want: { kind: "internal", href: "/learnings?q=modern-go-rule" },
    },
    {
      name: "github_safe_external",
      hit: { ...base, kind: "github", id: "gh#1", url: "https://github.com/rustatian/krakozhia/pull/100" },
      want: { kind: "external", href: "https://github.com/rustatian/krakozhia/pull/100" },
    },
    {
      name: "github_unsafe_url_falls_back_to_project",
      hit: { ...base, kind: "github", id: "gh#2", url: "javascript:alert(1)" },
      want: { kind: "internal", href: "/projects/proj" },
    },
  ])("$name", ({ hit, want }) => {
    expect(resolveSearchHitTarget(hit)).toEqual(want);
  });
});

describe("canEditInstructions", () => {
  it.each([
    { name: "disabled_while_loading", loading: true, hasInstructions: false, hasError: false, want: false },
    { name: "disabled_on_load_error_with_no_record", loading: false, hasInstructions: false, hasError: true, want: false },
    { name: "enabled_when_empty_without_error", loading: false, hasInstructions: false, hasError: false, want: true },
    { name: "enabled_when_record_loaded_even_after_save_error", loading: false, hasInstructions: true, hasError: true, want: true },
  ])("$name", ({ loading, hasInstructions, hasError, want }) => {
    expect(canEditInstructions(loading, hasInstructions, hasError)).toBe(want);
  });
});

describe("mergeSavedInstructionsRecord", () => {
  const prevCLI: KBGlobalInstructions = {
    revision: 4,
    content_hash: "oldhash",
    content_md: "# Standing rules\n",
    source_agent: "cli",
    created_at: "2026-12-10T10:00:00Z",
  };
  const reloadedRev5: KBGlobalInstructions = {
    revision: 5,
    content_hash: "newhash",
    content_md: "# Updated rules\n",
    source_agent: "webui",
    created_at: "2026-12-17T10:00:00Z",
  };

  it.each<{
    name: string;
    saved: SaveUIInstructionsResponse;
    draft: string;
    previous: KBGlobalInstructions | null;
    reloaded: KBGlobalInstructions | null;
    want: KBGlobalInstructions;
  }>([
    {
      name: "prefers_reloaded_authoritative_record",
      saved: { revision: 5, content_hash: "newhash", unchanged: false },
      draft: "# Updated rules\n",
      previous: prevCLI,
      reloaded: reloadedRev5,
      want: reloadedRev5,
    },
    {
      name: "preserves_prior_metadata_when_unchanged_reload_fails",
      saved: { revision: 4, content_hash: "oldhash", unchanged: true },
      draft: "# Standing rules\n",
      previous: prevCLI,
      reloaded: null,
      want: prevCLI,
    },
    {
      name: "omits_unavailable_metadata_when_new_revision_reload_fails",
      saved: { revision: 5, content_hash: "newhash", unchanged: false },
      draft: "# Updated rules\n",
      previous: prevCLI,
      reloaded: null,
      want: {
        revision: 5,
        content_hash: "newhash",
        content_md: "# Updated rules\n",
        source_agent: "",
        created_at: "",
      },
    },
  ])("$name", ({ saved, draft, previous, reloaded, want }) => {
    expect(mergeSavedInstructionsRecord(saved, draft, previous, reloaded)).toEqual(want);
  });
});
