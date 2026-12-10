import { useEffect, useId, useRef, useState } from "react";

interface MermaidDiagramProps {
  source: string;
  theme: "dark" | "light";
}

function sanitizeSVGElement(svgEl: SVGElement): void {
  svgEl.querySelectorAll("script, foreignObject").forEach((el) => el.remove());
  const all = [svgEl, ...svgEl.querySelectorAll("*")];
  for (const el of all) {
    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      const val = attr.value.trim().toLowerCase();
      if (name.startsWith("on") || val.startsWith("javascript:")) {
        el.removeAttribute(attr.name);
      }
    }
  }
}

export function MermaidDiagram({ source, theme }: MermaidDiagramProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const reactId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const [renderError, setRenderError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const target = containerRef.current;
    if (!target || !source.trim()) {
      return;
    }

    async function draw() {
      try {
        const { default: mermaid } = await import("mermaid");
        if (cancelled) {
          return;
        }
        mermaid.initialize({
          startOnLoad: false,
          securityLevel: "strict",
          htmlLabels: false,
          flowchart: { htmlLabels: false, wrappingWidth: 260, nodeSpacing: 40 },
          theme: theme === "dark" ? "dark" : "default",
        });
        const renderId = `mmd_${reactId}_${theme}`;
        const { svg } = await mermaid.render(renderId, source);
        if (cancelled || !containerRef.current) {
          return;
        }
        const doc = new DOMParser().parseFromString(svg, "image/svg+xml");
        const parsedRoot = doc.documentElement;
        if (
          parsedRoot.tagName.toLowerCase() !== "svg" ||
          parsedRoot.querySelector("parsererror")
        ) {
          throw new Error("Invalid SVG returned by Mermaid");
        }
        const imported = document.importNode(parsedRoot, true);
        if (imported instanceof SVGElement) {
          sanitizeSVGElement(imported);
          containerRef.current.replaceChildren(imported);
        }
        setRenderError(null);
      } catch (err) {
        if (!cancelled) {
          setRenderError(err instanceof Error ? err.message : "Failed to render diagram");
        }
      }
    }

    void draw();
    return () => {
      cancelled = true;
    };
  }, [source, theme, reactId]);

  if (renderError) {
    return (
      <div className="mermaid-fallback">
        <div className="mermaid-error">Diagram preview failed: {renderError}</div>
        <pre className="md-code-block">
          <code>{source}</code>
        </pre>
      </div>
    );
  }

  return <div ref={containerRef} className="mermaid-stage" />;
}
