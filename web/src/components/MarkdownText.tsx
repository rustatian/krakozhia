import { Fragment, type ReactNode } from "react";
import { normalizeEscapedNamespaces, splitAutoCodeTokens } from "../lib/reviewUtils";

interface MarkdownTextProps {
  text: string;
  className?: string;
  normalizeNamespaces?: boolean;
}

function isSafeURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

function renderPlainWithAutoCode(text: string, keyPrefix: string): ReactNode[] {
  return splitAutoCodeTokens(text).map((seg, idx) =>
    seg.code ? (
      <code key={`${keyPrefix}-${idx}`} className="inline-code">
        {seg.text}
      </code>
    ) : (
      <Fragment key={`${keyPrefix}-${idx}`}>{seg.text}</Fragment>
    ),
  );
}

export function InlineCodeText({ text, className }: { text: string; className?: string }) {
  const nodes: ReactNode[] = [];
  const backtickRe = /`([^`]+)`/g;
  let lastIndex = 0;
  let key = 0;

  for (const match of text.matchAll(backtickRe)) {
    const idx = match.index ?? 0;
    if (idx > lastIndex) {
      nodes.push(...renderPlainWithAutoCode(text.slice(lastIndex, idx), `p-${key++}`));
    }
    nodes.push(
      <code key={`b-${key++}`} className="inline-code">
        {match[1]}
      </code>,
    );
    lastIndex = idx + match[0].length;
  }

  if (lastIndex < text.length) {
    nodes.push(...renderPlainWithAutoCode(text.slice(lastIndex), `p-${key++}`));
  }

  return className ? <span className={className}>{nodes}</span> : <>{nodes}</>;
}

function renderInline(line: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  const tokenRe = /(`[^`]+`|\*\*[^*]+\*\*|\[[^\]]+\]\(([^)]+)\))/g;
  let lastIndex = 0;
  let key = 0;

  for (const match of line.matchAll(tokenRe)) {
    const idx = match.index ?? 0;
    if (idx > lastIndex) {
      nodes.push(...renderPlainWithAutoCode(line.slice(lastIndex, idx), `p-${key++}`));
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      nodes.push(
        <code key={key++} className="inline-code">
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("**") && token.endsWith("**")) {
      nodes.push(<strong key={key++}>{token.slice(2, -2)}</strong>);
    } else if (token.startsWith("[")) {
      const closeBracket = token.indexOf("](");
      const label = token.slice(1, closeBracket);
      const href = match[2] ?? "";
      if (isSafeURL(href)) {
        nodes.push(
          <a
            key={key++}
            href={href}
            target="_blank"
            rel="noopener noreferrer"
            className="md-link"
          >
            {label}
          </a>,
        );
      } else {
        nodes.push(<Fragment key={key++}>{token}</Fragment>);
      }
    }
    lastIndex = idx + token.length;
  }

  if (lastIndex < line.length) {
    nodes.push(...renderPlainWithAutoCode(line.slice(lastIndex), `p-${key++}`));
  }
  return nodes;
}

export function MarkdownText({
  text,
  className,
  normalizeNamespaces = true,
}: MarkdownTextProps) {
  const source = normalizeNamespaces ? normalizeEscapedNamespaces(text) : text;
  const lines = source.replaceAll("\r\n", "\n").split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (line.trim() === "") {
      i++;
      continue;
    }

    if (line.trimStart().startsWith("```")) {
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trimStart().startsWith("```")) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) {
        i++;
      }
      blocks.push(
        <pre key={key++} className="md-code-block">
          <code>{codeLines.join("\n")}</code>
        </pre>,
      );
      continue;
    }

    const headingMatch = /^(#{1,3})\s+(.+)$/.exec(line);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const content = renderInline(headingMatch[2]);
      if (level === 1) {
        blocks.push(<h3 key={key++} className="md-h1">{content}</h3>);
      } else if (level === 2) {
        blocks.push(<h4 key={key++} className="md-h2">{content}</h4>);
      } else {
        blocks.push(<h5 key={key++} className="md-h3">{content}</h5>);
      }
      i++;
      continue;
    }

    if (/^\s*[-*]\s+/.test(line)) {
      const items: ReactNode[] = [];
      while (i < lines.length && /^\s*[-*]\s+/.test(lines[i])) {
        const itemText = lines[i].replace(/^\s*[-*]\s+/, "");
        items.push(<li key={items.length}>{renderInline(itemText)}</li>);
        i++;
      }
      blocks.push(<ul key={key++} className="md-list">{items}</ul>);
      continue;
    }

    if (/^\s*\d+\.\s+/.test(line)) {
      const items: ReactNode[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        const itemText = lines[i].replace(/^\s*\d+\.\s+/, "");
        items.push(<li key={items.length}>{renderInline(itemText)}</li>);
        i++;
      }
      blocks.push(<ol key={key++} className="md-list md-list--ordered">{items}</ol>);
      continue;
    }

    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() !== "" &&
      !lines[i].trimStart().startsWith("```") &&
      !/^#{1,3}\s+/.test(lines[i]) &&
      !/^\s*[-*]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i])
    ) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push(
      <p key={key++} className="md-para">
        {renderInline(paraLines.join(" "))}
      </p>,
    );
  }

  return <div className={className ? `md-root ${className}` : "md-root"}>{blocks}</div>;
}
