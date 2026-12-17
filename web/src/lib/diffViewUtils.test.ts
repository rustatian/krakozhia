import { describe, expect, it } from "vitest";
import type { ThemedToken } from "shiki/core";
import type {
  ReviewAuditRun,
  ReviewAuditStatus,
  ReviewFinding,
  ReviewFindingMessage,
} from "../types";
import {
  buildDiffBlocks,
  buildRawDiffRows,
  buildSplitRows,
  canAskAuditFinding,
  collectGroupedFindingMessages,
  groupFindingsByDuplicate,
  isFindingMessageAwaitingReply,
  isLineInSelection,
  mergeTokensWithHighlights,
} from "./diffViewUtils";

function makeFinding(overrides: Partial<ReviewFinding> & { id: number }): ReviewFinding {
  return {
    audit_id: "aud_1",
    review_id: "rev_1",
    revision: 1,
    reviewer: "agy",
    severity: "high",
    likelihood: "high",
    category: "bug",
    file_path: "main.go",
    side: "after",
    start_line: 10,
    end_line: 12,
    title: "Overflow",
    body_md: "Adds 1 without check.",
    triage_status: "confirmed",
    main_agent_rebuttals: 0,
    human_decision: "pending",
    created_at: "2026-12-16T00:00:00Z",
    updated_at: "2026-12-16T00:00:00Z",
    ...overrides,
  };
}

