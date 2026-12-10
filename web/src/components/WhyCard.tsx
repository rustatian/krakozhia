import { useEffect, useMemo, useRef } from "react";
import { MessageSquarePlus } from "lucide-react";
import { extractInlineCodeRefs, type SymbolDeclaration } from "../lib/reviewUtils";
import type { ReviewFile, ReviewWhyNote } from "../types";
import { CodeReferenceChips } from "./CodeReferenceChips";
import { MarkdownText } from "./MarkdownText";

interface WhyCardProps {
  note: ReviewWhyNote;
  active: boolean;
  allFiles?: ReviewFile[];
  symbolIndex?: Map<string, SymbolDeclaration[]>;
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
  onComment?: (note: ReviewWhyNote) => void;
}

export function WhyCard({
  note,
  active,
  allFiles = [],
  symbolIndex,
  theme = "dark",
  onJumpToFile,
  onComment,
}: WhyCardProps) {
  const cardRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (active) {
      cardRef.current?.scrollIntoView({ behavior: "smooth", block: "center" });
    }
  }, [active]);

  const refs = useMemo(
    () =>
      extractInlineCodeRefs(note.body_md, allFiles, note.references, {
        currentFilePath: note.file_path,
        symbolIndex,
      }),
    [note.body_md, note.references, note.file_path, allFiles, symbolIndex],
  );

  const lineLabel =
    note.side === "file"
      ? "File note"
      : note.start_line === note.end_line
        ? `L${note.start_line}`
        : `L${note.start_line}-${note.end_line}`;

  return (
    <div
      ref={cardRef}
      id={`why-note-${note.id}`}
      data-why-id={note.id}
      className={active ? "why-card why-card--active" : "why-card"}
    >
      <div className="why-gutter">
        <span className="why-tag">WHY</span>
      </div>
      <div className="why-content">
        <div className="why-meta">
          <span className="why-anchor">{lineLabel}</span>
          {note.category ? <span className="why-category">{note.category}</span> : null}
          {note.side !== "file" && onComment ? (
            <button
              type="button"
              className="why-comment-btn"
              onClick={() => onComment(note)}
              title="Comment on these lines"
            >
              <MessageSquarePlus size={13} />
              <span>Comment</span>
            </button>
          ) : null}
        </div>
        <MarkdownText text={note.body_md} className="why-body" />
        <CodeReferenceChips refs={refs} theme={theme} onJumpToFile={onJumpToFile} />
      </div>
    </div>
  );
}
