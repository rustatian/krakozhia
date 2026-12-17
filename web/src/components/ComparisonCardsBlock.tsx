import type { ReviewDiagramTone, TutorialComparisonCard } from "../types";
import { InlineCodeText, MarkdownText } from "./MarkdownText";

interface ComparisonCardsBlockProps {
  title?: string;
  subtitle?: string;
  cards: TutorialComparisonCard[];
}

const TONE_BORDER: Partial<Record<ReviewDiagramTone, string>> = {
  green: "border-t-emerald-500",
  red: "border-t-rose-500",
  amber: "border-t-amber-400",
  blue: "border-t-sky-500",
  purple: "border-t-violet-500",
  neutral: "border-t-[var(--border-strong)]",
};

export function ComparisonCardsBlock({
  title,
  subtitle,
  cards,
}: ComparisonCardsBlockProps) {
  if (cards.length === 0) {
    return null;
  }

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
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        {cards.map((card, idx) => (
          <article
            key={`${card.title}-${idx}`}
            className={[
              "rounded-lg border border-[var(--border-subtle)] border-t-2 bg-[var(--bg-canvas)] p-3.5 space-y-2",
              (card.tone ? TONE_BORDER[card.tone] : undefined) ?? "border-t-[var(--border-strong)]",
            ].join(" ")}
          >
            <div className="text-[13px] font-semibold text-[var(--text-primary)]">
              <InlineCodeText text={card.title} />
            </div>
            <MarkdownText text={card.summary} />
            {card.points && card.points.length > 0 ? (
              <ul className="list-disc space-y-1 pl-4 text-xs text-[var(--text-secondary)]">
                {card.points.map((pt, pIdx) => (
                  <li key={pIdx}>
                    <MarkdownText text={pt} />
                  </li>
                ))}
              </ul>
            ) : null}
          </article>
        ))}
      </div>
    </section>
  );
}
