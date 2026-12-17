import { Fragment, useMemo, useState } from "react";
import { Eye, EyeOff, MessageSquarePlus } from "lucide-react";
import { tokenStyle, useHighlightedLines } from "../lib/highlight";
import {
  extractInlineCodeRefs,
  type SymbolDeclaration,
} from "../lib/reviewUtils";
import {
  normalizeTutorialNoteCategoryLabel,
  sliceFileLines,
  toReviewCommentThread,
} from "../lib/tutorialUtils";
import type {
  ReviewFile,
  TutorialCommentThread,
  TutorialFile,
  TutorialNote,
  TutorialSection,
} from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { MarkdownText } from "./MarkdownText";
import { btnGhostSm, tonePill } from "./ui";

interface TutorialCodeSliceProps {
  section: TutorialSection;
  file: TutorialFile | null;
  notes: TutorialNote[];
  threads: TutorialCommentThread[];
  allFiles: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme: "dark" | "light";
  buildMode: boolean;
  replyingCommentID: number;
  onCreateQuestion: (
    filePath: string,
    startLine: number,
    endLine: number,
    body: string,
  ) => Promise<void>;
  onReply: (parentID: number, body: string) => Promise<void>;
  onToggleCommentStatus: (
    commentID: number,
    nextStatus: "resolved" | "open",
  ) => Promise<void>;
  onJumpToFile?: (filePath: string) => void;
}

