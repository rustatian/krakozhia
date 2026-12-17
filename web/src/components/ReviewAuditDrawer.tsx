import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Loader2,
  MapPin,
  MessageSquare,
  Play,
  RotateCcw,
  Square,
  User,
  X,
  XCircle,
} from "lucide-react";
import {
  canAskAuditFinding,
  collectGroupedFindingMessages,
  groupFindingsByDuplicate,
  isFindingMessageAwaitingReply,
  type GroupedFinding,
} from "../lib/diffViewUtils";
import type { UITheme } from "../lib/highlight";
import { extractInlineCodeRefs, type SymbolDeclaration } from "../lib/reviewUtils";
import type {
  AgentPresenceStatus,
  ReviewAuditDetail,
  ReviewAuditMode,
  ReviewAuditRun,
  ReviewAuditStatus,
  ReviewFile,
  ReviewFinding,
} from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { MarkdownText } from "./MarkdownText";

interface ReviewAuditDrawerProps {
  open: boolean;
  auditDetail: ReviewAuditDetail | null;
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  workflowURL?: string;
  currentRevision: number;
  revisionReady: boolean;
  agentStatus: AgentPresenceStatus;
  theme: UITheme;
  selectedFixIDs: ReadonlySet<number>;
  focusedFindingID: number | null;
  busyAction: string | null;
  error: string | null;
  onClose: () => void;
  onStartAudit: (mode: ReviewAuditMode) => Promise<void>;
  onCancelAudit: () => Promise<void>;
  onRetryReviewer: (reviewer: string) => Promise<void>;
  onAskFinding: (findingID: number, bodyMD: string) => Promise<void>;
  onToggleFixID: (findingID: number) => void;
  onSubmitFixPlan: (approvedIDs: number[]) => Promise<void>;
  onJumpToFinding: (finding: ReviewFinding) => void;
  onJumpToFile: (filePath: string) => void;
}

const AUDIT_STATUS_LABELS: Record<ReviewAuditStatus, string> = {
  queued: "Queued",
  reviewing: "Reviewing",
  awaiting_triage: "Awaiting main-agent triage",
  rebuttal_running: "Rebuttal running",
  awaiting_human: "Ready for approval",
  fixes_approved: "Fixes approved",
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
};

const SEV_RANK: Record<string, number> = {
  critical: 0,
  high: 1,
  medium: 2,
  low: 3,
};

function isActiveAuditStatus(status?: ReviewAuditStatus): boolean {
  return (
    status === "queued" ||
    status === "reviewing" ||
    status === "rebuttal_running"
  );
}

function formatElapsed(startedAt?: string, finishedAt?: string): string {
  if (!startedAt) {
    return "";
  }
  const start = new Date(startedAt).getTime();
  if (Number.isNaN(start)) {
    return "";
  }
  const end = finishedAt ? new Date(finishedAt).getTime() : Date.now();
  const secs = Math.max(0, Math.floor((end - start) / 1000));
  if (secs < 60) {
    return `${secs}s`;
  }
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return `${mins}m ${rem}s`;
}

function ReviewerRunCard({
  run,
  findingCount,
  retrying,
  onRetry,
}: {
  run: ReviewAuditRun;
  findingCount: number;
  retrying: boolean;
  onRetry: () => void;
}) {
  const running = run.status === "running" || run.status === "queued";
  const elapsed = formatElapsed(run.started_at, run.finished_at);

  return (
    <div className={`audit-run-card audit-run-card--${run.status}`}>
      <div className="audit-run-head">
        <span className="audit-run-name">
          <Bot size={13} />
          <span>{run.reviewer}</span>
        </span>
        <span className={`audit-run-status audit-run-status--${run.status}`}>
          {running ? (
            <Loader2 size={11} className="spin" />
          ) : run.status === "completed" ? (
            <CheckCircle2 size={11} />
          ) : run.status === "failed" ? (
            <XCircle size={11} />
          ) : null}
          <span>{run.status}</span>
        </span>
      </div>
      {run.stage_message ? (
        <div className="audit-run-stage">{run.stage_message}</div>
      ) : null}
      <div className="audit-run-meta">
        <span>
          {findingCount} {findingCount === 1 ? "finding" : "findings"}
        </span>
        {elapsed ? <span>{elapsed}</span> : null}
      </div>
      {run.error_message ? (
        <div className="audit-run-error">{run.error_message}</div>
      ) : null}
      {run.status === "failed" ? (
        <button
          type="button"
          className="btn-ghost btn-sm"
          disabled={retrying}
          onClick={onRetry}
        >
          <RotateCcw size={12} />
          <span>{retrying ? "Retrying..." : `Retry ${run.reviewer}`}</span>
        </button>
      ) : null}
    </div>
  );
}

