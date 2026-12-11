import type { ReactNode } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { summarizeCommentThreads } from "../lib/reviewUtils";
import type { ReviewCommentThread } from "../types";

interface CommentSectionProps {
  title: string;
  threads: Pick<ReviewCommentThread, "root">[];
  folded: boolean;
  onToggle: () => void;
  variant?: "overview" | "file";
  children: ReactNode;
}

export function CommentSection({
  title,
  threads,
  folded,
  onToggle,
  variant = "overview",
  children,
}: CommentSectionProps) {
  const summary = summarizeCommentThreads(threads);

  return (
    <section
      className={
        variant === "file"
          ? "comment-section comment-section--file"
          : "comment-section"
      }
    >
      <button
        type="button"
        className="comment-section-toggle"
        aria-expanded={!folded}
        onClick={onToggle}
      >
        <span className="comment-section-toggle-left">
          {folded ? <ChevronRight size={14} /> : <ChevronDown size={14} />}
          <span className="comment-section-title">{title}</span>
        </span>
        <span className="comment-section-counts">
          <span className="comment-section-pill comment-section-pill--total">
            {summary.total}
          </span>
          {summary.open > 0 ? (
            <span className="comment-section-pill comment-section-pill--open">
              {summary.open} open
            </span>
          ) : null}
          {summary.addressed > 0 ? (
            <span className="comment-section-pill comment-section-pill--addressed">
              {summary.addressed} addressed
            </span>
          ) : null}
          {summary.resolved > 0 ? (
            <span className="comment-section-pill comment-section-pill--resolved">
              {summary.resolved} resolved
            </span>
          ) : null}
        </span>
      </button>
      {!folded ? children : null}
    </section>
  );
}
