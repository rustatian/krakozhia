import { CheckCircle2, Loader2, Send } from "lucide-react";
import type { ReviewAuditStatus } from "../types";
import { btnGhostSm, btnPrimarySm } from "./ui";

interface FixQueueBarProps {
  auditStatus: ReviewAuditStatus;
  canSubmit: boolean;
  queuedCount: number;
  confirmedCount: number;
  dismissedCount: number;
  fixedCount: number;
  submitting: boolean;
  busy?: boolean;
  onSubmitFixQueue: (approveQueued: boolean) => Promise<void>;
}

export function FixQueueBar({
  auditStatus,
  canSubmit,
  queuedCount,
  confirmedCount,
  dismissedCount,
  fixedCount,
  submitting,
  busy = false,
  onSubmitFixQueue,
}: FixQueueBarProps) {
  const isFixing = auditStatus === "fixes_approved";
  const actionsDisabled = submitting || busy;

  if (!canSubmit && !isFixing) {
    return null;
  }

  return (
    <div
      className="sticky bottom-4 z-20 mx-auto mt-6 max-w-3xl px-2"
      role="region"
      aria-label="Fix queue"
    >
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)]/95 px-4 py-2.5 shadow-2xl backdrop-blur-md">
        <div className="flex flex-wrap items-center gap-2.5 text-[13px]">
          <span
            className={[
              "h-2 w-2 rounded-full",
              isFixing
                ? "bg-amber-400 animate-pulse"
                : queuedCount > 0
                  ? "bg-emerald-500"
                  : "bg-zinc-500",
            ].join(" ")}
            aria-hidden="true"
          />
          {isFixing ? (
            <span className="font-medium text-[var(--text-primary)]">
              Fix queue sent to main agent ({queuedCount} queued, {fixedCount} fixed)
            </span>
          ) : (
            <span className="font-medium text-[var(--text-primary)] tabular-nums">
              {queuedCount} {queuedCount === 1 ? "finding" : "findings"} in fix queue
            </span>
          )}
          <span className="text-xs text-[var(--text-muted)] tabular-nums">
            {confirmedCount} confirmed · {dismissedCount} dismissed
          </span>
        </div>

        {canSubmit ? (
          <div className="flex items-center gap-2">
            <button
              type="button"
              className={btnGhostSm}
              disabled={actionsDisabled}
              onClick={() => void onSubmitFixQueue(false)}
            >
              <CheckCircle2 size={13} />
              <span>No fixes needed</span>
            </button>
            <button
              type="button"
              className={btnPrimarySm}
              disabled={actionsDisabled || queuedCount === 0}
              onClick={() => void onSubmitFixQueue(true)}
            >
              {submitting ? (
                <Loader2 size={13} className="animate-spin" />
              ) : (
                <Send size={13} />
              )}
              <span>
                {submitting ? "Sending..." : `Approve fix queue (${queuedCount})`}
              </span>
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