function DrawerFindingCard({
  grouped,
  auditStatus,
  allFiles,
  symbolIndex,
  checked,
  canToggle,
  canAsk,
  focused,
  theme,
  onToggleFixID,
  onAskFinding,
  onJumpToFinding,
  onJumpToFile,
}: {
  grouped: GroupedFinding;
  auditStatus: ReviewAuditStatus | undefined;
  allFiles: ReviewFile[];
  symbolIndex: Map<string, SymbolDeclaration[]>;
  checked: boolean;
  canToggle: boolean;
  canAsk: boolean;
  focused: boolean;
  theme: UITheme;
  onToggleFixID: (findingID: number) => void;
  onAskFinding: (findingID: number, bodyMD: string) => Promise<void>;
  onJumpToFinding: (finding: ReviewFinding) => void;
  onJumpToFile: (filePath: string) => void;
}) {
  const { primary, reviewers } = grouped;
  const [askOpen, setAskOpen] = useState(false);
  const [askBusy, setAskBusy] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (focused && cardRef.current) {
      cardRef.current.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, [focused]);

  const locationLabel = primary.file_path
    ? primary.start_line > 0
      ? primary.start_line === primary.end_line
        ? `${primary.file_path}:${primary.start_line}`
        : `${primary.file_path}:${primary.start_line}-${primary.end_line}`
      : primary.file_path
    : "General";

  const threadEntries = useMemo(
    () => collectGroupedFindingMessages(grouped),
    [grouped],
  );

  async function handleAskSubmit(body: string) {
    if (!canAsk) {
      return;
    }
    setAskBusy(true);
    setAskError(null);
    try {
      await onAskFinding(primary.id, body);
      setAskOpen(false);
    } catch (err) {
      setAskError(err instanceof Error ? err.message : "Failed to send question");
      throw err;
    } finally {
      setAskBusy(false);
    }
  }

  return (
    <div
      ref={cardRef}
      className={[
        "audit-finding-card",
        `audit-finding-card--${primary.severity}`,
        focused ? "audit-finding-card--focused" : "",
      ]
        .filter(Boolean)
        .join(" ")}
    >
      <div className="audit-finding-head">
        <div className="audit-finding-head-left">
          {canToggle ? (
            <label className="audit-check-wrap" title="Approve fix for this finding">
              <input
                type="checkbox"
                checked={checked}
                onChange={() => onToggleFixID(primary.id)}
              />
            </label>
          ) : null}
          <span className={`audit-sev-pill audit-sev-pill--${primary.severity}`}>
            <AlertTriangle size={11} />
            <span>{primary.severity}</span>
          </span>
          <span className="audit-meta-pill">{primary.likelihood}</span>
          <span className="audit-meta-pill">{primary.category}</span>
          {reviewers.map((rev) => (
            <span key={rev} className={`audit-reviewer-chip audit-reviewer-chip--${rev}`}>
              <Bot size={11} />
              <span>{rev}</span>
            </span>
          ))}
        </div>

        <div className="audit-finding-head-right">
          {primary.fixed_in_revision && primary.fixed_in_revision > 0 ? (
            <span className="audit-fixed-pill">Fixed Rev {primary.fixed_in_revision}</span>
          ) : primary.human_decision === "approved" ? (
            <span className="audit-approved-pill">Approved</span>
          ) : primary.human_decision === "rejected" ? (
            <span className="audit-meta-pill">Skipped</span>
          ) : null}
        </div>
      </div>

      <div className="audit-finding-title">{primary.title}</div>

      {primary.file_path ? (
        <button
          type="button"
          className="audit-location-btn mono"
          onClick={() => onJumpToFinding(primary)}
        >
          <MapPin size={12} />
          <span>{locationLabel}</span>
        </button>
      ) : null}

      <MarkdownText text={primary.body_md} className="audit-finding-body" />

      {primary.trigger_md ? (
        <div className="audit-finding-detail">
          <strong>Trigger:</strong>
          <MarkdownText text={primary.trigger_md} />
        </div>
      ) : null}

      {primary.suggested_fix_md ? (
        <div className="audit-finding-detail">
          <strong>Suggested fix:</strong>
          <MarkdownText text={primary.suggested_fix_md} />
        </div>
      ) : null}

      {primary.main_agent_note ? (
        <div className="audit-finding-triage-note">
          <strong>Main agent ({primary.triage_status}):</strong>
          <MarkdownText text={primary.main_agent_note} />
        </div>
      ) : null}

      {threadEntries.length > 0 ? (
        <div className="audit-finding-messages">
          {threadEntries.map(({ message: msg, finding: sourceFinding }) => {
            const waitingForReply = isFindingMessageAwaitingReply(
              auditStatus,
              sourceFinding.triage_status,
              sourceFinding.messages,
              msg,
            );
            return (
              <div
                key={msg.id}
                className={`audit-msg audit-msg--${msg.author}`}
              >
                <div className="audit-msg-meta">
                  <span className="audit-msg-author">
                    {msg.author === "human" ? (
                      <>
                        <User size={11} />
                        <span>You</span>
                      </>
                    ) : msg.author === "main_agent" ? (
                      <>
                        <Bot size={11} />
                        <span>Main agent</span>
                      </>
                    ) : (
                      <>
                        <Bot size={11} />
                        <span>{msg.reviewer || sourceFinding.reviewer}</span>
                      </>
                    )}
                  </span>
                  {msg.stance ? (
                    <span className={`audit-stance audit-stance--${msg.stance}`}>
                      {msg.stance}
                    </span>
                  ) : null}
                  {waitingForReply ? (
                    <span className="audit-msg-waiting" role="status">
                      <Loader2 size={11} className="spin" />
                      <span>Waiting for {sourceFinding.reviewer}...</span>
                    </span>
                  ) : null}
                </div>
                <MarkdownText text={msg.body_md} className="audit-msg-body" />
                {(() => {
                  const resolvedRefs = extractInlineCodeRefs(
                    msg.body_md,
                    allFiles,
                    msg.references,
                    {
                      currentFilePath:
                        sourceFinding.file_path || primary.file_path || undefined,
                      symbolIndex,
                    },
                  );
                  if (resolvedRefs.length === 0) {
                    return null;
                  }
                  return (
                    <CodeReferenceChips
                      refs={resolvedRefs}
                      theme={theme}
                      onJumpToFile={onJumpToFile}
                    />
                  );
                })()}
              </div>
            );
          })}
        </div>
      ) : null}

      {canAsk ? (
        <div className="audit-finding-actions">
          <button
            type="button"
            className="btn-ghost btn-sm"
            onClick={() => {
              setAskError(null);
              setAskOpen((v) => !v);
            }}
          >
            <MessageSquare size={12} />
            <span>Ask {primary.reviewer}</span>
          </button>
        </div>
      ) : null}

      {askOpen ? (
        <div className="audit-ask-wrap">
          <CommentComposer
            compact
            rows={2}
            placeholder={`Ask ${primary.reviewer} to clarify or verify a code path...`}
            submitLabel={`Send to ${primary.reviewer}`}
            submittingLabel="Sending..."
            hint={canAsk ? undefined : "Questions closed"}
            submitting={askBusy}
            submitDisabled={!canAsk}
            disabledNotice={
              !canAsk
                ? `${primary.reviewer} is no longer accepting questions on this audit. Copy your draft or close this box.`
                : undefined
            }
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
  );
}

export function ReviewAuditDrawer({
  open,
  auditDetail,
  allFiles,
  symbolIndex,
  workflowURL,
  currentRevision,
  revisionReady,
  agentStatus,
  theme,
  selectedFixIDs,
  focusedFindingID,
  busyAction,
  error,
  onClose,
  onStartAudit,
  onCancelAudit,
  onRetryReviewer,
  onAskFinding,
  onToggleFixID,
  onSubmitFixPlan,
  onJumpToFinding,
  onJumpToFile,
}: ReviewAuditDrawerProps) {
  const [dismissedOpen, setDismissedOpen] = useState(false);

  const grouped = useMemo(
    () => (auditDetail ? groupFindingsByDuplicate(auditDetail.findings) : []),
    [auditDetail],
  );

  const { activeFindings, dismissedFindings } = useMemo(() => {
    const active: GroupedFinding[] = [];
    const dismissed: GroupedFinding[] = [];
    for (const g of grouped) {
      if (g.primary.triage_status === "dismissed") {
        dismissed.push(g);
      } else {
        active.push(g);
      }
    }
    const sortFn = (a: GroupedFinding, b: GroupedFinding) => {
      const sevDiff =
        (SEV_RANK[a.primary.severity] ?? 4) - (SEV_RANK[b.primary.severity] ?? 4);
      if (sevDiff !== 0) {
        return sevDiff;
      }
      return (a.primary.file_path ?? "").localeCompare(b.primary.file_path ?? "") ||
        a.primary.start_line - b.primary.start_line;
    };
    active.sort(sortFn);
    dismissed.sort(sortFn);
    return { activeFindings: active, dismissedFindings: dismissed };
  }, [grouped]);

  const rawCountsByReviewer = useMemo(() => {
    const counts = new Map<string, number>();
    for (const f of auditDetail?.findings ?? []) {
      counts.set(f.reviewer, (counts.get(f.reviewer) ?? 0) + 1);
    }
    return counts;
  }, [auditDetail]);

  useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") {
        return;
      }
      const target = e.target as HTMLElement | null;
      if (target?.tagName === "TEXTAREA" || (target?.tagName === "INPUT" && (target as HTMLInputElement).type !== "checkbox")) {
        return;
      }
      e.preventDefault();
      onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  const audit = auditDetail?.audit ?? null;
  const active = isActiveAuditStatus(audit?.status);
  const canSubmitFixPlan = Boolean(
    audit &&
      grouped.length > 0 &&
      (audit.status === "awaiting_human" ||
        (audit.status === "awaiting_triage" && agentStatus === "offline")),
  );
  const canRunDelta = revisionReady && currentRevision > 1;
  const selectedList = [...selectedFixIDs];

  return (
    <div className="audit-drawer-backdrop" onClick={onClose}>
      <aside
        className="audit-drawer"
        role="dialog"
        aria-modal="true"
        aria-label="AI Code Review"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="audit-drawer-header">
          <div className="audit-drawer-title-group">
            <Bot size={16} />
            <strong>AI Code Review</strong>
            {audit ? (
              <span className="mono-chip">
                {audit.mode === "delta" && audit.base_revision
                  ? `Delta Rev ${audit.base_revision} -> ${audit.revision}`
                  : `Full Rev ${audit.revision}`}
              </span>
            ) : null}
          </div>
          <div className="audit-drawer-header-actions">
            {workflowURL ? (
              <a
                href={workflowURL}
                target="_blank"
                rel="noopener noreferrer"
                className="btn-ghost btn-sm"
                title="Open workflow history in Temporal Web UI"
              >
                <span>Temporal</span>
                <ExternalLink size={12} />
              </a>
            ) : null}
            <button
              type="button"
              className="icon-btn"
              aria-label="Close AI review panel"
              onClick={onClose}
            >
              <X size={15} />
            </button>
          </div>
        </header>

        <div className="audit-drawer-controls">
          {audit ? (
            <span className={`audit-status-pill audit-status-pill--${audit.status}`}>
              {active ? <Loader2 size={11} className="spin" /> : null}
              <span>{AUDIT_STATUS_LABELS[audit.status] ?? audit.status}</span>
            </span>
          ) : (
            <span className="muted-copy">No AI review run yet.</span>
          )}

          <div className="audit-drawer-control-btns">
            {active ? (
              <button
                type="button"
                className="btn-ghost btn-sm"
                disabled={busyAction !== null}
                onClick={() => void onCancelAudit()}
              >
                <Square size={11} />
                <span>{busyAction === "cancel" ? "Cancelling..." : "Cancel"}</span>
              </button>
            ) : (
              <>
                {canRunDelta ? (
                  <button
                    type="button"
                    className="btn-primary btn-sm"
                    disabled={busyAction !== null}
                    onClick={() => void onStartAudit("delta")}
                  >
                    <Play size={11} />
                    <span>
                      {busyAction === "start-delta"
                        ? "Starting..."
                        : `Re-check delta (Rev ${currentRevision})`}
                    </span>
                  </button>
                ) : null}
                <button
                  type="button"
                  className={canRunDelta ? "btn-ghost btn-sm" : "btn-primary btn-sm"}
                  disabled={!revisionReady || busyAction !== null}
                  title={
                    revisionReady
                      ? `Run full AI review on Rev ${currentRevision}`
                      : "Wait until revision notes are saved before auditing"
                  }
                  onClick={() => void onStartAudit("full")}
                >
                  <Play size={11} />
                  <span>
                    {busyAction === "start-full"
                      ? "Starting..."
                      : audit
                        ? `Re-run full (Rev ${currentRevision})`
                        : "Run AI review"}
                  </span>
                </button>
              </>
            )}
          </div>
        </div>

        <div className="audit-drawer-body">
          {error ? <div className="banner-error">{error}</div> : null}

          {audit?.error_message ? (
            <div className="banner-warn">{audit.error_message}</div>
          ) : null}

          {auditDetail && auditDetail.runs.length > 0 ? (
            <div className="audit-runs-grid">
              {auditDetail.runs.map((run) => (
                <ReviewerRunCard
                  key={run.id}
                  run={run}
                  findingCount={rawCountsByReviewer.get(run.reviewer) ?? 0}
                  retrying={busyAction === `retry-${run.reviewer}`}
                  onRetry={() => void onRetryReviewer(run.reviewer)}
                />
              ))}
            </div>
          ) : null}

          {audit?.status === "awaiting_triage" ? (
            agentStatus === "offline" ? (
              <div className="banner-info">
                Main implementing agent is offline. You can inspect raw reviewer findings and approve fixes directly below.
              </div>
            ) : (
              <div className="banner-info">
                Reviewers finished. Waiting for the main implementing agent to verify likelihood, challenge weak findings, and deduplicate results.
              </div>
            )
          ) : null}

          {audit?.triage_summary_md ? (
            <div className="audit-triage-summary">
              <div className="audit-section-label">Main-agent triage summary</div>
              <MarkdownText text={audit.triage_summary_md} />
            </div>
          ) : null}

          {audit && grouped.length === 0 && !active ? (
            <div className="audit-empty-findings">
              <CheckCircle2 size={18} />
              <span>No findings reported by reviewers.</span>
            </div>
          ) : null}

          {activeFindings.length > 0 ? (
            <section className="audit-findings-section">
              <div className="audit-section-label">
                {audit?.status === "reviewing" || audit?.status === "awaiting_triage"
                  ? `Raw findings (${activeFindings.length})`
                  : `Confirmed findings (${activeFindings.length})`}
              </div>
              <div className="audit-findings-list">
                {activeFindings.map((g) => (
                  <DrawerFindingCard
                    key={g.primary.id}
                    grouped={g}
                    auditStatus={audit?.status}
                    allFiles={allFiles}
                    symbolIndex={symbolIndex}
                    checked={selectedFixIDs.has(g.primary.id)}
                    canToggle={canSubmitFixPlan}
                    canAsk={canAskAuditFinding(audit?.status, auditDetail?.runs, g.primary.reviewer)}
                    focused={focusedFindingID === g.primary.id}
                    theme={theme}
                    onToggleFixID={onToggleFixID}
                    onAskFinding={onAskFinding}
                    onJumpToFinding={onJumpToFinding}
                    onJumpToFile={onJumpToFile}
                  />
                ))}
              </div>
            </section>
          ) : null}

          {dismissedFindings.length > 0 ? (
            <section className="audit-findings-section">
              <button
                type="button"
                className="audit-dismissed-toggle"
                aria-expanded={dismissedOpen}
                onClick={() => setDismissedOpen((v) => !v)}
              >
                {dismissedOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>Dismissed by main agent ({dismissedFindings.length})</span>
                <span className="audit-dismissed-hint">Check any item to override</span>
              </button>
              {dismissedOpen ? (
                <div className="audit-findings-list">
                  {dismissedFindings.map((g) => (
                    <DrawerFindingCard
                      key={g.primary.id}
                      grouped={g}
                      auditStatus={audit?.status}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      checked={selectedFixIDs.has(g.primary.id)}
                      canToggle={canSubmitFixPlan}
                      canAsk={canAskAuditFinding(audit?.status, auditDetail?.runs, g.primary.reviewer)}
                      focused={focusedFindingID === g.primary.id}
                      theme={theme}
                      onToggleFixID={onToggleFixID}
                      onAskFinding={onAskFinding}
                      onJumpToFinding={onJumpToFinding}
                      onJumpToFile={onJumpToFile}
                    />
                  ))}
                </div>
              ) : null}
            </section>
          ) : null}
        </div>

        {canSubmitFixPlan ? (
          <footer className="audit-drawer-footer">
            <button
              type="button"
              className="btn-ghost"
              disabled={busyAction !== null}
              onClick={() => void onSubmitFixPlan([])}
            >
              No fixes needed
            </button>
            <button
              type="button"
              className="btn-primary"
              disabled={busyAction !== null || selectedList.length === 0}
              onClick={() => void onSubmitFixPlan(selectedList)}
            >
              {busyAction === "fix-plan"
                ? "Approving..."
                : `Approve selected fixes (${selectedList.length})`}
            </button>
          </footer>
        ) : null}
      </aside>
    </div>
  );
}
