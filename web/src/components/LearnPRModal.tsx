import { useEffect, useState, type FormEvent } from "react";
import { GraduationCap, X } from "lucide-react";
import { requestTutorialFromReview } from "../api";
import { btnGhost, btnPrimary, textareaCls } from "./ui";

interface LearnPRModalProps {
  reviewID: string;
  reviewTitle: string;
  project: string;
  onClose: () => void;
  onCreated: (tutorialID: string) => void;
}

export function LearnPRModal({
  reviewID,
  reviewTitle,
  project,
  onClose,
  onCreated,
}: LearnPRModalProps) {
  const [focusPrompt, setFocusPrompt] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key === "Escape" && !submitting) {
        onClose();
      }
    }
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [onClose, submitting]);

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    setSubmitting(true);
    setError(null);
    try {
      const created = await requestTutorialFromReview(reviewID, focusPrompt.trim());
      onCreated(created.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to queue tutorial generation");
      setSubmitting(false);
    }
  }

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/65 p-4 backdrop-blur-xs"
      role="presentation"
      onClick={() => {
        if (!submitting) {
          onClose();
        }
      }}
    >
      <div
        className="w-full max-w-lg overflow-hidden rounded-xl border border-[var(--border-strong)] bg-[var(--bg-surface)] shadow-2xl"
        role="dialog"
        aria-modal="true"
        aria-labelledby="learn-pr-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-4 py-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-[var(--text-primary)]">
            <GraduationCap size={16} className="text-[var(--accent-emerald-text)]" />
            <h2 id="learn-pr-modal-title">Learn this PR</h2>
          </div>
          <button
            type="button"
            className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
            onClick={onClose}
            disabled={submitting}
            aria-label="Close modal"
          >
            <X size={15} />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="p-4 space-y-4">
          <p className="text-[13px] text-[var(--text-secondary)] leading-relaxed">
            Generate a standalone guided tutorial for{" "}
            <strong className="font-semibold text-[var(--text-primary)]">{reviewTitle}</strong>{" "}
            <span className="font-mono text-xs text-[var(--text-muted)]">({project})</span>. Your
            workstation worker builds, tests, and publishes each step.
          </p>

          <label className="block space-y-1.5">
            <span className="block text-xs font-medium text-[var(--text-secondary)]">
              Focus or scope (optional)
            </span>
            <textarea
              rows={3}
              className={textareaCls}
              placeholder="Leave blank for the default core concepts walkthrough, or narrow the focus."
              value={focusPrompt}
              onChange={(e) => setFocusPrompt(e.target.value)}
              disabled={submitting}
            />
          </label>

          {error ? (
            <div className="rounded-md border border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3 py-2 text-xs text-[var(--accent-rose-text)]">
              {error}
            </div>
          ) : null}

          <div className="flex items-center justify-end gap-2 pt-1">
            <button type="button" className={btnGhost} onClick={onClose} disabled={submitting}>
              Cancel
            </button>
            <button type="submit" className={btnPrimary} disabled={submitting}>
              {submitting ? "Queueing..." : "Generate tutorial"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
