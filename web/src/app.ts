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
  const wantKey = `${kind}\0${input.value.trim()}`;
  return Boolean(input.value.trim()) && results.dataset.resultKey === wantKey;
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
    const detail = (ev as CustomEvent).detail as { target?: HTMLElement } | undefined;
    if (detail?.target?.id === "cmd-search-results") {
      const first = detail.target.querySelector<HTMLAnchorElement>("[data-cmd-hit]");
      if (first) {
        first.setAttribute("aria-selected", "true");
        first.classList.add("is-selected");
      }
    }
  });
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", wireAppChrome, { once: true });
} else {
  wireAppChrome();
}
