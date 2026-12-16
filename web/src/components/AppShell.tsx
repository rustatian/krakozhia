import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import {
  Activity,
  BookMarked,
  BookOpen,
  FileCode2,
  FolderKanban,
  GitPullRequest,
  GraduationCap,
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  Sun,
} from "lucide-react";
import type { UITheme } from "../lib/highlight";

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
  fullHeight?: boolean;
  children: ReactNode;
}

const SIDEBAR_COLLAPSED_KEY = "krakozhia.ui.sidebar.collapsed";
const SIDEBAR_WIDTH_KEY = "krakozhia.ui.sidebar.width";

const SITE_LINKS: Array<{
  id: SiteSection;
  label: string;
  href: string;
  icon: typeof FolderKanban;
}> = [
  { id: "projects", label: "Projects", href: "/", icon: FolderKanban },
  { id: "reviews", label: "Reviews", href: "/reviews", icon: GitPullRequest },
  { id: "tutorials", label: "Tutorials", href: "/tutorials", icon: GraduationCap },
  { id: "learnings", label: "Learnings", href: "/learnings", icon: BookOpen },
  { id: "resources", label: "Resources", href: "/resources", icon: BookMarked },
  { id: "jobs", label: "Jobs", href: "/jobs", icon: Activity },
  { id: "instructions", label: "Rules", href: "/instructions", icon: FileCode2 },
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
    if (Number.isFinite(raw) && raw >= 220 && raw <= 460) {
      return raw;
    }
  } catch {
    // Ignore storage access errors.
  }
  return 276;
}

export function AppShell({
  activeSite,
  theme,
  onToggleTheme,
  onNavigate,
  topbarLeft,
  topbarRight,
  sidebarTitle = "Sites",
  sidebarContent,
  sidebarBadge,
  fullHeight = false,
  children,
}: AppShellProps) {
  const [collapsed, setCollapsed] = useState<boolean>(() => readInitialCollapsed());
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => readInitialWidth());
  const shellRef = useRef<HTMLDivElement>(null);
  const topbarRef = useRef<HTMLElement>(null);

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
  }, [toggleCollapsed]);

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
      const next = Math.min(460, Math.max(220, base + (ev.clientX - startX)));
      setSidebarWidth(next);
    }
    function onUp(ev: MouseEvent) {
      const finalWidth = Math.min(460, Math.max(220, base + (ev.clientX - startX)));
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
    <div
      ref={shellRef}
      className={fullHeight ? "ide-shell ide-shell--locked" : "ide-shell"}
    >
      <header ref={topbarRef} className="topbar topbar--ide">
        <div className="topbar-left">
          <button
            type="button"
            className="icon-btn"
            onClick={toggleCollapsed}
            aria-label={collapsed ? "Expand left panel" : "Collapse left panel"}
            title={collapsed ? "Expand left panel ([ or Ctrl+B)" : "Collapse left panel ([ or Ctrl+B)"}
          >
            {collapsed ? <PanelLeftOpen size={15} /> : <PanelLeftClose size={15} />}
          </button>
          <a
            href="/"
            className="brand-link"
            onClick={(e) => handleNavClick(e, "/")}
          >
            krakozhia
          </a>
          {topbarLeft}
        </div>
        <div className="topbar-right">
          {topbarRight}
          <button
            type="button"
            className="icon-btn"
            onClick={onToggleTheme}
            aria-label="Toggle Gruvbox Dark Medium or Light Medium theme"
            title={
              theme === "dark"
                ? "Switch to Gruvbox Light Medium"
                : "Switch to Gruvbox Dark Medium"
            }
          >
            {theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
          </button>
        </div>
      </header>

      <div className="ide-body">
        <aside
          className={collapsed ? "ide-sidebar ide-sidebar--collapsed" : "ide-sidebar"}
          style={collapsed ? undefined : { width: sidebarWidth }}
          aria-label="Site and workspace navigation"
        >
          <div className="sidebar-header-bar">
            {!collapsed ? <span className="sidebar-panel-title">{sidebarTitle}</span> : null}
            <button
              type="button"
              className="sidebar-collapse-btn"
              onClick={toggleCollapsed}
              aria-label={collapsed ? "Expand left panel" : "Collapse left panel"}
              title={collapsed ? "Expand left panel ([)" : "Collapse left panel ([)"}
            >
              {collapsed ? (
                <PanelLeftOpen size={14} />
              ) : (
                <>
                  <PanelLeftClose size={13} />
                  <span>Hide</span>
                </>
              )}
            </button>
          </div>

          {collapsed ? (
            <nav className="sidebar-collapsed-rail" aria-label="Sites">
              {sidebarBadge ? (
                <span className="sidebar-collapsed-badge" title="Workspace count">
                  {sidebarBadge}
                </span>
              ) : null}
              {SITE_LINKS.map((item) => {
                const Icon = item.icon;
                const active = activeSite === item.id;
                return (
                  <a
                    key={item.id}
                    href={item.href}
                    className={active ? "rail-site-btn rail-site-btn--active" : "rail-site-btn"}
                    title={item.label}
                    aria-label={item.label}
                    onClick={(e) => handleNavClick(e, item.href)}
                  >
                    <Icon size={15} />
                  </a>
                );
              })}
            </nav>
          ) : (
            <div className="sidebar-scroll-inner">
              <div className="sidebar-sites-block">
                <div className="sidebar-group-label">Sites</div>
                <nav className="sidebar-sites-grid" aria-label="Sites">
                  {SITE_LINKS.map((item) => {
                    const Icon = item.icon;
                    const active = activeSite === item.id;
                    return (
                      <a
                        key={item.id}
                        href={item.href}
                        className={active ? "site-nav-pill site-nav-pill--active" : "site-nav-pill"}
                        onClick={(e) => handleNavClick(e, item.href)}
                      >
                        <Icon size={13} />
                        <span>{item.label}</span>
                      </a>
                    );
                  })}
                </nav>
              </div>
              {sidebarContent ? (
                <div className="sidebar-context-block">{sidebarContent}</div>
              ) : null}
            </div>
          )}
        </aside>

        {!collapsed ? (
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize left panel"
            className="sidebar-resizer"
            onMouseDown={(e) => {
              e.preventDefault();
              startResize(e.clientX);
            }}
          />
        ) : null}

        <main className={fullHeight ? "ide-main ide-main--stage" : "ide-main"}>
          {children}
        </main>
      </div>
    </div>
  );
}
