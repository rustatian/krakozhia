import { afterEach, describe, expect, it, vi } from "vitest";
import type { AgentPresenceStatus, ReviewAuditStatus } from "../types";
import { saveUIInstructions } from "../uiApi";
import type { KBSearchHit, SaveUIInstructionsResponse } from "../uiTypes";
import {
  canInteractWithFixQueue,
  isSafeHttpURL,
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
    count: number;
    want: boolean;
  }>([
    { name: "awaiting_human_with_findings", auditStatus: "awaiting_human", agentStatus: "listening", count: 2, want: true },
    { name: "awaiting_human_zero_findings", auditStatus: "awaiting_human", agentStatus: "listening", count: 0, want: false },
    { name: "awaiting_triage_online_blocked", auditStatus: "awaiting_triage", agentStatus: "listening", count: 3, want: false },
    { name: "awaiting_triage_replying_blocked", auditStatus: "awaiting_triage", agentStatus: "replying", count: 3, want: false },
    { name: "awaiting_triage_offline_allowed", auditStatus: "awaiting_triage", agentStatus: "offline", count: 3, want: true },
    { name: "reviewing_blocked", auditStatus: "reviewing", agentStatus: "offline", count: 2, want: false },
    { name: "fixes_approved_blocked", auditStatus: "fixes_approved", agentStatus: "offline", count: 2, want: false },
    { name: "completed_blocked", auditStatus: "completed", agentStatus: "offline", count: 2, want: false },
  ])("$name", ({ auditStatus, agentStatus, count, want }) => {
    expect(canInteractWithFixQueue(auditStatus, agentStatus, count)).toBe(want);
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

describe("saveUIInstructions", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it.each<{
    name: string;
    payload: SaveUIInstructionsResponse;
  }>([
    {
      name: "parses_new_revision_without_content_md",
      payload: { revision: 4, content_hash: "abc123", unchanged: false },
    },
    {
      name: "parses_unchanged_revision_without_content_md",
      payload: { revision: 4, content_hash: "abc123", unchanged: true },
    },
  ])("$name", async ({ payload }) => {
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(JSON.stringify(payload), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const got = await saveUIInstructions("# Standing rules\n");
    expect(got).toEqual(payload);
    expect(fetchMock).toHaveBeenCalledWith(
      "/ui/api/instructions",
      expect.objectContaining({ method: "POST" }),
    );
  });
});
