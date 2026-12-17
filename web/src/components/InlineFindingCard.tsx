import { useMemo, useState } from "react";
import {
  AlertTriangle,
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Loader2,
  MessageSquare,
  Plus,
  User,
} from "lucide-react";
import {
  canAskAuditFinding,
  collectGroupedFindingMessages,
  isFindingMessageAwaitingReply,
  type GroupedFinding,
  type GroupedFindingMessageEntry,
} from "../lib/diffViewUtils";
import { extractInlineCodeRefs, type SymbolDeclaration } from "../lib/reviewUtils";
import type {
  ReviewAuditRun,
  ReviewAuditStatus,
  ReviewFile,
  ReviewFindingHumanDecision,
} from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { MarkdownText } from "./MarkdownText";
import {
  btnEmeraldSm,
  btnGhostSm,
  btnSecondarySm,
  categoryTone,
  formatCategoryLabel,
  reviewerTone,
  severityTone,
  tonePill,
} from "./ui";

interface InlineFindingCardProps {
  grouped: GroupedFinding;
  auditStatus: ReviewAuditStatus;
  runsByReviewer: ReadonlyMap<string, ReviewAuditRun>;
  canMutateDecision: boolean;
  decisionBusy: boolean;
  decisionDisabled?: boolean;
  defaultCollapsed?: boolean;
  showFileAnchor?: boolean;
  allFiles?: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  onSetDecision: (findingID: number, decision: ReviewFindingHumanDecision) => Promise<void>;
  onAskFinding: (findingID: number, bodyMD: string) => Promise<void>;
  onJumpToLocation?: (filePath: string, side: "before" | "after" | "general", line?: number) => void;
  onJumpToFile?: (filePath: string) => void;
}

const SEVERITY_ACCENT_BORDER: Record<string, string> = {
  critical: "border-l-rose-500",
  high: "border-l-rose-500",
  medium: "border-l-amber-400",
  low: "border-l-zinc-500",
};

const STANCE_LABELS: Record<string, string> = {
  challenge: "challenge",
  question: "question",
  maintained: "maintained",
  revised: "revised",
  withdrawn: "withdrawn",
  failed: "failed",
};

const EMPTY_FILES: ReviewFile[] = [];

function FindingMessageTurn({
  entry,
  auditStatus,
  allFiles,
  symbolIndex,
  theme,
  onJumpToFile,
}: {
  entry: GroupedFindingMessageEntry;
  auditStatus: ReviewAuditStatus;
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}) {
  const msg = entry.message;
  const awaiting = isFindingMessageAwaitingReply(
    auditStatus,
    entry.finding.triage_status,
    entry.finding.messages,
    msg,
  );
  const isHuman = msg.author === "human";
  const isMainAgent = msg.author === "main_agent";
  const label = isHuman
    ? "You"
    : isMainAgent
      ? "Main agent"
      : msg.reviewer || entry.finding.reviewer;

  const refs = useMemo(
    () =>
      extractInlineCodeRefs(msg.body_md, allFiles, msg.references, {
        currentFilePath: entry.finding.file_path || undefined,
        symbolIndex,
      }),
    [msg.body_md, allFiles, msg.references, entry.finding.file_path, symbolIndex],
  );

  return (
    <div className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)]/75 px-3 py-2 space-y-1">
      <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
        {isHuman ? (
          <span className={tonePill("neutral")}>
            <User size={10} />
            <span>{label}</span>
          </span>
        ) : isMainAgent ? (
          <span className={tonePill("emerald")}>
            <Bot size={10} />
            <span>{label}</span>
          </span>
        ) : (
          <span className={tonePill(reviewerTone(label))}>
            <Bot size={10} />
            <span>{label}</span>
          </span>
        )}
        {msg.stance ? (
          <span className="font-mono text-[11px] text-[var(--text-muted)]">
            {STANCE_LABELS[msg.stance] ?? msg.stance}
          </span>
        ) : null}
      </div>
      <MarkdownText text={msg.body_md} />
      <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
      {awaiting ? (
        <div
          className="flex items-center gap-1.5 pt-1 text-xs text-[var(--accent-sky-text)]"
          role="status"
          aria-live="polite"
        >
          <Loader2 size={12} className="animate-spin" />
          <span>Waiting for {entry.finding.reviewer} reply...</span>
        </div>
      ) : null}
    </div>
  );
}

