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

  return (
    <button
      type="button"
      className={[
        "inline-flex items-center gap-1 rounded-md border font-mono transition-colors duration-150",
        compact ? "px-1.5 py-0.5 text-[11px]" : "px-2 py-0.5 text-xs",
        isOpen
          ? "border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] text-[var(--accent-emerald-text)]"
          : "border-[var(--border-subtle)] bg-[var(--bg-elevated)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]",
      ].join(" ")}
      aria-expanded={isOpen}
      title={refItem.filePath}
      onClick={onToggle}
    >
      {isOpen ? <ChevronDown size={iconSize} /> : <ChevronRight size={iconSize} />}
      <span>{baseName}</span>
      {refItem.symbol ? (
        <span className="text-[var(--text-primary)]">{refItem.symbol}</span>
      ) : null}
      {lineLabel ? <span className="text-[var(--text-muted)]">{lineLabel}</span> : null}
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
    <div className="mt-2 overflow-hidden rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)]">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-3 py-1.5 text-xs">
        <div className="flex flex-wrap items-center gap-2 font-mono">
          <span className="text-[var(--text-primary)]">{activeRef.filePath}</span>
          {activeRef.symbol ? (
            <span className="text-[var(--accent-emerald-text)]">{activeRef.symbol}</span>
          ) : null}
          {activeRef.startLine > 0 ? (
            <span className="text-[var(--text-muted)]">
              L{activeRef.startLine}
              {activeRef.endLine > activeRef.startLine ? `-${activeRef.endLine}` : ""}
            </span>
          ) : null}
          {!activeRef.inReview ? (
            <span className="rounded bg-[var(--bg-surface)] px-1.5 py-0.5 text-[10px] text-[var(--text-muted)] border border-[var(--border-subtle)]">
              Context
            </span>
          ) : null}
        </div>
        {activeRef.inReview && onJumpToFile ? (
          <button
            type="button"
            className="inline-flex items-center gap-1 text-xs text-[var(--accent-emerald-text)] hover:underline"
            onClick={() => onJumpToFile(activeRef.filePath)}
          >
            <ExternalLink size={11} />
            <span>Jump to file</span>
          </button>
        ) : null}
      </div>
      <div className="overflow-x-auto py-1 font-mono text-[12px] leading-[1.55]">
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
              className={[
                "flex px-3",
                isHighlighted ? "bg-[var(--diff-sel-bg)]" : "",
              ].join(" ")}
            >
              {lineNo > 0 ? (
                <span className="w-10 shrink-0 select-none pr-3 text-right text-[var(--text-muted)] tabular-nums">
                  {lineNo}
                </span>
              ) : null}
              <code className="whitespace-pre text-[var(--text-primary)]">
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
    <div className="pt-1">
      <div className="flex flex-wrap gap-1.5">
        {refs.map((ref) => (
          <CodeReferenceChip
            key={ref.key}
            refItem={ref}
            isOpen={expandedKey === ref.key}
            onToggle={() => setExpandedKey((prev) => (prev === ref.key ? null : ref.key))}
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
