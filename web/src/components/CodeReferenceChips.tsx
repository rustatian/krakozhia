import { Fragment, useState } from "react";
import { ChevronDown, ChevronRight, ExternalLink } from "lucide-react";
import { tokenStyle, useHighlightedLines } from "../lib/highlight";
import type { ResolvedCodeReference } from "../lib/reviewUtils";

interface CodeReferenceChipsProps {
  refs: ResolvedCodeReference[];
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}

export interface CodeReferenceChipProps {
  refItem: ResolvedCodeReference;
  isOpen: boolean;
  compact?: boolean;
  onToggle: () => void;
}

export function CodeReferenceChip({
  refItem,
  isOpen,
  compact = false,
  onToggle,
}: CodeReferenceChipProps) {
  const lineLabel =
    refItem.startLine > 0
      ? refItem.endLine > refItem.startLine
        ? `L${refItem.startLine}-${refItem.endLine}`
        : `L${refItem.startLine}`
      : "";
  const baseName = refItem.filePath.includes("/")
    ? refItem.filePath.slice(refItem.filePath.lastIndexOf("/") + 1)
    : refItem.filePath;
  const iconSize = compact ? 11 : 12;
  const classes = [
    "code-ref-chip",
    compact ? "code-ref-chip--compact" : "",
    isOpen ? "code-ref-chip--open" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <button
      type="button"
      className={classes}
      aria-expanded={isOpen}
      title={refItem.filePath}
      onClick={onToggle}
    >
      {isOpen ? <ChevronDown size={iconSize} /> : <ChevronRight size={iconSize} />}
      <span className="code-ref-path">{baseName}</span>
      {refItem.symbol ? <span className="code-ref-symbol">{refItem.symbol}</span> : null}
      {lineLabel ? <span className="code-ref-lines">{lineLabel}</span> : null}
    </button>
  );
}

export interface CodeReferenceDrawerProps {
  activeRef: ResolvedCodeReference;
  theme?: "dark" | "light";
  onJumpToFile?: (filePath: string) => void;
}

export function CodeReferenceDrawer({
  activeRef,
  theme = "dark",
  onJumpToFile,
}: CodeReferenceDrawerProps) {
  const lineTokens = useHighlightedLines(activeRef.snippet, activeRef.filePath, theme);

  return (
    <div className="code-ref-drawer">
      <div className="code-ref-drawer-head">
        <div className="code-ref-drawer-title">
          <span className="code-ref-drawer-path">{activeRef.filePath}</span>
          {activeRef.symbol ? (
            <span className="code-ref-drawer-sym">{activeRef.symbol}</span>
          ) : null}
          {activeRef.startLine > 0 ? (
            <span className="code-ref-drawer-loc">
              L{activeRef.startLine}
              {activeRef.endLine > activeRef.startLine
                ? `-${activeRef.endLine}`
                : ""}
            </span>
          ) : null}
          {!activeRef.inReview ? (
            <span className="code-ref-drawer-badge">Context snippet</span>
          ) : null}
        </div>
        {activeRef.inReview && onJumpToFile ? (
          <button
            type="button"
            className="btn-link code-ref-jump"
            onClick={() => onJumpToFile(activeRef.filePath)}
          >
            <ExternalLink size={11} />
            <span>Jump to file</span>
          </button>
        ) : null}
      </div>
      <div className="code-ref-code">
        {activeRef.snippet.split("\n").map((line, idx) => {
          const lineNo = activeRef.startLine > 0 ? activeRef.startLine + idx : 0;
          const isHighlighted =
            lineNo > 0 &&
            activeRef.highlightStart !== undefined &&
            activeRef.highlightEnd !== undefined &&
            lineNo >= activeRef.highlightStart &&
            lineNo <= activeRef.highlightEnd;
          const tokens = lineTokens?.[idx];
          return (
            <div
              key={idx}
              className={
                isHighlighted
                  ? "code-ref-line code-ref-line--hl"
                  : "code-ref-line"
              }
            >
              {lineNo > 0 ? (
                <span className="code-ref-ln">{lineNo}</span>
              ) : null}
              <code className="code-ref-text">
                {tokens && tokens.length > 0
                  ? tokens.map((tok, tIdx) => {
                      const style = tok.content.trim() ? tokenStyle(tok) : undefined;
                      return style ? (
                        <span key={tIdx} style={style}>
                          {tok.content}
                        </span>
                      ) : (
                        <Fragment key={tIdx}>{tok.content}</Fragment>
                      );
                    })
                  : line || " "}
              </code>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function CodeReferenceChips({
  refs,
  theme = "dark",
  onJumpToFile,
}: CodeReferenceChipsProps) {
  const [expandedKey, setExpandedKey] = useState<string | null>(null);

  if (refs.length === 0) {
    return null;
  }

  const activeRef = refs.find((r) => r.key === expandedKey) ?? null;

  return (
    <div className="code-refs">
      <div className="code-ref-list">
        {refs.map((ref) => (
          <CodeReferenceChip
            key={ref.key}
            refItem={ref}
            isOpen={expandedKey === ref.key}
            onToggle={() =>
              setExpandedKey((prev) => (prev === ref.key ? null : ref.key))
            }
          />
        ))}
      </div>

      {activeRef ? (
        <CodeReferenceDrawer
          activeRef={activeRef}
          theme={theme}
          onJumpToFile={onJumpToFile}
        />
      ) : null}
    </div>
  );
}