export function InlineFindingCard({
  grouped,
  auditStatus,
  runsByReviewer,
  canMutateDecision,
  decisionBusy,
  decisionDisabled = false,
  defaultCollapsed = false,
  showFileAnchor = false,
  allFiles = EMPTY_FILES,
  symbolIndex,
  theme = "dark",
  onSetDecision,
  onAskFinding,
  onJumpToLocation,
  onJumpToFile,
}: InlineFindingCardProps) {
  const { primary, reviewers } = grouped;
  const [collapsed, setCollapsed] = useState(defaultCollapsed);
  const [askOpen, setAskOpen] = useState(false);
  const [askSubmitting, setAskSubmitting] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);

  const runsList = useMemo(() => Array.from(runsByReviewer.values()), [runsByReviewer]);
  const canAsk = canAskAuditFinding(auditStatus, runsList, primary.reviewer);
  const askDisabledReason = canAsk
    ? ""
    : auditStatus === "completed" || auditStatus === "cancelled" || auditStatus === "failed"
      ? "Audit is finished; start a new audit to ask follow-up questions."
      : `Wait for ${primary.reviewer} to finish Pass 1 before asking follow-up questions.`;
  const messages = useMemo(() => collectGroupedFindingMessages(grouped), [grouped]);
  const isFixed = Boolean(primary.fixed_in_revision && primary.fixed_in_revision > 0);
  const inFixQueue = primary.human_decision === "approved";
  const isDismissed = primary.triage_status === "dismissed";

  const startLine = primary.start_line ?? 0;
  const endLine = primary.end_line ?? startLine;
  const lineLabel =
    primary.side === "general" || !(startLine > 0)
      ? primary.file_path
        ? "File"
        : "General"
      : startLine === endLine
        ? `L${startLine}`
        : `L${startLine}-${endLine}`;

  const accentBorder = isFixed || inFixQueue
    ? "border-l-emerald-500"
    : (SEVERITY_ACCENT_BORDER[primary.severity] ?? "border-l-zinc-500");

  async function handleAskSubmit(body: string) {
    setAskSubmitting(true);
    setAskError(null);
    try {
      await onAskFinding(primary.id, body);
      setAskOpen(false);
    } catch (err) {
      setAskError(err instanceof Error ? err.message : "Failed to send question");
      throw err;
    } finally {
      setAskSubmitting(false);
    }
  }

  return (
    <article
      className={[
        "overflow-hidden rounded-lg border border-l-[3px]",
        accentBorder,
        isDismissed && !inFixQueue
          ? "border-[var(--border-subtle)] bg-[var(--bg-canvas)]/70"
          : "border-[var(--border-strong)] bg-[var(--bg-surface)]",
      ].join(" ")}
      data-finding-id={primary.id}
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/60 px-3.5 py-2">
        <div className="flex flex-wrap items-center gap-1.5 min-w-0">
          {defaultCollapsed ? (
            <button
              type="button"
              className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
              aria-expanded={!collapsed}
              aria-label={collapsed ? "Expand finding" : "Collapse finding"}
              onClick={() => setCollapsed((v) => !v)}
            >
              {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
            </button>
          ) : null}

          <span className={tonePill(severityTone(primary.severity))}>
            <AlertTriangle size={11} />
            <span>{primary.severity}</span>
          </span>

          <span className={tonePill(categoryTone(primary.category))}>
            {formatCategoryLabel(primary.category)}
          </span>

          <span className="text-[11px] text-[var(--text-muted)]">
            {primary.likelihood} likelihood
          </span>

          {reviewers.map((rev) => (
            <span key={rev} className={tonePill(reviewerTone(rev))}>
              <Bot size={11} />
              <span>{rev}</span>
            </span>
          ))}

          {showFileAnchor && primary.file_path ? (
            onJumpToLocation ? (
              <button
                type="button"
                className="inline-flex items-center gap-1 font-mono text-[11px] text-[var(--accent-emerald-text)] hover:underline"
                onClick={() =>
                  onJumpToLocation(
                    primary.file_path ?? "",
                    primary.side,
                    endLine > 0 ? endLine : startLine > 0 ? startLine : undefined,
                  )
                }
              >
                <span>
                  {primary.file_path}:{lineLabel}
                </span>
                <ExternalLink size={10} />
              </button>
            ) : (
              <span className="font-mono text-[11px] text-[var(--text-muted)]">
                {primary.file_path}:{lineLabel}
              </span>
            )
          ) : (
            <span className="font-mono text-[11px] text-[var(--text-muted)]">{lineLabel}</span>
          )}

          {isFixed ? (
            <span className={tonePill("emerald")}>Fixed in Rev {primary.fixed_in_revision}</span>
          ) : isDismissed ? (
            <span className={tonePill("neutral")}>Dismissed</span>
          ) : primary.triage_status === "disputed" ? (
            <span className={tonePill("amber")}>Rebuttal open</span>
          ) : null}
        </div>

        <div className="flex items-center gap-1.5 shrink-0">
          {!collapsed ? (
            <button
              type="button"
              className={btnGhostSm}
              disabled={!canAsk}
              title={askDisabledReason || `Ask ${primary.reviewer} about this finding`}
              onClick={() => {
                setAskOpen((v) => !v);
                setAskError(null);
              }}
            >
              <MessageSquare size={12} />
              <span>Ask {primary.reviewer}</span>
            </button>
          ) : null}

          {canMutateDecision && !isFixed ? (
            <button
              type="button"
              className={inFixQueue ? btnEmeraldSm : btnSecondarySm}
              disabled={decisionBusy || decisionDisabled}
              onClick={() =>
                void onSetDecision(primary.id, inFixQueue ? "pending" : "approved")
              }
            >
              {decisionBusy ? (
                <Loader2 size={12} className="animate-spin" />
              ) : inFixQueue ? (
                <Check size={12} />
              ) : (
                <Plus size={12} />
              )}
              <span>{inFixQueue ? "In fix queue" : "Add to fix queue"}</span>
            </button>
          ) : inFixQueue && !isFixed ? (
            <span className={tonePill("emerald")}>
              <Check size={11} />
              <span>Queued for fix</span>
            </span>
          ) : null}
        </div>
      </div>

      {collapsed ? (
        <button
          type="button"
          className="w-full px-3.5 py-2 text-left text-[13px] font-medium text-[var(--text-secondary)] hover:text-[var(--text-primary)] transition-colors duration-150"
          onClick={() => setCollapsed(false)}
        >
          {primary.title}
        </button>
      ) : (
        <div className="px-3.5 py-3 space-y-2.5">
          <div className="text-[13.5px] font-semibold tracking-tight text-[var(--text-primary)]">
            {primary.title}
          </div>

          <MarkdownText text={primary.body_md} />

          {primary.trigger_md || primary.suggested_fix_md ? (
            <details className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)]/70">
              <summary className="cursor-pointer px-3 py-1.5 text-xs font-medium text-[var(--text-secondary)] select-none hover:text-[var(--text-primary)]">
                Trigger proof &amp; suggested fix
              </summary>
              <div className="space-y-2 border-t border-[var(--border-subtle)] px-3 py-2.5">
                {primary.trigger_md ? (
                  <div>
                    <div className="mb-1 text-[11px] font-medium text-[var(--text-muted)]">
                      Trigger
                    </div>
                    <MarkdownText text={primary.trigger_md} />
                  </div>
                ) : null}
                {primary.suggested_fix_md ? (
                  <div>
                    <div className="mb-1 text-[11px] font-medium text-[var(--text-muted)]">
                      Suggested fix
                    </div>
                    <MarkdownText text={primary.suggested_fix_md} />
                  </div>
                ) : null}
              </div>
            </details>
          ) : null}

          {primary.main_agent_note ? (
            <div className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-elevated)]/70 px-3 py-2 text-xs">
              <div className="mb-1 flex items-center gap-1.5 font-medium text-[var(--text-primary)]">
                <Bot size={12} className="text-[var(--accent-emerald-text)]" />
                <span>Main agent ({primary.triage_status})</span>
              </div>
              <MarkdownText text={primary.main_agent_note} />
            </div>
          ) : null}

          {messages.length > 0 ? (
            <div className="space-y-1.5 pt-0.5">
              {messages.map((entry) => (
                <FindingMessageTurn
                  key={entry.message.id}
                  entry={entry}
                  auditStatus={auditStatus}
                  allFiles={allFiles}
                  symbolIndex={symbolIndex}
                  theme={theme}
                  onJumpToFile={onJumpToFile}
                />
              ))}
            </div>
          ) : null}

          {askOpen ? (
            <div className="pt-1">
              <CommentComposer
                compact
                rows={2}
                placeholder={`Ask ${primary.reviewer} to verify, explain, or reconsider this finding...`}
                submitLabel={`Send to ${primary.reviewer}`}
                submittingLabel="Sending..."
                hint="Ctrl+Enter to send"
                submitting={askSubmitting}
                submitDisabled={!canAsk}
                disabledNotice={!canAsk ? askDisabledReason : undefined}
                error={askError}
                onSubmit={handleAskSubmit}
                onCancel={() => {
                  setAskOpen(false);
                  setAskError(null);
                }}
              />
            </div>
          ) : null}
        </div>
      )}
    </article>
  );
}
