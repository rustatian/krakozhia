import { useEffect, useState, type FormEvent } from "react";
import { GraduationCap, X } from "lucide-react";
import { requestTutorialFromReview } from "../api";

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
      className="modal-backdrop"
      role="presentation"
      onClick={() => {
        if (!submitting) {
          onClose();
        }
      }}
    >
      <div
        className="modal-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="learn-pr-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-head">
          <div className="modal-title-group">
            <GraduationCap size={16} />
            <h2 id="learn-pr-modal-title">Learn this PR</h2>
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            disabled={submitting}
            aria-label="Close modal"
          >
            <X size={15} />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="modal-body">
          <p className="modal-desc">
            Generate a standalone 20-30% guided tutorial for{" "}
            <strong className="modal-strong">{reviewTitle}</strong>{" "}
            <span className="modal-project">({project})</span>. Your workstation worker builds,
            compiles, tests, and publishes each step from project initialization through verification.
          </p>

          <label className="modal-field">
            <span className="modal-label">Focus / scope (optional)</span>
            <textarea
              rows={3}
              className="composer-input"
              placeholder="Leave blank for the default 20-30% core concepts walkthrough, or narrow the focus (for example: focus on VFS lookup and C stream hooks)."
              value={focusPrompt}
              onChange={(e) => setFocusPrompt(e.target.value)}
              disabled={submitting}
            />
          </label>

          {error ? <div className="inline-error">{error}</div> : null}

          <div className="modal-actions">
            <button
              type="button"
              className="btn-ghost"
              onClick={onClose}
              disabled={submitting}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="btn-primary"
              disabled={submitting}
            >
              {submitting ? "Queueing..." : "Generate tutorial"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
