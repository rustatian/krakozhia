import { useState } from "react";
import { CheckCircle2, MessageSquare, RotateCcw } from "lucide-react";
import type { ReviewCommentThread } from "../types";
import { CommentComposer } from "./CommentComposer";
import { MarkdownText } from "./MarkdownText";

interface CommentThreadCardProps {
  thread: ReviewCommentThread;
  currentRevision: number;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleStatus: (commentID: number, nextStatus: "resolved" | "open") => Promise<void>;
}

const STATUS_LABELS: Record<string, string> = {
  open: "Open",
  addressed: "Addressed by agent",
  resolved: "Resolved",
};

export function CommentThreadCard({
  thread,
  currentRevision,
  onReply,
  onToggleStatus,
}: CommentThreadCardProps) {
  const [replyOpen, setReplyOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showSnippet, setShowSnippet] = useState(
    thread.root.revision !== currentRevision && Boolean(thread.root.code_snippet),
  );

  const root = thread.root;
  const isResolved = root.status === "resolved";
  const lineLabel =
    root.side === "general"
      ? "General"
      : root.start_line === root.end_line
        ? `L${root.start_line}`
        : `L${root.start_line}-${root.end_line}`;

  async function handleReplySubmit(body: string) {
    setSubmitting(true);
    setError(null);
    try {
      await onReply(root.id, body);
      setReplyOpen(false);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save reply");
      throw err;
    } finally {
      setSubmitting(false);
    }
  }

  async function handleStatusToggle() {
    setSubmitting(true);
    setError(null);
    try {
      await onToggleStatus(root.id, isResolved ? "open" : "resolved");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update comment");
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div
      className={
        isResolved
          ? "thread-card thread-card--resolved"
          : root.status === "addressed"
            ? "thread-card thread-card--addressed"
            : "thread-card"
      }
    >
      <div className="thread-header">
        <div className="thread-meta">
          <span className="thread-author">
            {root.author === "agent" ? "Agent" : "You"}
          </span>
          <span className="thread-anchor">
            Rev {root.revision} · {lineLabel}
          </span>
          <span className={`thread-status thread-status--${root.status}`}>
            {STATUS_LABELS[root.status] ?? root.status}
          </span>
          {root.code_snippet ? (
            <button
              type="button"
              className="btn-link"
              onClick={() => setShowSnippet((v) => !v)}
            >
              {showSnippet ? "Hide snippet" : "Show snippet"}
            </button>
          ) : null}
        </div>
        <div className="thread-actions">
          <button
            type="button"
            className="btn-ghost btn-sm"
            onClick={() => setReplyOpen((v) => !v)}
            disabled={submitting}
          >
            <MessageSquare size={13} />
            <span>Reply</span>
          </button>
          <button
            type="button"
            className={isResolved ? "btn-ghost btn-sm" : "btn-resolve btn-sm"}
            onClick={() => void handleStatusToggle()}
            disabled={submitting}
          >
            {isResolved ? <RotateCcw size={13} /> : <CheckCircle2 size={13} />}
            <span>{isResolved ? "Reopen" : "Resolve"}</span>
          </button>
        </div>
      </div>

      {showSnippet && root.code_snippet ? (
        <pre className="thread-snippet">
          <code>{root.code_snippet}</code>
        </pre>
      ) : null}

      <MarkdownText text={root.body} className="thread-body" />

      {thread.replies.length > 0 ? (
        <div className="thread-replies">
          {thread.replies.map((reply) => (
            <div key={reply.id} className="thread-reply">
              <div className="thread-reply-meta">
                <span className="thread-author">
                  {reply.author === "agent" ? "Agent" : "You"}
                </span>
                <span className="thread-anchor">Rev {reply.revision}</span>
              </div>
              <MarkdownText text={reply.body} className="thread-body" />
            </div>
          ))}
        </div>
      ) : null}

      {error && !replyOpen ? <div className="inline-error">{error}</div> : null}

      {replyOpen ? (
        <div className="thread-reply-composer">
          <CommentComposer
            label={`Reply to ${lineLabel}`}
            placeholder="Write a reply..."
            submitLabel="Reply"
            submitting={submitting}
            error={error}
            onSubmit={handleReplySubmit}
            onCancel={() => {
              setReplyOpen(false);
              setError(null);
            }}
          />
        </div>
      ) : null}
    </div>
  );
}
