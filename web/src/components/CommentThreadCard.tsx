import { useMemo, useState } from "react";
import {
  Bot,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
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
import { btnEmeraldSm, btnGhostSm, tonePill } from "./ui";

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
  addressed: "Addressed",
  resolved: "Resolved",
};

function AuthorBadge({ author }: { author: "human" | "agent" }) {
  return (
    <span className={tonePill(author === "agent" ? "emerald" : "neutral")}>
      {author === "agent" ? <Bot size={11} /> : <User size={11} />}
      <span>{author === "agent" ? "Main agent" : "You"}</span>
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
    <div className="border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/50 px-3.5 py-2.5 space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <AuthorBadge author={reply.author} />
          <span className="font-mono text-[11px] text-[var(--text-muted)]">
            {revisionLabelPrefix} {reply.revision}
          </span>
        </div>
        {showReplyAction && onToggleReply ? (
          <button
            type="button"
            className={btnGhostSm}
            onClick={onToggleReply}
            disabled={replyDisabled}
          >
            <MessageSquare size={12} />
            <span>Reply</span>
          </button>
        ) : null}
      </div>
      <MarkdownText text={reply.body} normalizeNamespaces={reply.author === "agent"} />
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
  const [folded, setFolded] = useState(() => shouldFoldThreadByDefault(thread.root.status));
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

  return (
    <div
      className={[
        "overflow-hidden rounded-lg border",
        isResolved
          ? "border-[var(--border-subtle)] bg-[var(--bg-canvas)]/70"
          : "border-[var(--border-strong)] bg-[var(--bg-surface)]",
      ].join(" ")}
    >
      <div className="px-3.5 py-2.5 space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
              aria-expanded={!folded}
              aria-label={folded ? "Expand comment thread" : "Collapse comment thread"}
              onClick={() => setFolded((v) => !v)}
            >
              {folded ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
            </button>
            <AuthorBadge author={root.author} />
            <span className="font-mono text-[11px] text-[var(--text-muted)]">
              {revisionLabelPrefix} {root.revision} · {lineLabel}
            </span>
            <span
              className={tonePill(
                isResolved ? "emerald" : root.status === "addressed" ? "sky" : "amber",
              )}
            >
              {STATUS_LABELS[root.status] ?? root.status}
            </span>
            {replyCountLabel ? (
              <span className="text-[11px] text-[var(--text-muted)]">{replyCountLabel}</span>
            ) : null}
            {!folded && root.code_snippet ? (
              <button
                type="button"
                className="text-xs text-[var(--accent-emerald-text)] hover:underline"
                onClick={() => setShowSnippet((v) => !v)}
              >
                {showSnippet ? "Hide snippet" : "Show snippet"}
              </button>
            ) : null}
          </div>

          {showHeaderReply || !hideStatusAction ? (
            <div className="flex items-center gap-1.5">
              {showHeaderReply ? (
                <button
                  type="button"
                  className={btnGhostSm}
                  onClick={handleToggleReply}
                  disabled={submitting}
                >
                  <MessageSquare size={12} />
                  <span>Reply</span>
                </button>
              ) : null}
              {!hideStatusAction ? (
                <button
                  type="button"
                  className={isResolved ? btnGhostSm : btnEmeraldSm}
                  onClick={() => void handleStatusToggle()}
                  disabled={submitting}
                >
                  {isResolved ? <RotateCcw size={12} /> : <CheckCircle2 size={12} />}
                  <span>{isResolved ? "Reopen" : "Resolve"}</span>
                </button>
              ) : null}
            </div>
          ) : null}
        </div>

        {!folded && showSnippet && root.code_snippet ? (
          <pre className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-2.5 font-mono text-xs overflow-x-auto">
            <code>{root.code_snippet}</code>
          </pre>
        ) : null}

        {!folded ? (
          <>
            <MarkdownText text={root.body} normalizeNamespaces={root.author === "agent"} />
            <CodeReferenceChips refs={rootRefs} theme={theme} onJumpToFile={onJumpToFile} />
          </>
        ) : null}
      </div>

      {!folded && (thread.replies.length > 0 || showTyping) ? (
        <div>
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
              className="flex items-center gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)]/50 px-3.5 py-2 text-xs text-[var(--text-secondary)]"
              role="status"
              aria-live="polite"
            >
              <Loader2 size={12} className="animate-spin text-[var(--accent-emerald-text)]" />
              <span>Main agent is responding...</span>
            </div>
          ) : null}
        </div>
      ) : null}

      {error && !replyComposerVisible ? (
        <div className="border-t border-[var(--accent-rose-border)] bg-[var(--accent-rose-bg)] px-3.5 py-2 text-xs text-[var(--accent-rose-text)]">
          {error}
        </div>
      ) : null}

      {replyComposerVisible ? (
        <div className="border-t border-[var(--border-subtle)] p-2.5 bg-[var(--bg-canvas)]/40">
          <CommentComposer
            compact
            rows={2}
            placeholder={lastAuthor === "agent" ? "Reply to agent..." : "Add a follow-up..."}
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