describe("diffViewUtils", () => {
  it("computes raw diff rows and word-level intraline highlights", () => {
    const before = "package main\n\nfunc add(a int) int {\n\treturn a + 1\n}\n";
    const after = "package main\n\nfunc add(a int) int {\n\treturn a + 2\n}\n";
    const rows = buildRawDiffRows(before, after, "modified");

    expect(rows.map((r) => [r.kind, r.beforeLine, r.afterLine, r.text])).toEqual([
      ["ctx", 1, 1, "package main"],
      ["ctx", 2, 2, ""],
      ["ctx", 3, 3, "func add(a int) int {"],
      ["del", 4, null, "\treturn a + 1"],
      ["add", null, 4, "\treturn a + 2"],
      ["ctx", 5, 5, "}"],
    ]);
    expect(rows[3].intralineSpans).toEqual([{ start: 12, end: 13 }]);
    expect(rows[4].intralineSpans).toEqual([{ start: 12, end: 13 }]);
  });

  it("collapses unchanged gaps while keeping context and pinned comment lines visible", () => {
    const lines = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`);
    const afterLines = [...lines];
    afterLines[24] = "line 25 changed";
    const rows = buildRawDiffRows(lines.join("\n") + "\n", afterLines.join("\n") + "\n", "modified");

    const blocks = buildDiffBlocks({
      rows,
      changeType: "modified",
      contextLines: 2,
      pinnedAfterLines: new Set([5]),
    });

    const gapBlocks = blocks.filter((b) => b.type === "gap");
    const hunkBlocks = blocks.filter((b) => b.type === "hunk");
    expect(hunkBlocks).toHaveLength(2);
    expect(gapBlocks).toHaveLength(3);
    expect(gapBlocks[0].position).toBe("top");
    expect(gapBlocks[1].position).toBe("middle");
    expect(gapBlocks[2].position).toBe("bottom");
    expect(hunkBlocks[0].rows.some((r) => r.afterLine === 5)).toBe(true);
    expect(hunkBlocks[1].rows.some((r) => r.kind === "add" && r.afterLine === 25)).toBe(true);
  });

  it("pairs delete and add blocks cleanly in split view", () => {
    const rows = buildRawDiffRows("a\nb\nc\nd\n", "a\nB\nd\n", "modified");
    const split = buildSplitRows(rows);

    expect(split.map((r) => [r.left?.text ?? null, r.right?.text ?? null])).toEqual([
      ["a", "a"],
      ["b", "B"],
      ["c", null],
      ["d", "d"],
    ]);
  });

  it("merges Shiki tokens with intraline spans at exact boundaries", () => {
    const tokens: ThemedToken[] = [
      { content: "return ", color: "#fb4934", offset: 0 },
      { content: "count + 1", color: "#ebdbb2", offset: 7 },
    ];
    const merged = mergeTokensWithHighlights(tokens, "return count + 1", [{ start: 15, end: 16 }]);
    expect(merged).toEqual([
      { text: "return ", color: "#fb4934", fontStyle: undefined, highlighted: false },
      { text: "count + ", color: "#ebdbb2", fontStyle: undefined, highlighted: false },
      { text: "1", color: "#ebdbb2", fontStyle: undefined, highlighted: true },
    ]);
  });

  it("deduplicates findings by duplicate_of_id and combines reviewer badges", () => {
    const primary = makeFinding({ id: 10, reviewer: "agy" });
    const dup = makeFinding({ id: 11, reviewer: "codex", duplicate_of_id: 10 });
    const solo = makeFinding({ id: 12, reviewer: "codex", title: "Nil deref" });

    const grouped = groupFindingsByDuplicate([primary, dup, solo]);
    expect(grouped).toHaveLength(2);
    expect(grouped[0].primary.id).toBe(10);
    expect(grouped[0].reviewers).toEqual(["agy", "codex"]);
    expect(grouped[0].duplicates.map((d) => d.id)).toEqual([11]);
    expect(grouped[1].primary.id).toBe(12);
    expect(grouped[1].reviewers).toEqual(["codex"]);
  });

  it("matches line range selection bounds accurately", () => {
    const sel = { filePath: "a.go", side: "after" as const, startLine: 10, endLine: 14 };
    expect(isLineInSelection(sel, "a.go", "after", 10)).toBe(true);
    expect(isLineInSelection(sel, "a.go", "after", 14)).toBe(true);
    expect(isLineInSelection(sel, "a.go", "after", 15)).toBe(false);
    expect(isLineInSelection(sel, "a.go", "before", 12)).toBe(false);
    expect(isLineInSelection(sel, "b.go", "after", 12)).toBe(false);
  });

  it("gates finding questions on non-terminal audit status and target reviewer completion", () => {
    const runs: ReviewAuditRun[] = [
      {
        id: 1,
        audit_id: "aud_1",
        reviewer: "codex",
        status: "completed",
        updated_at: "2026-12-16T00:00:00Z",
      },
      {
        id: 2,
        audit_id: "aud_1",
        reviewer: "agy",
        status: "running",
        updated_at: "2026-12-16T00:00:00Z",
      },
    ];

    const cases: Array<{
      name: string;
      status: ReviewAuditStatus | undefined;
      reviewer: string;
      want: boolean;
    }> = [
      { name: "completed_reviewer_during_reviewing", status: "reviewing", reviewer: "codex", want: true },
      { name: "running_reviewer_during_reviewing", status: "reviewing", reviewer: "agy", want: false },
      { name: "completed_reviewer_awaiting_human", status: "awaiting_human", reviewer: "codex", want: true },
      { name: "completed_audit_blocks_ask", status: "completed", reviewer: "codex", want: false },
      { name: "cancelled_audit_blocks_ask", status: "cancelled", reviewer: "codex", want: false },
      { name: "failed_audit_blocks_ask", status: "failed", reviewer: "codex", want: false },
      { name: "unknown_reviewer_blocks_ask", status: "awaiting_human", reviewer: "claude", want: false },
    ];

    for (const tc of cases) {
      expect(canAskAuditFinding(tc.status, runs, tc.reviewer), tc.name).toBe(tc.want);
    }
  });

  it("detects unanswered questions and challenges with triage, failure, and 1-to-1 unlinked matching", () => {
    const q1: ReviewFindingMessage = {
      id: 1,
      finding_id: 3,
      author: "human",
      stance: "question",
      body_md: "First question",
      created_at: "2026-12-16T00:00:00Z",
    };
    const r1: ReviewFindingMessage = {
      id: 2,
      finding_id: 3,
      reply_to_message_id: 1,
      author: "reviewer",
      reviewer: "codex",
      stance: "maintained",
      body_md: "First reply",
      created_at: "2026-12-16T00:01:00Z",
    };
    const q2: ReviewFindingMessage = {
      id: 3,
      finding_id: 3,
      author: "human",
      stance: "question",
      body_md: "Second queued question",
      created_at: "2026-12-16T00:02:00Z",
    };
    const q3Failed: ReviewFindingMessage = {
      id: 4,
      finding_id: 3,
      author: "human",
      stance: "question",
      body_md: "Question whose activity failed",
      created_at: "2026-12-16T00:02:30Z",
    };
    const r3Failed: ReviewFindingMessage = {
      id: 5,
      finding_id: 3,
      reply_to_message_id: 4,
      author: "reviewer",
      reviewer: "codex",
      stance: "failed",
      body_md: "Follow-up failed: token expired",
      created_at: "2026-12-16T00:02:45Z",
    };
    const c1: ReviewFindingMessage = {
      id: 6,
      finding_id: 3,
      author: "main_agent",
      stance: "challenge",
      body_md: "Challenge waiting for reply",
      created_at: "2026-12-16T00:03:00Z",
    };
    const messages = [q1, r1, q2, q3Failed, r3Failed, c1];

    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, q1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, r1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, q2)).toBe(true);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, q3Failed)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, r3Failed)).toBe(false);
    expect(isFindingMessageAwaitingReply("rebuttal_running", "disputed", messages, c1)).toBe(true);
    expect(isFindingMessageAwaitingReply("reviewing", "disputed", messages, c1)).toBe(true);
    expect(isFindingMessageAwaitingReply("rebuttal_running", "pending", messages, c1)).toBe(false);
    expect(isFindingMessageAwaitingReply("reviewing", "pending", messages, c1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_triage", "pending", messages, c1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", messages, c1)).toBe(false);
    expect(isFindingMessageAwaitingReply("reviewing", "pending", [q2], q2)).toBe(true);
    expect(isFindingMessageAwaitingReply("completed", "confirmed", messages, q2)).toBe(false);
    expect(isFindingMessageAwaitingReply("cancelled", "confirmed", messages, q2)).toBe(false);
    expect(isFindingMessageAwaitingReply("failed", "confirmed", messages, q2)).toBe(false);

    const u1: ReviewFindingMessage = {
      id: 10,
      finding_id: 4,
      author: "human",
      stance: "question",
      body_md: "First unlinked question",
      created_at: "2026-12-16T00:00:00Z",
    };
    const u2: ReviewFindingMessage = {
      id: 11,
      finding_id: 4,
      author: "human",
      stance: "question",
      body_md: "Second unlinked question",
      created_at: "2026-12-16T00:01:00Z",
    };
    const unlinkedReply1: ReviewFindingMessage = {
      id: 12,
      finding_id: 4,
      author: "reviewer",
      reviewer: "codex",
      stance: "maintained",
      body_md: "First legacy unlinked reply",
      created_at: "2026-12-16T00:02:00Z",
    };
    const unlinkedReply2: ReviewFindingMessage = {
      id: 13,
      finding_id: 4,
      author: "reviewer",
      reviewer: "codex",
      stance: "revised",
      body_md: "Second legacy unlinked reply",
      created_at: "2026-12-16T00:03:00Z",
    };
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", [u1, u2, unlinkedReply1], u1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", [u1, u2, unlinkedReply1], u2)).toBe(true);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", [u1, u2, unlinkedReply1, unlinkedReply2], u2)).toBe(false);

    const explicitReplyToU2: ReviewFindingMessage = {
      id: 14,
      finding_id: 4,
      reply_to_message_id: 11,
      author: "reviewer",
      reviewer: "codex",
      stance: "maintained",
      body_md: "Explicit reply to second question",
      created_at: "2026-12-16T00:02:00Z",
    };
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", [u1, u2, explicitReplyToU2, unlinkedReply2], u1)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", "confirmed", [u1, u2, explicitReplyToU2, unlinkedReply2], u2)).toBe(false);
  });

  it("collects grouped finding messages from primary and duplicate findings chronologically", () => {
    const dupQ: ReviewFindingMessage = {
      id: 5,
      finding_id: 20,
      author: "human",
      stance: "question",
      body_md: "Early question on codex finding",
      created_at: "2026-12-16T00:00:00Z",
    };
    const primaryQ: ReviewFindingMessage = {
      id: 8,
      finding_id: 10,
      author: "human",
      stance: "question",
      body_md: "Later question on agy finding",
      created_at: "2026-12-16T00:01:00Z",
    };
    const dupReply: ReviewFindingMessage = {
      id: 9,
      finding_id: 20,
      reply_to_message_id: 5,
      author: "reviewer",
      reviewer: "codex",
      stance: "maintained",
      body_md: "Codex reply on duplicate finding",
      created_at: "2026-12-16T00:02:00Z",
    };

    const primary = makeFinding({ id: 10, reviewer: "agy", messages: [primaryQ] });
    const dup = makeFinding({
      id: 20,
      reviewer: "codex",
      duplicate_of_id: 10,
      messages: [dupQ, dupReply],
    });
    const [grouped] = groupFindingsByDuplicate([primary, dup]);
    const entries = collectGroupedFindingMessages(grouped);

    expect(entries.map((e) => [e.message.id, e.finding.id, e.finding.reviewer])).toEqual([
      [5, 20, "codex"],
      [8, 10, "agy"],
      [9, 20, "codex"],
    ]);
    expect(isFindingMessageAwaitingReply("awaiting_human", entries[0].finding.triage_status, entries[0].finding.messages, entries[0].message)).toBe(false);
    expect(isFindingMessageAwaitingReply("awaiting_human", entries[1].finding.triage_status, entries[1].finding.messages, entries[1].message)).toBe(true);
  });
});
