import { useState, type FormEvent, type KeyboardEvent } from "react";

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
  onSubmit: (body: string) => Promise<void>;
  onCancel: () => void;
}

export function CommentComposer({
  label,
  placeholder = "Write a review comment...",
  submitLabel = "Post comment",
  submittingLabel = "Saving...",
  hint = "Ctrl+Enter to submit",
  rows = 3,
  compact = false,
  submitting,
  submitDisabled = false,
  disabledNotice,
  error,
  onSubmit,
  onCancel,
}: CommentComposerProps) {
  const [body, setBody] = useState("");

  async function submitDraft() {
    const trimmed = body.trim();
    if (!trimmed || submitting || submitDisabled) {
      return;
    }
    try {
      await onSubmit(trimmed);
      setBody("");
    } catch {
      // The parent component displays the failure message through the error prop.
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
      className={compact ? "comment-composer comment-composer--compact" : "comment-composer"}
      onSubmit={handleSubmit}
    >
      {!compact && label ? (
        <div className="composer-header">
          <span className="composer-target">{label}</span>
          <span className="composer-hint">{hint}</span>
        </div>
      ) : null}
      <textarea
        autoFocus
        rows={rows}
        className="composer-textarea"
        placeholder={placeholder}
        value={body}
        onChange={(e) => setBody(e.target.value)}
        onKeyDown={handleKeyDown}
        disabled={submitting}
      />
      {disabledNotice ? (
        <div className="inline-notice" role="status">
          {disabledNotice}
        </div>
      ) : null}
      {error ? <div className="inline-error">{error}</div> : null}
      <div className="composer-actions">
        {compact ? <span className="composer-hint">{hint}</span> : null}
        <button
          type="button"
          className={compact ? "btn-ghost btn-sm" : "btn-ghost"}
          onClick={onCancel}
          disabled={submitting}
        >
          Cancel
        </button>
        <button
          type="submit"
          className={compact ? "btn-primary btn-sm" : "btn-primary"}
          disabled={submitting || submitDisabled || body.trim() === ""}
        >
          {submitting ? submittingLabel : submitLabel}
        </button>
      </div>
    </form>
  );
}
