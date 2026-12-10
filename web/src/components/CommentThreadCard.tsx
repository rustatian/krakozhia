import { useMemo, useState } from "react";
import { Bot, CheckCircle2, MessageSquare, RotateCcw, User } from "lucide-react";
import { extractInlineCodeRefs, type SymbolDeclaration } from "../lib/reviewUtils";
import type { ReviewComment, ReviewCommentThread, ReviewFile } from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { MarkdownText } from "./MarkdownText";

interface CommentThreadCardProps {
  thread: ReviewCommentThread;
  currentRevision: number;
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  agentReplying?: boolean;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleStatus: (commentID: number, nextStatus: "resolved" | "open") => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
}

const STATUS_LABELS: Record<string, string> = {
  open: "Open",
  addressed: "Addressed by agent",
  resolved: "Resolved",
};

function AuthorBadge({ author }: { author: "human" | "agent" }) {
  return (
    <span className={author === "agent" ? "author-badge author-badge--agent" : "author-badge author-badge--human"}>
      {author === "agent" ? <Bot size={11} /> : <User size={11} />}
      <span>{author === "agent" ? "Agent" : "You"}</span>
    </span>
  );
}

function ReplyTurn({
  reply,
  allFiles,
  currentFilePath,
  symbolIndex,
  theme,
  onJumpToFile,
}: {
  reply: ReviewComment;
  allFiles: ReviewFile[];
  currentFilePath?: string;
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}) {
  const refs = useMemo(
    () =>
      extractInlineCodeRefs(reply.body, allFiles, reply.references, {
        currentFilePath,
        symbolIndex,
      }),
    [reply.body, allFiles, reply.references, currentFilePath, symbolIndex],
  );
  return (
    <div
      className={
        reply.author === "agent"
          ? "thread-turn thread-turn--agent"
          : "thread-turn thread-turn--human"
      }
    >
      <div className="thread-reply-meta">
        <AuthorBadge author={reply.author} />
        <span className="thread-anchor">Rev {reply.revision}</span>
      </div>
      <MarkdownText text={reply.body} className="thread-body" />
      <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
    </div>
  );
}

export function CommentThreadCard({
  thread,
  currentRevision,
  allFiles,
  symbolIndex,
  theme = "dark",
  agentReplying = false,
  onReply,
  onToggleStatus,
  onJumpToFile,
}: CommentThreadCardProps) {
  const [replyOpen, setReplyOpen] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showSnippet, setShowSnippet] = useState(
    thread.root.revision !== currentRevision && Boolean(thread.root.code_snippet),
  );

  const root = thread.root;
  const isResolved = root.status === "resolved";
  const lastAuthor =
    thread.replies.length > 0
      ? thread.replies[thread.replies.length - 1].author
      : root.author;
  const showTyping = agentReplying && !isResolved && lastAuthor === "human";

  const rootRefs = useMemo(
    () =>
      extractInlineCodeRefs(root.body, allFiles, root.references, {
        currentFilePath: root.file_path || undefined,
        symbolIndex,
      }),
    [root.body, allFiles, root.references, root.file_path, symbolIndex],
  );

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
      <div
        className={
          root.author === "agent"
            ? "thread-turn thread-turn--agent"
            : "thread-turn thread-turn--human"
        }
      >
        <div className="thread-header">
          <div className="thread-meta">
            <AuthorBadge author={root.author} />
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
        <CodeReferenceChips refs={rootRefs} theme={theme} onJumpToFile={onJumpToFile} />
      </div>

      {thread.replies.length > 0 || showTyping ? (
        <div className="thread-replies">
          {thread.replies.map((reply) => (
            <ReplyTurn
              key={reply.id}
              reply={reply}
              allFiles={allFiles}
              currentFilePath={root.file_path || undefined}
              symbolIndex={symbolIndex}
              theme={theme}
              onJumpToFile={onJumpToFile}
            />
          ))}
          {showTyping ? (
            <div
              className="thread-turn thread-turn--agent thread-reply--typing"
              role="status"
              aria-live="polite"
            >
              <div className="thread-reply-meta">
                <AuthorBadge author="agent" />
                <span className="typing-label">Responding</span>
                <span className="typing-dots" aria-hidden="true">
                  <span />
                  <span />
                  <span />
                </span>
              </div>
            </div>
          ) : null}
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
