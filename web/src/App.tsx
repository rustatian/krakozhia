import { useCallback, useEffect, useState } from "react";
import { ReviewListPage } from "./components/ReviewListPage";
import { ReviewWorkspace } from "./components/ReviewWorkspace";

type Route = { kind: "list" } | { kind: "detail"; id: string };
type Theme = "dark" | "light";

const THEME_STORAGE_KEY = "krakozhia.review.theme";

function parseReviewRoute(pathname: string): Route {
  const normalized = pathname.replace(/\/+$/, "") || "/";
  if (normalized === "/reviews" || normalized === "/") {
    return { kind: "list" };
  }
  const prefix = "/reviews/";
  if (normalized.startsWith(prefix)) {
    const rest = normalized.slice(prefix.length);
    const segment = rest.split("/")[0] ?? "";
    if (segment) {
      try {
        return { kind: "detail", id: decodeURIComponent(segment) };
      } catch {
        return { kind: "detail", id: segment };
      }
    }
  }
  return { kind: "list" };
}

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
  const [route, setRoute] = useState<Route>(() =>
    parseReviewRoute(window.location.pathname),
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
      setRoute(parseReviewRoute(window.location.pathname));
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
    setRoute({ kind: "detail", id });
    window.scrollTo({ top: 0 });
  }, []);

  const navigateList = useCallback(() => {
    if (window.location.pathname !== "/reviews") {
      window.history.pushState(null, "", "/reviews");
    }
    setRoute({ kind: "list" });
    window.scrollTo({ top: 0 });
  }, []);

  if (route.kind === "detail") {
    return (
      <ReviewWorkspace
        reviewID={route.id}
        theme={theme}
        onToggleTheme={toggleTheme}
        onNavigateList={navigateList}
      />
    );
  }

  return (
    <ReviewListPage
      theme={theme}
      onToggleTheme={toggleTheme}
      onOpenReview={openReview}
    />
  );
}
