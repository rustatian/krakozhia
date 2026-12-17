import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import {
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  Search,
  Sun,
  X,
} from "lucide-react";
import type { UITheme } from "../lib/highlight";
import { CommandSearchModal } from "./CommandSearchModal";

export type SiteSection =
  | "projects"
  | "reviews"
  | "tutorials"
  | "learnings"
  | "resources"
  | "jobs"
  | "instructions";

interface AppShellProps {
  activeSite: SiteSection;
  theme: UITheme;
  onToggleTheme: () => void;
  onNavigate: (url: string) => void;
  topbarLeft?: ReactNode;
  topbarRight?: ReactNode;
  sidebarTitle?: string;
  sidebarContent?: ReactNode;
  sidebarBadge?: string;
  children: ReactNode;
}

const SIDEBAR_COLLAPSED_KEY = "krakozhia.ui.sidebar.collapsed";
const SIDEBAR_WIDTH_KEY = "krakozhia.ui.sidebar.width";

const SITE_LINKS: Array<{
  id: SiteSection;
  label: string;
  href: string;
}> = [
  { id: "reviews", label: "Reviews", href: "/reviews" },
  { id: "projects", label: "Projects", href: "/" },
  { id: "learnings", label: "Learnings", href: "/learnings" },
  { id: "resources", label: "Resources", href: "/resources" },
  { id: "tutorials", label: "Tutorials", href: "/tutorials" },
  { id: "instructions", label: "Rules", href: "/instructions" },
  { id: "jobs", label: "Jobs", href: "/jobs" },
];

function readInitialCollapsed(): boolean {
  try {
    return localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "1";
  } catch {
    return false;
  }
}

function readInitialWidth(): number {
  try {
    const raw = Number(localStorage.getItem(SIDEBAR_WIDTH_KEY));
    if (Number.isFinite(raw) && raw >= 220 && raw <= 420) {
      return raw;
    }
  } catch {
    // Ignore storage access errors.
  }
  return 268;
}

const DESKTOP_MEDIA_QUERY = "(min-width: 1024px)";

function readIsDesktop(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return true;
  }
  return window.matchMedia(DESKTOP_MEDIA_QUERY).matches;
}

