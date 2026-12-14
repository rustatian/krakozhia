import { useMemo, useState } from "react";
import {
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  MessageSquare,
  RotateCcw,
  User,
} from "lucide-react";
import {
  extractInlineCodeRefs,
  formatThreadReplyCount,
  shouldFoldThreadByDefault,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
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
  revisionLabelPrefix?: string;
  agentReplying?: boolean;
  hideStatusAction?: boolean;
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
  revisionLabelPrefix = "Rev",
  showReplyAction,
  replyDisabled,
  onToggleReply,
  onJumpToFile,
}: {
  reply: ReviewComment;
  allFiles: ReviewFile[];
  currentFilePath?: string;
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  revisionLabelPrefix?: string;
  showReplyAction?: boolean;
  replyDisabled?: boolean;
  onToggleReply?: () => void;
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
        <span className="thread-anchor">
          {revisionLabelPrefix} {reply.revision}
        </span>
        {showReplyAction && onToggleReply ? (
          <button
            type="button"
            className="btn-ghost btn-sm thread-reply-btn"
            onClick={onToggleReply}
            disabled={replyDisabled}
          >
            <MessageSquare size={13} />
            <span>Reply</span>
          </button>
        ) : null}
      </div>
      <MarkdownText
        text={reply.body}
        className="thread-body"
        normalizeNamespaces={reply.author === "agent"}
      />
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
  revisionLabelPrefix = "Rev",
  agentReplying = false,
  hideStatusAction = false,
  onReply,
  onToggleStatus,
  onJumpToFile,
}: CommentThreadCardProps) {
  const [folded, setFolded] = useState(() =>
    shouldFoldThreadByDefault(thread.root.status),
  );
  const [prevStatus, setPrevStatus] = useState(thread.root.status);
  const [replyOpen, setReplyOpen] = useState(false);
  if (thread.root.status !== prevStatus) {
    setPrevStatus(thread.root.status);
    setFolded(shouldFoldThreadByDefault(thread.root.status));
    if (thread.root.status === "resolved") {
      setReplyOpen(false);
    }
  }
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showSnippet, setShowSnippet] = useState(
    thread.root.revision !== currentRevision && Boolean(thread.root.code_snippet),
  );

  const root = thread.root;
  const isResolved = root.status === "resolved";
  const showHeaderReply = !isResolved && (thread.replies.length === 0 || folded);
  const replyComposerVisible = !isResolved && !folded && replyOpen;
  const replyCountLabel = formatThreadReplyCount(thread.replies.length);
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

  function handleToggleReply() {
    if (folded) {
      setFolded(false);
      setReplyOpen(true);
    } else {
      setReplyOpen((v) => !v);
    }
    setError(null);
  }

  async function handleStatusToggle() {
    setSubmitting(true);
    setError(null);
    try {
      const nextStatus = isResolved ? "open" : "resolved";
      await onToggleStatus(root.id, nextStatus);
      setFolded(shouldFoldThreadByDefault(nextStatus));
      if (!isResolved) {
        setReplyOpen(false);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update comment");
    } finally {
      setSubmitting(false);
    }
  }

  const cardClass = [
    "thread-card",
    isResolved
      ? "thread-card--resolved"
      : root.status === "addressed"
        ? "thread-card--addressed"
        : "",
    folded ? "thread-card--folded" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={cardClass}>
      <div
        className={
          root.author === "agent"
            ? "thread-turn thread-turn--agent"
            : "thread-turn thread-turn--human"
        }
      >
        <div className="thread-header">
          <div className="thread-meta">
            <button
              type="button"
              className="thread-fold-btn"
              aria-expanded={!folded}
              aria-label={folded ? "Expand comment thread" : "Collapse comment thread"}
              onClick={() => setFolded((v) => !v)}
            >
              {folded ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
            </button>
            <AuthorBadge author={root.author} />
            <span className="thread-anchor">
              {revisionLabelPrefix} {root.revision} · {lineLabel}
            </span>
            <span className={`thread-status thread-status--${root.status}`}>
              {STATUS_LABELS[root.status] ?? root.status}
            </span>
            {replyCountLabel ? (
              <span className="thread-reply-count">{replyCountLabel}</span>
            ) : null}
            {!folded && root.code_snippet ? (
              <button
                type="button"
                className="btn-link"
                onClick={() => setShowSnippet((v) => !v)}
              >
                {showSnippet ? "Hide snippet" : "Show snippet"}
              </button>
            ) : null}
          </div>
          {showHeaderReply || !hideStatusAction ? (
            <div className="thread-actions">
              {showHeaderReply ? (
                <button
                  type="button"
                  className="btn-ghost btn-sm"
                  onClick={handleToggleReply}
                  disabled={submitting}
                >
                  <MessageSquare size={13} />
                  <span>Reply</span>
                </button>
              ) : null}
              {!hideStatusAction ? (
                <button
                  type="button"
                  className={isResolved ? "btn-ghost btn-sm" : "btn-resolve btn-sm"}
                  onClick={() => void handleStatusToggle()}
                  disabled={submitting}
                >
                  {isResolved ? <RotateCcw size={13} /> : <CheckCircle2 size={13} />}
                  <span>{isResolved ? "Reopen" : "Resolve"}</span>
                </button>
              ) : null}
            </div>
          ) : null}
        </div>

        {!folded && showSnippet && root.code_snippet ? (
          <pre className="thread-snippet">
            <code>{root.code_snippet}</code>
          </pre>
        ) : null}

        {!folded ? (
          <>
            <MarkdownText
              text={root.body}
              className="thread-body"
              normalizeNamespaces={root.author === "agent"}
            />
            <CodeReferenceChips refs={rootRefs} theme={theme} onJumpToFile={onJumpToFile} />
          </>
        ) : null}
      </div>

      {!folded && (thread.replies.length > 0 || showTyping) ? (
        <div className="thread-replies">
          {thread.replies.map((reply, idx) => (
            <ReplyTurn
              key={reply.id}
              reply={reply}
              allFiles={allFiles}
              currentFilePath={root.file_path || undefined}
              symbolIndex={symbolIndex}
              theme={theme}
              revisionLabelPrefix={revisionLabelPrefix}
              showReplyAction={!isResolved && idx === thread.replies.length - 1}
              replyDisabled={submitting}
              onToggleReply={handleToggleReply}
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

      {error && !replyComposerVisible ? <div className="inline-error">{error}</div> : null}

      {replyComposerVisible ? (
        <div className="thread-reply-composer">
          <CommentComposer
            compact
            rows={2}
            placeholder={
              lastAuthor === "agent" ? "Reply to agent..." : "Add a follow-up..."
            }
            submitLabel="Send"
            submittingLabel="Sending..."
            hint="Ctrl+Enter to send"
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
