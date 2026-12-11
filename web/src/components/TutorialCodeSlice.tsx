import { Fragment, useMemo, useState } from "react";
import { Eye, EyeOff, MessageSquarePlus } from "lucide-react";
import { tokenStyle, useHighlightedLines } from "../lib/highlight";
import {
  normalizeTutorialNoteCategoryLabel,
  sliceFileLines,
  toReviewCommentThread,
  toReviewWhyNote,
} from "../lib/tutorialUtils";
import type { SymbolDeclaration } from "../lib/reviewUtils";
import type {
  ReviewFile,
  TutorialCommentThread,
  TutorialFile,
  TutorialNote,
  TutorialSection,
} from "../types";
import { CommentComposer } from "./CommentComposer";
import { CommentThreadCard } from "./CommentThreadCard";
import { WhyCard } from "./WhyCard";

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
    <div className="tut-slice">
      <div className="tut-slice-head">
        <div className="tut-slice-meta">
          <span className="tut-slice-path">{filePath}</span>
          <span className="tut-slice-range">
            L{startLine}-{lines[lines.length - 1]?.lineNumber ?? endLine}
          </span>
        </div>
        <div className="tut-slice-actions">
          {buildMode ? (
            <button
              type="button"
              className="btn-ghost btn-sm"
              onClick={() => setRevealed((v) => !v)}
            >
              {revealed ? <EyeOff size={13} /> : <Eye size={13} />}
              <span>{revealed ? "Hide implementation" : `Reveal implementation (${lines.length} lines)`}</span>
            </button>
          ) : null}
          {showCode ? (
            <button
              type="button"
              className="btn-ghost btn-sm"
              onClick={() =>
                setSelection((prev) =>
                  prev
                    ? null
                    : { start: startLine, end: lines[lines.length - 1]?.lineNumber ?? endLine },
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
        <div className="tut-build-placeholder">
          <span>
            Build Mode active: implement lines {startLine}-{lines[lines.length - 1]?.lineNumber ?? endLine} of{" "}
            <code>{filePath}</code> using the goal and hints above, then reveal to compare.
          </span>
        </div>
      ) : (
        <div className="tut-slice-code" role="region" aria-label={`${filePath} lines ${startLine}-${endLine}`}>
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
                <div
                  className={
                    isSelected
                      ? "tut-code-line tut-code-line--selected"
                      : "tut-code-line"
                  }
                >
                  <button
                    type="button"
                    className="tut-ln"
                    onClick={(e) => handleLineClick(line.lineNumber, e.shiftKey)}
                    title="Click to ask about this line; Shift+click to select a range"
                  >
                    {line.lineNumber}
                  </button>
                  <code className="tut-lc">
                    {tokens && tokens.length > 0
                      ? tokens.map((tok, tIdx) => (
                          <span key={tIdx} style={tokenStyle(tok)}>
                            {tok.content}
                          </span>
                        ))
                      : line.text || " "}
                  </code>
                </div>

                {anchoredNotes.map((n) => (
                  <div key={`note-${n.id}`} className="tut-inline-annotation">
                    <WhyCard
                      note={toReviewWhyNote(n)}
                      tagLabel={normalizeTutorialNoteCategoryLabel(n.category)}
                      allFiles={allFiles}
                      symbolIndex={symbolIndex}
                      theme={theme}
                      onJumpToFile={onJumpToFile}
                    />
                  </div>
                ))}

                {anchoredThreads.map((t) => (
                  <div key={`thread-${t.root.id}`} className="tut-inline-annotation">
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
                  <div className="tut-inline-annotation">
                    <CommentComposer
                      label={
                        selection.start === selection.end
                          ? `Ask about ${filePath}:${selection.start}`
                          : `Ask about ${filePath}:${selection.start}-${selection.end}`
                      }
                      placeholder="Ask a question about these lines (your local worker will answer)..."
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
