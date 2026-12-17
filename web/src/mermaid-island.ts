import mermaid from "mermaid";

let renderSeq = 0;

function gruvboxThemeVars(theme: "dark" | "light"): Record<string, string> {
  if (theme === "light") {
    return {
      darkMode: "false",
      background: "#f2e5bc",
      fontFamily: '-apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", system-ui, sans-serif',
      fontSize: "13px",
      primaryColor: "#ebdbb2",
      primaryTextColor: "#282828",
      primaryBorderColor: "#928374",
      secondaryColor: "#d5c4a1",
      secondaryTextColor: "#282828",
      secondaryBorderColor: "#7c6f64",
      tertiaryColor: "#fbf1c7",
      tertiaryTextColor: "#3c3836",
      tertiaryBorderColor: "#bdae93",
      lineColor: "#665c54",
      textColor: "#282828",
      mainBkg: "#ebdbb2",
      nodeBorder: "#7c6f64",
      clusterBkg: "#f9f5d7",
      clusterBorder: "#bdae93",
      actorBkg: "#ebdbb2",
      actorBorder: "#7c6f64",
      actorTextColor: "#282828",
      actorLineColor: "#928374",
      signalColor: "#504945",
      signalTextColor: "#282828",
      noteBkgColor: "#f2e5bc",
      noteBorderColor: "#b57614",
      noteTextColor: "#282828",
      labelBoxBkgColor: "#ebdbb2",
      labelBoxBorderColor: "#928374",
      labelTextColor: "#282828",
      edgeLabelBackground: "#f2e5bc",
    };
  }
  return {
    darkMode: "true",
    background: "#1d2021",
    fontFamily: '-apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", system-ui, sans-serif',
    fontSize: "13px",
    primaryColor: "#3c3836",
    primaryTextColor: "#ebdbb2",
    primaryBorderColor: "#7c6f64",
    secondaryColor: "#32302f",
    secondaryTextColor: "#ebdbb2",
    secondaryBorderColor: "#665c54",
    tertiaryColor: "#282828",
    tertiaryTextColor: "#d5c4a1",
    tertiaryBorderColor: "#504945",
    lineColor: "#a89984",
    textColor: "#ebdbb2",
    mainBkg: "#32302f",
    nodeBorder: "#7c6f64",
    clusterBkg: "#282828",
    clusterBorder: "#504945",
    actorBkg: "#32302f",
    actorBorder: "#7c6f64",
    actorTextColor: "#ebdbb2",
    actorLineColor: "#665c54",
    signalColor: "#a89984",
    signalTextColor: "#ebdbb2",
    noteBkgColor: "#3c3219",
    noteBorderColor: "#a8832c",
    noteTextColor: "#ebdbb2",
    labelBoxBkgColor: "#32302f",
    labelBoxBorderColor: "#665c54",
    labelTextColor: "#ebdbb2",
    edgeLabelBackground: "#1d2021",
  };
}

function getCurrentTheme(): "dark" | "light" {
  return document.documentElement.getAttribute("data-theme") === "light" ? "light" : "dark";
}

function isBlockVisible(el: HTMLElement): boolean {
  return el.offsetParent !== null && !el.closest("[hidden]");
}

export async function renderMermaidBlocks(scope: ParentNode = document, force = false): Promise<void> {
  const blocks = Array.from(scope.querySelectorAll<HTMLElement>("[data-mermaid-block]"));
  if (blocks.length === 0) {
    return;
  }
  const theme = getCurrentTheme();
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    theme: "base",
    themeVariables: gruvboxThemeVars(theme),
    flowchart: { curve: "basis", useMaxWidth: true },
    sequence: { useMaxWidth: true, mirrorActors: false },
  });

  for (const block of blocks) {
    if (!isBlockVisible(block)) {
      continue;
    }
    if (!force && block.dataset.mermaidRenderedTheme === theme) {
      continue;
    }
    const codeEl = block.querySelector<HTMLElement>("[data-diagram-code] code");
    const previewEl = block.querySelector<HTMLElement>("[data-diagram-preview]");
    const source = codeEl?.textContent?.trim() ?? "";
    if (!previewEl || !source) {
      continue;
    }
    try {
      renderSeq += 1;
      const { svg } = await mermaid.render(`kr-mermaid-${renderSeq}`, source);
      previewEl.innerHTML = svg;
      block.dataset.mermaidRenderedTheme = theme;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      previewEl.innerHTML = `<div class="banner banner--warn" style="margin:0">Could not render diagram: ${msg.replaceAll("<", "&lt;")}</div>`;
      block.dataset.mermaidRenderedTheme = theme;
    }
  }
}