export function TutorialCodeSlice({
  section,
  file,
  notes,
  threads,
  allFiles,
  symbolIndex,
  theme,
  buildMode,
  replyingCommentID,
  onCreateQuestion,
  onReply,
  onToggleCommentStatus,
  onJumpToFile,
}: TutorialCodeSliceProps) {
  const [revealed, setRevealed] = useState(false);
  const [selection, setSelection] = useState<{ start: number; end: number } | null>(
    null,
  );
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const filePath = section.file_path ?? "";
  const startLine = section.start_line ?? 0;
  const endLine = section.end_line ?? 0;

  const { lines, snippet } = useMemo(() => {
    if (!file || !filePath || startLine < 1 || endLine < startLine) {
      return { lines: [], snippet: "" };
    }
    return sliceFileLines(file.after_content, startLine, endLine);
  }, [file, filePath, startLine, endLine]);

  const lineTokens = useHighlightedLines(snippet, filePath, theme);

  const notesByEndLine = useMemo(() => {
    const map = new Map<number, TutorialNote[]>();
    for (const n of notes) {
      const anchor = Math.min(Math.max(n.end_line, startLine), endLine);
      const bucket = map.get(anchor) ?? [];
      bucket.push(n);
      map.set(anchor, bucket);
    }
    return map;
  }, [notes, startLine, endLine]);

  const threadsByEndLine = useMemo(() => {
    const map = new Map<number, TutorialCommentThread[]>();
    for (const t of threads) {
      const rawEnd = t.root.end_line ?? startLine;
      const anchor = Math.min(Math.max(rawEnd, startLine), endLine);
      const bucket = map.get(anchor) ?? [];
      bucket.push(t);
      map.set(anchor, bucket);
    }
    return map;
  }, [threads, startLine, endLine]);

  if (!filePath || lines.length === 0) {
    return null;
  }

  const showCode = !buildMode || revealed;

  function handleLineClick(lineNumber: number, shiftKey: boolean) {
    setError(null);
    if (shiftKey && selection) {
      setSelection({
        start: Math.min(selection.start, lineNumber),
        end: Math.max(selection.start, lineNumber),
      });
      return;
    }
    setSelection({ start: lineNumber, end: lineNumber });
  }

  async function handleSubmitQuestion(body: string) {
    if (!selection) {
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      await onCreateQuestion(filePath, selection.start, selection.end, body);
      setSelection(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to save question");
      throw err;
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="overflow-hidden rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-surface)] px-3 py-2">
        <div className="flex items-center gap-2 font-mono text-xs">
          <span className="font-medium text-[var(--text-primary)]">{filePath}</span>
          <span className="text-[var(--text-muted)]">
            L{startLine}-{lines[lines.length - 1]?.lineNumber ?? endLine}
          </span>
        </div>
        <div className="flex items-center gap-1.5">
          {buildMode ? (
            <button
              type="button"
              className={btnGhostSm}
              onClick={() => setRevealed((v) => !v)}
            >
              {revealed ? <EyeOff size={13} /> : <Eye size={13} />}
              <span>
                {revealed ? "Hide implementation" : `Reveal (${lines.length} lines)`}
              </span>
            </button>
          ) : null}
          {showCode ? (
            <button
              type="button"
              className={btnGhostSm}
              onClick={() =>
                setSelection((prev) =>
                  prev
                    ? null
                    : {
                        start: startLine,
                        end: lines[lines.length - 1]?.lineNumber ?? endLine,
                      },
                )
              }
            >
              <MessageSquarePlus size={13} />
              <span>Ask question</span>
            </button>
          ) : null}
        </div>
      </div>

      {!showCode ? (
        <div className="px-4 py-6 text-xs text-[var(--text-secondary)]">
          Build Mode active: implement lines {startLine}-
          {lines[lines.length - 1]?.lineNumber ?? endLine} of{" "}
          <code className="inline-code">{filePath}</code> using the goal and hints above, then
          reveal to compare.
        </div>
      ) : (
        <div
          className="overflow-x-auto py-1 font-mono font-medium text-[12.5px] leading-[1.55]"
          role="region"
          aria-label={`${filePath} lines ${startLine}-${endLine}`}
        >
          {lines.map((line, idx) => {
            const isSelected =
              selection !== null &&
              line.lineNumber >= selection.start &&
              line.lineNumber <= selection.end;
            const tokens = lineTokens?.[idx];
            const anchoredNotes = notesByEndLine.get(line.lineNumber) ?? [];
            const anchoredThreads = threadsByEndLine.get(line.lineNumber) ?? [];
            const showComposerHere = selection !== null && selection.end === line.lineNumber;

            return (
              <Fragment key={line.lineNumber}>
                <div className={["flex px-2", isSelected ? "diff-row-selected" : ""].join(" ")}>
                  <button
                    type="button"
                    className="w-11 shrink-0 select-none pr-3 text-right text-[11px] tabular-nums text-[var(--text-muted)] hover:text-[var(--accent-emerald-text)] transition-colors duration-150"
                    onClick={(e) => handleLineClick(line.lineNumber, e.shiftKey)}
                    title="Click to ask about this line; Shift+click to select a range"
                  >
                    {line.lineNumber}
                  </button>
                  <code className="whitespace-pre text-[var(--text-primary)]">
                    {tokens && tokens.length > 0
                      ? tokens.map((tok, tIdx) => (
                          <span key={tIdx} style={tokenStyle(tok)}>
                            {tok.content}
                          </span>
                        ))
                      : line.text || " "}
                  </code>
                </div>

                {anchoredNotes.map((n) => {
                  const refs = extractInlineCodeRefs(n.body_md, allFiles, n.references, {
                    currentFilePath: n.file_path,
                    symbolIndex,
                  });
                  return (
                    <div
                      key={`note-${n.id}`}
                      className="my-2 mx-3 rounded-lg border border-[var(--border-subtle)] border-l-[3px] border-l-emerald-500 bg-[var(--bg-surface)] p-3 font-sans space-y-1.5"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className={tonePill("emerald")}>
                          {normalizeTutorialNoteCategoryLabel(n.category)}
                        </span>
                      </div>
                      <MarkdownText text={n.body_md} />
                      <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
                    </div>
                  );
                })}

                {anchoredThreads.map((t) => (
                  <div key={`thread-${t.root.id}`} className="my-2 mx-3 font-sans">
                    <CommentThreadCard
                      thread={toReviewCommentThread(t)}
                      currentRevision={t.root.step_index}
                      revisionLabelPrefix="Step"
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      agentReplying={replyingCommentID === t.root.id}
                      onReply={onReply}
                      onToggleStatus={onToggleCommentStatus}
                      onJumpToFile={onJumpToFile}
                    />
                  </div>
                ))}

                {showComposerHere && selection ? (
                  <div className="my-2 mx-3 font-sans">
                    <CommentComposer
                      label={
                        selection.start === selection.end
                          ? `Ask about ${filePath}:${selection.start}`
                          : `Ask about ${filePath}:${selection.start}-${selection.end}`
                      }
                      placeholder="Ask a question about these lines..."
                      submitLabel="Ask question"
                      submittingLabel="Sending..."
                      submitting={submitting}
                      error={error}
                      onSubmit={handleSubmitQuestion}
                      onCancel={() => {
                        setSelection(null);
                        setError(null);
                      }}
                    />
                  </div>
                ) : null}
              </Fragment>
            );
          })}
        </div>
      )}
    </div>
  );
}
