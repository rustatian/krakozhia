import { lazy, Suspense, useCallback, useEffect, useState } from "react";
import { ReviewListPage } from "./components/ReviewListPage";
import { TutorialListPage } from "./components/TutorialListPage";
import type { UITheme } from "./lib/highlight";
import { parseAppRoute, type AppRoute } from "./lib/tutorialUtils";
import { DocumentPage } from "./pages/DocumentPage";
import { InstructionsPage } from "./pages/InstructionsPage";
import { JobsPage } from "./pages/JobsPage";
import { LearningsPage } from "./pages/LearningsPage";
import { NotePage } from "./pages/NotePage";
import { ProjectDetailPage } from "./pages/ProjectDetailPage";
import { ProjectsPage } from "./pages/ProjectsPage";
import { ResourcesPage } from "./pages/ResourcesPage";

const ReviewWorkspace = lazy(() =>
  import("./components/ReviewWorkspace").then((m) => ({ default: m.ReviewWorkspace })),
);
const TutorialWorkspace = lazy(() =>
  import("./components/TutorialWorkspace").then((m) => ({ default: m.TutorialWorkspace })),
);

const THEME_STORAGE_KEY = "krakozhia.review.theme";

function readInitialTheme(): UITheme {
  const attr = document.documentElement.getAttribute("data-theme");
  if (attr === "light" || attr === "dark") {
    return attr;
  }
  try {
    const saved = localStorage.getItem(THEME_STORAGE_KEY);
    if (saved === "light" || saved === "dark") {
      return saved;
    }
  } catch {
    // Ignore storage access errors in restricted browsing modes.
  }
  return "dark";
}

interface LocationState {
  route: AppRoute;
  href: string;
}

function readLocation(): LocationState {
  return {
    route: parseAppRoute(window.location.pathname),
    href: window.location.pathname + window.location.search,
  };
}

export function App() {
  const [loc, setLoc] = useState<LocationState>(() => readLocation());
  const [theme, setTheme] = useState<UITheme>(() => readInitialTheme());

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    try {
      localStorage.setItem(THEME_STORAGE_KEY, theme);
    } catch {
      // Ignore storage write errors.
    }
  }, [theme]);

  useEffect(() => {
    function handlePopState() {
      setLoc(readLocation());
    }
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);

  const toggleTheme = useCallback(() => {
    setTheme((prev) => (prev === "dark" ? "light" : "dark"));
  }, []);

  const navigate = useCallback((url: string) => {
    const target = url.startsWith("/") ? url : `/${url}`;
    const current = window.location.pathname + window.location.search;
    if (current !== target) {
      window.history.pushState(null, "", target);
    }
    setLoc(readLocation());
    window.scrollTo({ top: 0 });
  }, []);

  const openReview = useCallback(
    (id: string) => navigate(`/reviews/${encodeURIComponent(id)}`),
    [navigate],
  );

  const openTutorial = useCallback(
    (id: string) => navigate(`/tutorials/${encodeURIComponent(id)}`),
    [navigate],
  );

  const { route, href } = loc;

  switch (route.kind) {
    case "review_detail":
      return (
        <Suspense
          fallback={
            <div className="min-h-screen flex items-center justify-center bg-[var(--bg-canvas)] text-[13px] text-[var(--text-secondary)]">
              Loading workspace...
            </div>
          }
        >
          <ReviewWorkspace
            key={route.id}
            reviewID={route.id}
            theme={theme}
            onToggleTheme={toggleTheme}
            onNavigate={navigate}
            onOpenTutorial={openTutorial}
          />
        </Suspense>
      );
    case "reviews_list":
      return (
        <ReviewListPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
          onOpenReview={openReview}
          onOpenTutorial={openTutorial}
        />
      );
    case "tutorial_detail":
      return (
        <Suspense
          fallback={
            <div className="min-h-screen flex items-center justify-center bg-[var(--bg-canvas)] text-[13px] text-[var(--text-secondary)]">
              Loading workspace...
            </div>
          }
        >
          <TutorialWorkspace
            key={route.id}
            tutorialID={route.id}
            theme={theme}
            onToggleTheme={toggleTheme}
            onNavigate={navigate}
            onOpenReview={openReview}
          />
        </Suspense>
      );
    case "tutorials_list":
      return (
        <TutorialListPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
          onOpenTutorial={openTutorial}
        />
      );
    case "project_detail":
      return (
        <ProjectDetailPage
          key={href}
          project={route.project}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "document_detail":
      return (
        <DocumentPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "note_detail":
      return (
        <NotePage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "jobs":
      return (
        <JobsPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "instructions":
      return (
        <InstructionsPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "learnings":
      return (
        <LearningsPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "resources":
      return (
        <ResourcesPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
    case "projects_list":
    default:
      return (
        <ProjectsPage
          key={href}
          theme={theme}
          onToggleTheme={toggleTheme}
          onNavigate={navigate}
        />
      );
  }
}
