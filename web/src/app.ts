import htmx from "htmx.org";
import { isValidTheme } from "./island-helpers";

declare global {
  interface Window {
    htmx: typeof htmx;
  }
}

window.htmx = htmx;

const THEME_KEY = "krakozhia.ui.theme";
const RAIL_KEY = "krakozhia.ui.rail.collapsed";

function getTheme(): "dark" | "light" {
  const attr = document.documentElement.getAttribute("data-theme");
  return isValidTheme(attr) ? attr : "dark";
}

function setTheme(next: "dark" | "light"): void {
  document.documentElement.setAttribute("data-theme", next);
  try {
    localStorage.setItem(THEME_KEY, next);
  } catch {
    // Ignore storage quota or private mode errors.
  }
  const btn = document.querySelector<HTMLButtonElement>("[data-theme-toggle]");
  if (btn) {
    btn.setAttribute("aria-label", next === "dark" ? "Switch to light theme" : "Switch to dark theme");
    btn.setAttribute("title", next === "dark" ? "Switch to light theme" : "Switch to dark theme");
    btn.dataset.currentTheme = next;
  }
  window.dispatchEvent(new CustomEvent("krakozhia:theme", { detail: { theme: next } }));
}

interface MermaidIslandModule {
  renderMermaidBlocks(scope?: ParentNode, force?: boolean): Promise<void>;
}

let mermaidModulePromise: Promise<MermaidIslandModule> | null = null;

function hasVisibleMermaidBlocks(scope: ParentNode): boolean {
  const blocks = scope.querySelectorAll<HTMLElement>("[data-mermaid-block]");
  for (const el of blocks) {
    if (el.offsetParent !== null && !el.closest("[hidden]")) {
      return true;
    }
  }
  return false;
}

function ensureMermaidRendered(scope: ParentNode = document, force = false): void {
  if (!hasVisibleMermaidBlocks(scope)) {
    return;
  }
  if (!mermaidModulePromise) {
    const url = document.documentElement.dataset.mermaidIslandUrl || "/assets/mermaid-island.js";
    mermaidModulePromise = import(url) as Promise<MermaidIslandModule>;
  }
  void mermaidModulePromise
    .then((mod) => mod.renderMermaidBlocks(scope, force))
    .catch((err) => {
      console.error("Failed to load mermaid island:", err);
    });
}

function syncLearningsMergeBar(): void {
  const form = document.getElementById("learnings-merge-form") as HTMLFormElement | null;
  if (!form) {
    return;
  }
  const max = Number.parseInt(form.dataset.mergeMax || "6", 10) || 6;
  const checked = document.querySelectorAll<HTMLInputElement>(
    'input[type="checkbox"][form="learnings-merge-form"]:checked',
  );
  const count = checked.length;
  form.hidden = count === 0;
  const badge = form.querySelector<HTMLElement>("[data-merge-count]");
  if (badge) {
    badge.textContent = `${count} of ${max} selected`;
    badge.classList.toggle("badge--danger", count > max);
    badge.classList.toggle("badge--info", count <= max);
  }
  const hint = form.querySelector<HTMLElement>("[data-merge-hint]");
  if (hint) {
    if (count < 2) {
      hint.textContent = `Select at least ${2 - count} more learning to merge.`;
    } else if (count > max) {
      hint.textContent = `Too many selected: choose at most ${max} learnings.`;
    } else {
      hint.textContent = "Ready to generate an AI consolidation draft.";
    }
  }
  const submit = document.getElementById("learnings-merge-submit") as HTMLButtonElement | null;
  if (submit) {
    submit.disabled = count < 2 || count > max;
  }
}

function setMobileRailOpen(shell: HTMLElement, open: boolean): void {
  shell.classList.toggle("rail-mobile-open", open);
  const toggleBtn = document.querySelector<HTMLButtonElement>("[data-rail-toggle]");
  toggleBtn?.setAttribute("aria-expanded", open ? "true" : "false");
  if (open) {
    shell.querySelector<HTMLAnchorElement>(".app-rail a")?.focus();
  } else {
    toggleBtn?.focus();
  }
}