export function AppShell({
  activeSite,
  theme,
  onToggleTheme,
  onNavigate,
  topbarLeft,
  topbarRight,
  sidebarTitle = "Files",
  sidebarContent,
  sidebarBadge,
  children,
}: AppShellProps) {
  const hasSidebar = Boolean(sidebarContent);
  const [isDesktop, setIsDesktop] = useState<boolean>(() => readIsDesktop());
  const [collapsed, setCollapsed] = useState<boolean>(() => readInitialCollapsed());
  const [mobileDrawerOpen, setMobileDrawerOpen] = useState(false);
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => readInitialWidth());
  const [searchOpen, setSearchOpen] = useState(false);
  const shellRef = useRef<HTMLDivElement>(null);
  const topbarRef = useRef<HTMLElement>(null);
  const closeSearch = useCallback(() => setSearchOpen(false), []);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return;
    }
    const mql = window.matchMedia(DESKTOP_MEDIA_QUERY);
    const sync = (matches: boolean) => {
      setIsDesktop(matches);
      if (matches) {
        setMobileDrawerOpen(false);
      }
    };
    sync(mql.matches);
    const onChange = (ev: MediaQueryListEvent) => sync(ev.matches);
    mql.addEventListener("change", onChange);
    return () => mql.removeEventListener("change", onChange);
  }, []);

  const toggleCollapsed = useCallback(() => {
    setCollapsed((prev) => {
      const next = !prev;
      try {
        localStorage.setItem(SIDEBAR_COLLAPSED_KEY, next ? "1" : "0");
      } catch {
        // Ignore storage write errors.
      }
      return next;
    });
  }, []);

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        if (!searchOpen && document.querySelector('[aria-modal="true"]')) {
          return;
        }
        e.preventDefault();
        setSearchOpen((prev) => !prev);
        return;
      }
      if (e.key === "Escape" && mobileDrawerOpen && !searchOpen) {
        e.preventDefault();
        setMobileDrawerOpen(false);
        return;
      }
      if (!hasSidebar || searchOpen || mobileDrawerOpen || document.querySelector('[aria-modal="true"]')) {
        return;
      }
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName;
      const editing =
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        Boolean(target?.isContentEditable);
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        toggleCollapsed();
        return;
      }
      if (!editing && e.key === "[") {
        e.preventDefault();
        toggleCollapsed();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [hasSidebar, mobileDrawerOpen, searchOpen, toggleCollapsed]);

  useEffect(() => {
    const shell = shellRef.current;
    const topbar = topbarRef.current;
    if (!shell || !topbar) {
      return;
    }
    const syncOffset = () => {
      shell.style.setProperty(
        "--sticky-topbar-offset",
        `${Math.ceil(topbar.getBoundingClientRect().height)}px`,
      );
    };
    syncOffset();
    if (typeof ResizeObserver === "undefined") {
      return;
    }
    const ro = new ResizeObserver(syncOffset);
    ro.observe(topbar);
    return () => ro.disconnect();
  }, []);

  function startResize(startX: number) {
    const base = sidebarWidth;
    function onMove(ev: MouseEvent) {
      const next = Math.min(420, Math.max(220, base + (ev.clientX - startX)));
      setSidebarWidth(next);
    }
    function onUp(ev: MouseEvent) {
      const finalWidth = Math.min(420, Math.max(220, base + (ev.clientX - startX)));
      try {
        localStorage.setItem(SIDEBAR_WIDTH_KEY, String(finalWidth));
      } catch {
        // Ignore storage errors.
      }
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    }
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
  }

  function handleNavClick(e: React.MouseEvent<HTMLAnchorElement>, href: string) {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) {
      return;
    }
    e.preventDefault();
    onNavigate(href);
  }

  return (
    <div ref={shellRef} className="min-h-screen bg-[var(--bg-canvas)] text-[var(--text-primary)] flex flex-col">
      <header
        ref={topbarRef}
        className="sticky top-0 z-30 border-b border-[var(--border-subtle)] bg-[var(--bg-canvas)]/90 backdrop-blur-md"
      >
        <div className="flex h-[52px] items-center justify-between gap-3 px-4">
          <div className="flex min-w-0 items-center gap-3">
            {hasSidebar ? (
              <>
                <button
                  type="button"
                  className="hidden lg:inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md border border-transparent text-[var(--text-secondary)] hover:border-[var(--border-subtle)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                  onClick={toggleCollapsed}
                  aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
                  title={collapsed ? "Expand sidebar ([ or Ctrl+B)" : "Collapse sidebar ([ or Ctrl+B)"}
                >
                  {collapsed ? <PanelLeftOpen size={15} /> : <PanelLeftClose size={15} />}
                </button>
                <button
                  type="button"
                  className="inline-flex lg:hidden h-7 w-7 shrink-0 items-center justify-center rounded-md border border-transparent text-[var(--text-secondary)] hover:border-[var(--border-subtle)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                  onClick={() => setMobileDrawerOpen((v) => !v)}
                  aria-label={mobileDrawerOpen ? "Close sidebar" : "Expand sidebar"}
                  aria-expanded={mobileDrawerOpen}
                  title={mobileDrawerOpen ? "Close sidebar" : "Open sidebar"}
                >
                  {mobileDrawerOpen ? <PanelLeftClose size={15} /> : <PanelLeftOpen size={15} />}
                </button>
              </>
            ) : null}

            <a
              href="/"
              className="flex shrink-0 items-center gap-2 text-[15px] font-semibold tracking-tight text-[var(--text-primary)] hover:opacity-90 transition-opacity duration-150"
              onClick={(e) => handleNavClick(e, "/")}
            >
              <span className="inline-flex h-5 w-5 items-center justify-center rounded bg-zinc-950 font-mono text-[11px] font-semibold text-emerald-400 border border-zinc-800 dark:bg-zinc-900">
                k
              </span>
              <span>krakozhia</span>
            </a>

            <span className="hidden md:inline-block h-4 w-px bg-[var(--border-subtle)]" aria-hidden="true" />

            <nav
              className="hidden md:flex items-center gap-1 overflow-x-auto"
              aria-label="Primary navigation"
            >
              {SITE_LINKS.map((item) => {
                const active = activeSite === item.id;
                return (
                  <a
                    key={item.id}
                    href={item.href}
                    className={[
                      "relative px-2.5 py-1.5 text-[13px] font-medium rounded-md transition-colors duration-150 whitespace-nowrap",
                      active
                        ? "text-[var(--text-primary)] bg-[var(--bg-elevated)]"
                        : "text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-elevated)]/60",
                    ].join(" ")}
                    onClick={(e) => handleNavClick(e, item.href)}
                  >
                    {item.label}
                  </a>
                );
              })}
            </nav>

            {topbarLeft ? (
              <div className="hidden xl:flex min-w-0 items-center gap-1.5 text-[13px] text-[var(--text-secondary)]">
                {topbarLeft}
              </div>
            ) : null}
          </div>

          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              className="inline-flex h-8 items-center gap-2 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] px-2.5 text-xs text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)] transition-colors duration-150"
              onClick={() => setSearchOpen(true)}
              aria-label="Search knowledge base"
            >
              <Search size={13} />
              <span className="hidden sm:inline">Search KB...</span>
              <kbd className="hidden sm:inline-flex items-center rounded border border-[var(--border-subtle)] bg-[var(--bg-elevated)] px-1 text-[10px] font-mono text-[var(--text-muted)]">
                ⌘K
              </kbd>
            </button>

            {topbarRight}

            <button
              type="button"
              className="inline-flex h-8 w-8 items-center justify-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:text-[var(--text-primary)] transition-colors duration-150"
              onClick={onToggleTheme}
              aria-label={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
              title={theme === "dark" ? "Switch to light theme" : "Switch to dark theme"}
            >
              {theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
            </button>
          </div>
        </div>

        <nav
          className="flex md:hidden items-center gap-1 overflow-x-auto border-t border-[var(--border-subtle)] bg-[var(--bg-canvas)] px-3 py-1.5"
          aria-label="Mobile navigation"
        >
          {SITE_LINKS.map((item) => {
            const active = activeSite === item.id;
            return (
              <a
                key={item.id}
                href={item.href}
                className={[
                  "px-2.5 py-1 text-xs font-medium rounded-md whitespace-nowrap transition-colors duration-150",
                  active
                    ? "bg-[var(--bg-elevated)] text-[var(--text-primary)]"
                    : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
                ].join(" ")}
                onClick={(e) => handleNavClick(e, item.href)}
              >
                {item.label}
              </a>
            );
          })}
        </nav>
      </header>

      <div className="flex flex-1 min-h-0">
        {hasSidebar && isDesktop && !collapsed ? (
          <>
            <aside
              className="flex flex-col shrink-0 border-r border-[var(--border-subtle)] bg-[var(--bg-surface)] sticky top-[var(--sticky-topbar-offset)] h-[calc(100vh-var(--sticky-topbar-offset))]"
              style={{ width: sidebarWidth }}
              aria-label={sidebarTitle}
            >
              <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-3 py-2">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-semibold text-[var(--text-primary)]">
                    {sidebarTitle}
                  </span>
                  {sidebarBadge ? (
                    <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
                      {sidebarBadge}
                    </span>
                  ) : null}
                </div>
                <button
                  type="button"
                  className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                  onClick={toggleCollapsed}
                  aria-label="Collapse sidebar"
                  title="Collapse sidebar ([)"
                >
                  <PanelLeftClose size={13} />
                </button>
              </div>
              <div className="flex-1 overflow-y-auto p-2">{sidebarContent}</div>
            </aside>
            <div
              role="separator"
              aria-orientation="vertical"
              aria-label="Resize sidebar"
              className="w-1 shrink-0 cursor-col-resize bg-transparent hover:bg-[var(--accent-emerald)]/40 transition-colors duration-150"
              onMouseDown={(e) => {
                e.preventDefault();
                startResize(e.clientX);
              }}
            />
          </>
        ) : null}

        <main className="min-w-0 flex-1">{children}</main>
      </div>

      {hasSidebar && !isDesktop && mobileDrawerOpen ? (
        <div
          className="fixed inset-0 z-40 flex bg-black/60 backdrop-blur-xs"
          onClick={() => setMobileDrawerOpen(false)}
        >
          <aside
            className="flex h-full w-80 max-w-[85vw] flex-col border-r border-[var(--border-strong)] bg-[var(--bg-surface)] shadow-2xl"
            role="dialog"
            aria-modal="true"
            aria-label={sidebarTitle}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center justify-between border-b border-[var(--border-subtle)] px-3 py-2.5">
              <div className="flex items-center gap-2">
                <span className="text-xs font-semibold text-[var(--text-primary)]">
                  {sidebarTitle}
                </span>
                {sidebarBadge ? (
                  <span className="font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
                    {sidebarBadge}
                  </span>
                ) : null}
              </div>
              <button
                type="button"
                className="rounded p-1 text-[var(--text-muted)] hover:bg-[var(--bg-elevated)] hover:text-[var(--text-primary)] transition-colors duration-150"
                onClick={() => setMobileDrawerOpen(false)}
                aria-label="Close sidebar"
              >
                <X size={14} />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto p-2">{sidebarContent}</div>
          </aside>
        </div>
      ) : null}

      <CommandSearchModal
        open={searchOpen}
        onClose={closeSearch}
        onNavigate={onNavigate}
      />
    </div>
  );
}
