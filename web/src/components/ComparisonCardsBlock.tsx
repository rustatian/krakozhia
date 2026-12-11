import type { TutorialComparisonCard } from "../types";
import { InlineCodeText, MarkdownText } from "./MarkdownText";

interface ComparisonCardsBlockProps {
  title?: string;
  subtitle?: string;
  cards: TutorialComparisonCard[];
}

export function ComparisonCardsBlock({
  title,
  subtitle,
  cards,
}: ComparisonCardsBlockProps) {
  if (cards.length === 0) {
    return null;
  }

  return (
    <section className="visual-block">
      {title ? (
        <h4 className="visual-block-title">
          <InlineCodeText text={title} />
        </h4>
      ) : null}
      {subtitle ? (
        <p className="visual-block-sub">
          <InlineCodeText text={subtitle} />
        </p>
      ) : null}
      <div className="comparison-grid">
        {cards.map((card, idx) => (
          <article
            key={`${card.title}-${idx}`}
            className={`comparison-card comparison-card--${card.tone || "neutral"}`}
          >
            <div className="comparison-card-title">
              <InlineCodeText text={card.title} />
            </div>
            <MarkdownText text={card.summary} className="comparison-card-summary" />
            {card.points && card.points.length > 0 ? (
              <ul className="comparison-card-points">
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
