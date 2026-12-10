import { useState } from "react";
import { ChevronDown, ChevronRight, ExternalLink } from "lucide-react";
import type { ResolvedCodeReference } from "../lib/reviewUtils";

interface CodeReferenceChipsProps {
  refs: ResolvedCodeReference[];
  onJumpToFile?: (filePath: string) => void;
}

export function CodeReferenceChips({
  refs,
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
        {refs.map((ref) => {
          const isOpen = expandedKey === ref.key;
          const lineLabel =
            ref.startLine > 0
              ? ref.endLine > ref.startLine
                ? `L${ref.startLine}-${ref.endLine}`
                : `L${ref.startLine}`
              : "";
          const baseName = ref.filePath.includes("/")
            ? ref.filePath.slice(ref.filePath.lastIndexOf("/") + 1)
            : ref.filePath;
          return (
            <button
              key={ref.key}
              type="button"
              className={isOpen ? "code-ref-chip code-ref-chip--open" : "code-ref-chip"}
              aria-expanded={isOpen}
              title={ref.filePath}
              onClick={() =>
                setExpandedKey((prev) => (prev === ref.key ? null : ref.key))
              }
            >
              {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
              <span className="code-ref-path">{baseName}</span>
              {ref.symbol ? (
                <span className="code-ref-symbol">{ref.symbol}</span>
              ) : null}
              {lineLabel ? (
                <span className="code-ref-lines">{lineLabel}</span>
              ) : null}
            </button>
          );
        })}
      </div>

      {activeRef ? (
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
                  <code className="code-ref-text">{line || " "}</code>
                </div>
              );
            })}
          </div>
        </div>
      ) : null}
    </div>
  );
}