function toggleRail(): void {
  const shell = document.querySelector<HTMLElement>(".app-shell");
  if (!shell) {
    return;
  }
  const isDesktop = window.matchMedia("(min-width: 1024px)").matches;
  if (isDesktop) {
    const collapsed = shell.classList.toggle("rail-collapsed");
    document
      .querySelector<HTMLButtonElement>("[data-rail-toggle]")
      ?.setAttribute("aria-expanded", collapsed ? "false" : "true");
    try {
      localStorage.setItem(RAIL_KEY, collapsed ? "1" : "0");
    } catch {
      // Ignore storage errors.
    }
  } else {
    setMobileRailOpen(shell, !shell.classList.contains("rail-mobile-open"));
  }
}

function openSearchDialog(): void {
  const openModal = document.querySelector("dialog[open]");
  const dlg = document.getElementById("cmd-search-dialog") as HTMLDialogElement | null;
  if (!dlg) {
    return;
  }
  if (openModal && openModal !== dlg) {
    return;
  }
  if (dlg.open) {
    dlg.close();
    return;
  }
  dlg.showModal();
  const input = dlg.querySelector<HTMLInputElement>("[data-cmd-search-input]");
  if (input) {
    input.focus();
    input.select();
  }
}

function isTextEditingTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

function syncSearchSelection(dlg: HTMLDialogElement, delta: number): void {
  const items = Array.from(dlg.querySelectorAll<HTMLAnchorElement>("[data-cmd-hit]"));
  if (items.length === 0) {
    return;
  }
  const currentIdx = items.findIndex((el) => el.getAttribute("aria-selected") === "true");
  const nextIdx =
    currentIdx < 0
      ? delta >= 0
        ? 0
        : items.length - 1
      : (currentIdx + delta + items.length) % items.length;
  items.forEach((el, i) => {
    const active = i === nextIdx;
    el.setAttribute("aria-selected", active ? "true" : "false");
    el.classList.toggle("is-selected", active);
    if (active) {
      el.scrollIntoView({ block: "nearest" });
    }
  });
}

function isSearchResultsFresh(dlg: HTMLDialogElement): boolean {
  const input = dlg.querySelector<HTMLInputElement>("[data-cmd-search-input]");
  const kind = dlg.querySelector<HTMLInputElement>("[data-cmd-search-kind]")?.value ?? "";
  const results = dlg.querySelector<HTMLElement>("#cmd-search-results");
  if (!input || !results) {
    return false;
  }
  const query = input.value.trim();
  return Boolean(query) && results.dataset.resultKind === kind && results.dataset.resultQuery === query;
}

function showToast(message: string, tone: "error" | "info" = "error"): void {
  let host = document.getElementById("krakozhia-toast-host");
  if (!host) {
    host = document.createElement("div");
    host.id = "krakozhia-toast-host";
    host.className = "toast-host";
    host.setAttribute("aria-live", "polite");
    document.body.appendChild(host);
  }
  const toast = document.createElement("div");
  toast.className = `toast toast--${tone}`;
  toast.textContent = message;
  host.appendChild(toast);
  window.setTimeout(() => {
    toast.remove();
  }, 4500);
}

