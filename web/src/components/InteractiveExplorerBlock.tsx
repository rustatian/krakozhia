import { useState } from "react";
import type { TutorialExplorer } from "../types";
import { MarkdownText } from "./MarkdownText";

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
    <section className="visual-block">
      {title ? <h4 className="visual-block-title">{title}</h4> : null}
      {subtitle ? <p className="visual-block-sub">{subtitle}</p> : null}
      {explorer.prompt ? (
        <p className="explorer-prompt">{explorer.prompt}</p>
      ) : null}

      <div
        className={`explorer-bar explorer-bar--${explorer.mode}`}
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
                "explorer-pill",
                item.tone ? `explorer-pill--${item.tone}` : "",
                isActive ? "explorer-pill--active" : "",
              ]
                .filter(Boolean)
                .join(" ")}
              onClick={() => setSelectedID(item.id)}
            >
              <span className="explorer-pill-label">{item.label}</span>
              {item.meta ? (
                <span className="explorer-pill-meta">{item.meta}</span>
              ) : null}
            </button>
          );
        })}
      </div>

      <div className="explorer-detail">
        <div className="explorer-detail-head">
          <span className="explorer-detail-title">{active.label}</span>
          {active.meta ? (
            <span className="explorer-detail-meta">{active.meta}</span>
          ) : null}
        </div>
        <MarkdownText text={active.detail_md} className="explorer-detail-body" />
        {active.steps && active.steps.length > 0 ? (
          <ol className="explorer-steps">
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
