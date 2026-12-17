import type { ReactNode } from "react";
import { ChevronDown, ChevronRight, MessageSquare } from "lucide-react";
import { tonePill } from "./ui";

interface CommentSectionProps {
  title: string;
  openCount: number;
  addressedCount?: number;
  totalCount: number;
  folded: boolean;
  onToggleFolded: () => void;
  actions?: ReactNode;
  children: ReactNode;
}

export function CommentSection({
  title,
  openCount,
  addressedCount = 0,
  totalCount,
  folded,
  onToggleFolded,
  actions,
  children,
}: CommentSectionProps) {
  const statusTone = openCount > 0 ? "amber" : addressedCount > 0 ? "sky" : "emerald";
  const statusLabel =
    openCount > 0
      ? addressedCount > 0
        ? `${openCount} open · ${addressedCount} addressed · ${totalCount}`
        : `${openCount} open · ${totalCount}`
      : addressedCount > 0
        ? `${addressedCount} addressed · ${totalCount}`
        : `${totalCount} resolved`;

  return (
    <section className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)]">
      <div className="flex items-center justify-between gap-2 px-3.5 py-2.5">
        <button
          type="button"
          className="flex items-center gap-2 text-left text-[13px] font-medium text-[var(--text-primary)] hover:opacity-90 transition-opacity duration-150"
          aria-expanded={!folded}
          onClick={onToggleFolded}
        >
          {folded ? (
            <ChevronRight size={14} className="text-[var(--text-muted)]" />
          ) : (
            <ChevronDown size={14} className="text-[var(--text-muted)]" />
          )}
          <MessageSquare size={14} className="text-[var(--text-muted)]" />
          <span>{title}</span>
          {totalCount > 0 ? <span className={tonePill(statusTone)}>{statusLabel}</span> : null}
        </button>
        {actions ? <div className="flex items-center gap-2">{actions}</div> : null}
      </div>
      {!folded ? (
        <div className="border-t border-[var(--border-subtle)] p-3.5 space-y-3">{children}</div>
      ) : null}
    </section>
  );
}