function wireAppChrome(): void {
  const shell = document.querySelector<HTMLElement>(".app-shell");
  if (shell) {
    try {
      if (localStorage.getItem(RAIL_KEY) === "1") {
        shell.classList.add("rail-collapsed");
      }
    } catch {
      // Ignore storage errors.
    }
  }

  const desktopMQ = window.matchMedia("(min-width: 1024px)");
  desktopMQ.addEventListener("change", (ev) => {
    if (ev.matches) {
      document.querySelector(".app-shell")?.classList.remove("rail-mobile-open");
    }
  });

  document.addEventListener("click", (ev) => {
    const target = ev.target as HTMLElement | null;
    if (!target) {
      return;
    }
    if (target.closest("[data-theme-toggle]")) {
      setTheme(getTheme() === "dark" ? "light" : "dark");
      return;
    }
    if (target.closest("[data-rail-toggle]")) {
      toggleRail();
      return;
    }
    if (target.closest("[data-rail-backdrop]")) {
      const shellEl = document.querySelector<HTMLElement>(".app-shell");
      if (shellEl) {
        setMobileRailOpen(shellEl, false);
      }
      return;
    }
    if (target.closest("[data-open-search]")) {
      openSearchDialog();
      return;
    }
    const closeBtn = target.closest<HTMLElement>("[data-close-dialog]");
    if (closeBtn) {
      const dlg = closeBtn.closest("dialog") as HTMLDialogElement | null;
      dlg?.close();
      return;
    }
    const openBtn = target.closest<HTMLElement>("[data-open-dialog]");
    if (openBtn) {
      const id = openBtn.dataset.openDialog;
      if (id) {
        const dlg = document.getElementById(id) as HTMLDialogElement | null;
        dlg?.showModal();
      }
      return;
    }
    const kindTab = target.closest<HTMLButtonElement>("[data-cmd-kind]");
    if (kindTab) {
      const dlg = kindTab.closest("dialog") as HTMLDialogElement | null;
      if (!dlg) {
        return;
      }
      const hidden = dlg.querySelector<HTMLInputElement>("[data-cmd-search-kind]");
      if (hidden) {
        hidden.value = kindTab.dataset.cmdKind ?? "";
      }
      dlg.querySelectorAll<HTMLButtonElement>("[data-cmd-kind]").forEach((b) => {
        const active = b === kindTab;
        b.setAttribute("aria-selected", active ? "true" : "false");
        b.classList.toggle("is-active", active);
      });
      const form = dlg.querySelector<HTMLFormElement>("form");
      if (form) {
        htmx.trigger(form, "submit");
      }
      return;
    }
    const diagToggle = target.closest<HTMLButtonElement>("[data-diagram-toggle]");
    if (diagToggle?.dataset.diagramToggle) {
      const container = diagToggle.closest<HTMLElement>("[data-diagram-card], [data-mermaid-block]");
      if (container) {
        const showCode = diagToggle.dataset.diagramToggle === "code";
        container.querySelectorAll<HTMLButtonElement>("[data-diagram-toggle]").forEach((btn) => {
          const active = btn === diagToggle;
          btn.classList.toggle("is-active", active);
          btn.setAttribute("aria-selected", active ? "true" : "false");
        });
        const previewEl = container.querySelector<HTMLElement>("[data-diagram-preview]");
        const codeEl = container.querySelector<HTMLElement>("[data-diagram-code]");
        if (previewEl) {
          previewEl.hidden = showCode;
        }
        if (codeEl) {
          codeEl.hidden = !showCode;
        }
        if (!showCode && container.hasAttribute("data-mermaid-block")) {
          ensureMermaidRendered(container, false);
        }
      }
      return;
    }
    if (target.closest("[data-clear-merge-selection]")) {
      document
        .querySelectorAll<HTMLInputElement>(
          'input[type="checkbox"][form="learnings-merge-form"]:checked',
        )
        .forEach((cb) => {
          cb.checked = false;
        });
      syncLearningsMergeBar();
      return;
    }
    const copyBtn = target.closest<HTMLButtonElement>("[data-copy-code]");
    if (copyBtn) {
      const block = copyBtn.closest(".code-block");
      const text = block?.querySelector("code")?.textContent ?? "";
      if (text && navigator.clipboard) {
        void navigator.clipboard.writeText(text).then(() => {
          const prev = copyBtn.textContent;
          copyBtn.textContent = "Copied";
          window.setTimeout(() => {
            copyBtn.textContent = prev || "Copy";
          }, 1500);
        });
      }
      return;
    }
    const tocLink = target.closest<HTMLAnchorElement>("[data-toc-link]");
    if (tocLink?.dataset.tocLink) {
      const heading = document.getElementById(tocLink.dataset.tocLink);
      if (heading) {
        ev.preventDefault();
        heading.scrollIntoView({ behavior: "smooth", block: "start" });
      }
      return;
    }
    const dlgBackdrop = target instanceof HTMLDialogElement ? target : null;
    if (dlgBackdrop && ev.detail > 0) {
      const rect = dlgBackdrop.getBoundingClientRect();
      const inside =
        ev.clientX >= rect.left &&
        ev.clientX <= rect.right &&
        ev.clientY >= rect.top &&
        ev.clientY <= rect.bottom;
      if (!inside) {
        dlgBackdrop.close();
      }
    }
  });

  document.addEventListener("keydown", (ev) => {
    if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "k") {
      ev.preventDefault();
      openSearchDialog();
      return;
    }

    const searchDlg = document.getElementById("cmd-search-dialog") as HTMLDialogElement | null;
    if (searchDlg?.open) {
      if (ev.key === "ArrowDown") {
        ev.preventDefault();
        syncSearchSelection(searchDlg, 1);
      } else if (ev.key === "ArrowUp") {
        ev.preventDefault();
        syncSearchSelection(searchDlg, -1);
      } else if (ev.key === "Enter") {
        const selected = searchDlg.querySelector<HTMLAnchorElement>("[data-cmd-hit][aria-selected='true']");
        if (selected && isSearchResultsFresh(searchDlg)) {
          ev.preventDefault();
          searchDlg.close();
          selected.click();
        }
      }
      return;
    }

    if (document.querySelector("dialog[open]")) {
      return;
    }

    if (ev.key === "ArrowLeft" || ev.key === "ArrowRight") {
      const activeTab = (ev.target as HTMLElement | null)?.closest<HTMLButtonElement>('[role="tab"]');
      const tablist = activeTab?.closest<HTMLElement>('[role="tablist"]');
      if (activeTab && tablist) {
        const tabs = Array.from(tablist.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
        const idx = tabs.indexOf(activeTab);
        if (idx >= 0 && tabs.length > 1) {
          ev.preventDefault();
          const next = tabs[(idx + (ev.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length];
          next.focus();
          next.click();
          return;
        }
      }
    }

    if (ev.key === "Escape") {
      const shellEl = document.querySelector<HTMLElement>(".app-shell.rail-mobile-open");
      if (shellEl) {
        setMobileRailOpen(shellEl, false);
      }
      return;
    }

    if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "b") {
      ev.preventDefault();
      toggleRail();
      return;
    }

    if (!isTextEditingTarget(ev.target) && ev.key === "[" && !ev.metaKey && !ev.ctrlKey) {
      ev.preventDefault();
      toggleRail();
      return;
    }

    if (!isTextEditingTarget(ev.target) && ev.key === "/" && !ev.metaKey && !ev.ctrlKey) {
      const filterInput = document.querySelector<HTMLInputElement>("[data-file-filter]");
      if (filterInput) {
        ev.preventDefault();
        filterInput.focus();
      }
    }
  });

  // Ctrl+Enter submits any HTMX composer textarea cleanly.
  document.addEventListener("keydown", (ev) => {
    if ((ev.metaKey || ev.ctrlKey) && ev.key === "Enter" && ev.target instanceof HTMLTextAreaElement) {
      const form = ev.target.closest("form");
      if (form) {
        ev.preventDefault();
        form.requestSubmit();
      }
    }
  });

  document.body.addEventListener("htmx:responseError", (ev) => {
    const detail = (ev as CustomEvent).detail as { xhr?: XMLHttpRequest } | undefined;
    const xhr = detail?.xhr;
    let msg = `Request failed (HTTP ${xhr?.status ?? "error"})`;
    if (xhr?.responseText) {
      try {
        const parsed = JSON.parse(xhr.responseText) as { error?: string };
        if (parsed.error) {
          msg = parsed.error;
        }
      } catch {
        const trimmed = xhr.responseText.trim();
        if (trimmed && trimmed.length < 240 && !trimmed.startsWith("<")) {
          msg = trimmed;
        }
      }
    }
    showToast(msg, "error");
  });

  document.body.addEventListener("htmx:afterSwap", (ev) => {
    const detail = (ev as CustomEvent<{ target?: HTMLElement }>).detail;
    if (detail?.target?.id === "cmd-search-results") {
      const first = detail.target.querySelector<HTMLAnchorElement>("[data-cmd-hit]");
      if (first) {
        first.setAttribute("aria-selected", "true");
        first.classList.add("is-selected");
      }
    }
    syncLearningsMergeBar();
    ensureMermaidRendered(detail?.target ?? document, false);
  });

  document.addEventListener("change", (ev) => {
    const target = ev.target;
    if (
      target instanceof HTMLInputElement &&
      target.type === "checkbox" &&
      target.getAttribute("form") === "learnings-merge-form"
    ) {
      syncLearningsMergeBar();
    }
  });

  window.addEventListener("krakozhia:theme", () => {
    ensureMermaidRendered(document, true);
  });
  window.addEventListener("krakozhia:render-diagrams", () => {
    ensureMermaidRendered(document, false);
  });
  document.addEventListener(
    "toggle",
    (ev) => {
      if (ev.target instanceof HTMLDetailsElement && ev.target.open) {
        ensureMermaidRendered(ev.target, false);
      }
    },
    true,
  );

  syncLearningsMergeBar();
  ensureMermaidRendered(document, false);

  // Lightweight live SSE for Tutorial Overview and Step pages (status, worker presence, comments).
  const tutRoot = document.querySelector<HTMLElement>("[data-tutorial-sse-id]");
  if (tutRoot?.dataset.tutorialSseId && typeof EventSource !== "undefined") {
    const tutorialId = tutRoot.dataset.tutorialSseId;
    const sse = new EventSource(`/tutorials/api/tutorials/${encodeURIComponent(tutorialId)}/events`);
    sse.addEventListener("presence", (ev: MessageEvent) => {
      try {
        const msg = JSON.parse(ev.data) as { worker_status?: string };
        const online = msg.worker_status === "online" || msg.worker_status === "replying";
        tutRoot.querySelectorAll<HTMLElement>("[data-worker-presence]").forEach((el) => {
          el.classList.toggle("badge--ok", online);
          el.classList.toggle("badge--warn", !online);
          el.textContent =
            msg.worker_status === "replying"
              ? "Worker replying"
              : online
                ? "Worker online"
                : "Worker offline";
        });
      } catch {
        // Ignore malformed SSE payload.
      }
    });
    const reloadOnLifecycle = () => {
      const hasDraft = Array.from(tutRoot.querySelectorAll<HTMLTextAreaElement>("textarea")).some(
        (ta) => ta.value.trim().length > 0,
      );
      if (!hasDraft) {
        window.location.reload();
      }
    };
    sse.addEventListener("tutorial.status", reloadOnLifecycle);
    sse.addEventListener("tutorial.requested", reloadOnLifecycle);
    sse.addEventListener("tutorial.cancelled", reloadOnLifecycle);
    sse.addEventListener("step.completed", reloadOnLifecycle);
    sse.addEventListener("tutorial.deleted", () => {
      window.location.href = "/tutorials";
    });
    const refreshTutorialComments = () => {
      const qPanel = document.getElementById("tutorial-questions");
      if (qPanel?.dataset.partialUrl) {
        const drafts = new Map<string, string>();
        qPanel.querySelectorAll<HTMLTextAreaElement>("textarea").forEach((ta, i) => {
          if (ta.value.trim()) drafts.set(ta.closest("form")?.getAttribute("data-form-key") || String(i), ta.value);
        });
        void htmx.ajax("get", qPanel.dataset.partialUrl, {
          source: qPanel,
          target: qPanel,
          swap: "outerHTML",
        }).then(() => {
          if (drafts.size === 0) return;
          const next = document.getElementById("tutorial-questions");
          next?.querySelectorAll<HTMLTextAreaElement>("textarea").forEach((ta, i) => {
            const key = ta.closest("form")?.getAttribute("data-form-key") || String(i);
            const saved = drafts.get(key);
            if (saved) ta.value = saved;
          });
        });
      }
      document.body.dispatchEvent(new CustomEvent("krakozhia:refresh-tutorial-annotations", { detail: {} }));
    };
    sse.addEventListener("tutorial.comment.created", refreshTutorialComments);
    sse.addEventListener("comment.replied", refreshTutorialComments);
    sse.addEventListener("comment.status", refreshTutorialComments);
    window.addEventListener("pagehide", () => sse.close(), { once: true });
  }
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", wireAppChrome, { once: true });
} else {
  wireAppChrome();
}
