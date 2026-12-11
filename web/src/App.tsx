import { useCallback, useEffect, useState } from "react";
import { ReviewListPage } from "./components/ReviewListPage";
import { ReviewWorkspace } from "./components/ReviewWorkspace";
import { TutorialListPage } from "./components/TutorialListPage";
import { TutorialWorkspace } from "./components/TutorialWorkspace";
import { parseAppRoute, type AppRoute } from "./lib/tutorialUtils";

type Theme = "dark" | "light";

const THEME_STORAGE_KEY = "krakozhia.review.theme";

function readInitialTheme(): Theme {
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

export function App() {
  const [route, setRoute] = useState<AppRoute>(() =>
    parseAppRoute(window.location.pathname),
  );
  const [theme, setTheme] = useState<Theme>(() => readInitialTheme());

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
      setRoute(parseAppRoute(window.location.pathname));
    }
    window.addEventListener("popstate", handlePopState);
    return () => window.removeEventListener("popstate", handlePopState);
  }, []);

  const toggleTheme = useCallback(() => {
    setTheme((prev) => (prev === "dark" ? "light" : "dark"));
  }, []);

  const openReview = useCallback((id: string) => {
    const target = `/reviews/${encodeURIComponent(id)}`;
    if (window.location.pathname !== target) {
      window.history.pushState(null, "", target);
    }
    setRoute({ kind: "review_detail", id });
    window.scrollTo({ top: 0 });
  }, []);

  const navigateReviewsList = useCallback(() => {
    if (window.location.pathname !== "/reviews") {
      window.history.pushState(null, "", "/reviews");
    }
    setRoute({ kind: "reviews_list" });
    window.scrollTo({ top: 0 });
  }, []);

  const openTutorial = useCallback((id: string) => {
    const target = `/tutorials/${encodeURIComponent(id)}`;
    if (window.location.pathname !== target) {
      window.history.pushState(null, "", target);
    }
    setRoute({ kind: "tutorial_detail", id });
    window.scrollTo({ top: 0 });
  }, []);

  const navigateTutorialsList = useCallback(() => {
    if (window.location.pathname !== "/tutorials") {
      window.history.pushState(null, "", "/tutorials");
    }
    setRoute({ kind: "tutorials_list" });
    window.scrollTo({ top: 0 });
  }, []);

  if (route.kind === "review_detail") {
    return (
      <ReviewWorkspace
        reviewID={route.id}
        theme={theme}
        onToggleTheme={toggleTheme}
        onNavigateList={navigateReviewsList}
        onNavigateTutorials={navigateTutorialsList}
        onOpenTutorial={openTutorial}
      />
    );
  }

  if (route.kind === "tutorials_list") {
    return (
      <TutorialListPage
        theme={theme}
        onToggleTheme={toggleTheme}
        onOpenTutorial={openTutorial}
        onNavigateReviews={navigateReviewsList}
      />
    );
  }

  if (route.kind === "tutorial_detail") {
    return (
      <TutorialWorkspace
        tutorialID={route.id}
        theme={theme}
        onToggleTheme={toggleTheme}
        onNavigateList={navigateTutorialsList}
        onOpenReview={openReview}
      />
    );
  }

  return (
    <ReviewListPage
      theme={theme}
      onToggleTheme={toggleTheme}
      onOpenReview={openReview}
      onNavigateTutorials={navigateTutorialsList}
      onOpenTutorial={openTutorial}
    />
  );
}
