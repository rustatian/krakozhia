import { useState, type FormEvent, type KeyboardEvent } from "react";

interface CommentComposerProps {
  label: string;
  placeholder?: string;
  submitLabel?: string;
  submitting: boolean;
  error: string | null;
  onSubmit: (body: string) => Promise<void>;
  onCancel: () => void;
}

export function CommentComposer({
  label,
  placeholder = "Write a review comment...",
  submitLabel = "Post comment",
  submitting,
  error,
  onSubmit,
  onCancel,
}: CommentComposerProps) {
  const [body, setBody] = useState("");

  async function submitDraft() {
    const trimmed = body.trim();
    if (!trimmed || submitting) {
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
    <form className="comment-composer" onSubmit={handleSubmit}>
      <div className="composer-header">
        <span className="composer-target">{label}</span>
        <span className="composer-hint">Ctrl+Enter to submit</span>
      </div>
      <textarea
        autoFocus
        rows={3}
        className="composer-textarea"
        placeholder={placeholder}
        value={body}
        onChange={(e) => setBody(e.target.value)}
        onKeyDown={handleKeyDown}
        disabled={submitting}
      />
      {error ? <div className="inline-error">{error}</div> : null}
      <div className="composer-actions">
        <button
          type="button"
          className="btn-ghost"
          onClick={onCancel}
          disabled={submitting}
        >
          Cancel
        </button>
        <button
          type="submit"
          className="btn-primary"
          disabled={submitting || body.trim() === ""}
        >
          {submitting ? "Saving..." : submitLabel}
        </button>
      </div>
    </form>
  );
}
