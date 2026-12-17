import { useState } from "react";
import type { TutorialExplorer } from "../types";
import { InlineCodeText, MarkdownText } from "./MarkdownText";

interface InteractiveExplorerBlockProps {
  title?: string;
  subtitle?: string;
  explorer: TutorialExplorer;
}

export function InteractiveExplorerBlock({
  title,
  subtitle,
  explorer,
}: InteractiveExplorerBlockProps) {
  const [selectedID, setSelectedID] = useState<string>(
    () => explorer.items[0]?.id ?? "",
  );

  if (explorer.items.length === 0) {
    return null;
  }

  const active =
    explorer.items.find((it) => it.id === selectedID) ?? explorer.items[0];

  return (
    <section className="space-y-3">
      {title ? (
        <h4 className="text-sm font-semibold text-[var(--text-primary)]">
          <InlineCodeText text={title} />
        </h4>
      ) : null}
      {subtitle ? (
        <p className="text-xs text-[var(--text-secondary)]">
          <InlineCodeText text={subtitle} />
        </p>
      ) : null}
      {explorer.prompt ? (
        <p className="text-xs font-medium text-[var(--text-secondary)]">
          <InlineCodeText text={explorer.prompt} />
        </p>
      ) : null}

      <div
        className="flex flex-wrap gap-1.5"
        role="tablist"
        aria-label={title || "Interactive explorer"}
      >
        {explorer.items.map((item) => {
          const isActive = item.id === active.id;
          return (
            <button
              key={item.id}
              type="button"
              role="tab"
              aria-selected={isActive}
              className={[
                "inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium transition-colors duration-150",
                isActive
                  ? "border-[var(--accent-emerald-border)] bg-[var(--accent-emerald-bg)] text-[var(--accent-emerald-text)]"
                  : "border-[var(--border-subtle)] bg-[var(--bg-canvas)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)]",
              ].join(" ")}
              onClick={() => setSelectedID(item.id)}
            >
              <span>
                <InlineCodeText text={item.label} />
              </span>
              {item.meta ? (
                <span className="font-mono text-[10.5px]">{item.meta}</span>
              ) : null}
            </button>
          );
        })}
      </div>

      <div className="rounded-lg border border-[var(--border-subtle)] bg-[var(--bg-canvas)] p-3.5 space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border-subtle)] pb-2">
          <span className="text-[13px] font-semibold text-[var(--text-primary)]">
            <InlineCodeText text={active.label} />
          </span>
          {active.meta ? (
            <span className="font-mono text-xs text-[var(--text-muted)]">{active.meta}</span>
          ) : null}
        </div>
        <MarkdownText text={active.detail_md} />
        {active.steps && active.steps.length > 0 ? (
          <ol className="list-decimal space-y-1 pl-5 text-xs text-[var(--text-secondary)]">
            {active.steps.map((step, idx) => (
              <li key={idx}>
                <MarkdownText text={step} />
              </li>
            ))}
          </ol>
        ) : null}
      </div>
    </section>
  );
}
