import { useState, type FormEvent, type KeyboardEvent } from "react";
import { btnGhost, btnGhostSm, btnPrimary, btnPrimarySm, textareaCls } from "./ui";

interface CommentComposerProps {
  label?: string;
  placeholder?: string;
  submitLabel?: string;
  submittingLabel?: string;
  hint?: string;
  rows?: number;
  compact?: boolean;
  submitting: boolean;
  submitDisabled?: boolean;
  disabledNotice?: string;
  error: string | null;
  value?: string;
  onChange?: (body: string) => void;
  onSubmit: (body: string) => Promise<void>;
  onCancel: () => void;
}

export function CommentComposer({
  label,
  placeholder = "Write a question or comment...",
  submitLabel = "Post comment",
  submittingLabel = "Saving...",
  hint = "Ctrl+Enter to submit",
  rows = 3,
  compact = false,
  submitting,
  submitDisabled = false,
  disabledNotice,
  error,
  value,
  onChange,
  onSubmit,
  onCancel,
}: CommentComposerProps) {
  const [internalBody, setInternalBody] = useState("");
  const controlled = value !== undefined;
  const body = controlled ? value : internalBody;

  function setBody(next: string) {
    if (!controlled) {
      setInternalBody(next);
    }
    onChange?.(next);
  }

  async function submitDraft() {
    const trimmed = body.trim();
    if (!trimmed || submitting || submitDisabled) {
      return;
    }
    try {
      await onSubmit(trimmed);
      setBody("");
    } catch {
      // Parent displays the failure via error prop while preserving draft text.
    }
  }

  function handleSubmit(e: FormEvent) {
    e.preventDefault();
    void submitDraft();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
      e.preventDefault();
      void submitDraft();
    } else if (e.key === "Escape") {
      e.preventDefault();
      onCancel();
    }
  }

  return (
    <form
      className={[
        "rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-surface)]",
        compact ? "p-2.5 space-y-2" : "p-3 space-y-2.5",
      ].join(" ")}
      onSubmit={handleSubmit}
    >
      {!compact && label ? (
        <div className="flex items-center justify-between gap-2 text-xs">
          <span className="font-mono font-medium text-[var(--text-primary)]">{label}</span>
          <span className="text-[var(--text-muted)]">{hint}</span>
        </div>
      ) : null}

      <textarea
        autoFocus
        rows={rows}
        className={textareaCls}
        placeholder={placeholder}
        value={body}
        onChange={(e) => setBody(e.target.value)}
        onKeyDown={handleKeyDown}
        disabled={submitting}
      />

      {disabledNotice ? (
        <div
          className="rounded-md border border-[var(--accent-amber-border)] bg-[var(--accent-amber-bg)] px-2.5 py-1.5 text-xs text-[var(--accent-amber-text)]"
          role="status"
        >
          {disabledNotice}
        </div>
      ) : null}

      {error ? (
        <div className="rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-2.5 py-1.5 text-xs text-[var(--accent-rose-text)]">
          {error}
        </div>
      ) : null}

      <div className="flex items-center justify-end gap-2">
        {compact ? (
          <span className="mr-auto text-[11px] text-[var(--text-muted)]">{hint}</span>
        ) : null}
        <button
          type="button"
          className={compact ? btnGhostSm : btnGhost}
          onClick={onCancel}
          disabled={submitting}
        >
          Cancel
        </button>
        <button
          type="submit"
          className={compact ? btnPrimarySm : btnPrimary}
          disabled={submitting || submitDisabled || body.trim() === ""}
        >
          {submitting ? submittingLabel : submitLabel}
        </button>
      </div>
    </form>
  );
}
