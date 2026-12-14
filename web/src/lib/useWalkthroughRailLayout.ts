import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type RefObject,
} from "react";
import {
  clampWalkthroughRailWidth,
  computeRailScrollTop,
  parseSavedWalkthroughRailWidth,
} from "./walkthroughUtils";

const WALKTHROUGH_RAIL_WIDTH_KEY = "krakozhia.review.rail.width";
const WALKTHROUGH_RAIL_COLLAPSED_KEY = "krakozhia.review.rail.collapsed";

function readInitialRailWidth(): number | null {
  try {
    return parseSavedWalkthroughRailWidth(localStorage.getItem(WALKTHROUGH_RAIL_WIDTH_KEY));
  } catch {
    return null;
  }
}

function readInitialRailCollapsed(): boolean {
  try {
    return localStorage.getItem(WALKTHROUGH_RAIL_COLLAPSED_KEY) === "1";
  } catch {
    return false;
  }
}

function saveRailWidth(width: number): void {
  try {
    localStorage.setItem(WALKTHROUGH_RAIL_WIDTH_KEY, String(width));
  } catch {
    // Ignore storage write errors.
  }
}

interface UseWalkthroughRailLayoutOptions {
  stageRef: RefObject<HTMLDivElement | null>;
  railRef: RefObject<HTMLDivElement | null>;
  persistCollapsed?: boolean;
}

export function useWalkthroughRailLayout({
  stageRef,
  railRef,
  persistCollapsed = false,
}: UseWalkthroughRailLayoutOptions) {
  const [railWidth, setRailWidth] = useState<number | null>(() => readInitialRailWidth());
  const [railCollapsed, setRailCollapsedState] = useState<boolean>(() =>
    persistCollapsed ? readInitialRailCollapsed() : false,
  );
  const [resizingRail, setResizingRail] = useState(false);

  const cleanupDragRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    return () => {
      cleanupDragRef.current?.();
    };
  }, []);

  const persistCollapsedFlag = useCallback(
    (next: boolean) => {
      if (!persistCollapsed) {
        return;
      }
      try {
        localStorage.setItem(WALKTHROUGH_RAIL_COLLAPSED_KEY, next ? "1" : "0");
      } catch {
        // Ignore storage write errors.
      }
    },
    [persistCollapsed],
  );

  const setRailCollapsed = useCallback(
    (next: boolean) => {
      setRailCollapsedState(next);
      persistCollapsedFlag(next);
    },
    [persistCollapsedFlag],
  );

  const toggleRailCollapsed = useCallback(() => {
    setRailCollapsedState((prev) => {
      const next = !prev;
      persistCollapsedFlag(next);
      return next;
    });
  }, [persistCollapsedFlag]);

  const startRailResize = useCallback(
    (startX: number) => {
      cleanupDragRef.current?.();
      const startWidth = railRef.current?.getBoundingClientRect().width ?? railWidth ?? 540;

      const prevCursor = document.body.style.cursor;
      const prevUserSelect = document.body.style.userSelect;
      document.body.style.cursor = "col-resize";
      document.body.style.userSelect = "none";
      setResizingRail(true);

      const computeWidth = (clientX: number): number => {
        const liveStageWidth = stageRef.current?.getBoundingClientRect().width ?? 0;
        return clampWalkthroughRailWidth(startWidth + (startX - clientX), liveStageWidth);
      };

      const onMove = (ev: MouseEvent) => {
        setRailWidth(computeWidth(ev.clientX));
      };

      const cleanup = () => {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
        window.removeEventListener("blur", cleanup);
        document.body.style.cursor = prevCursor;
        document.body.style.userSelect = prevUserSelect;
        setResizingRail(false);
        cleanupDragRef.current = null;
      };

      const onUp = (ev: MouseEvent) => {
        const finalWidth = computeWidth(ev.clientX);
        setRailWidth(finalWidth);
        saveRailWidth(finalWidth);
        cleanup();
      };

      cleanupDragRef.current = cleanup;
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
      window.addEventListener("blur", cleanup);
    },
    [railRef, railWidth, stageRef],
  );

  const stepRailResize = useCallback(
    (deltaPx: number) => {
      const currentWidth = railRef.current?.getBoundingClientRect().width ?? railWidth ?? 540;
      const stageWidth = stageRef.current?.getBoundingClientRect().width ?? 0;
      const next = clampWalkthroughRailWidth(currentWidth + deltaPx, stageWidth);
      setRailWidth(next);
      saveRailWidth(next);
    },
    [railRef, railWidth, stageRef],
  );

  const resetRailWidth = useCallback(() => {
    setRailWidth(null);
    try {
      localStorage.removeItem(WALKTHROUGH_RAIL_WIDTH_KEY);
    } catch {
      // Ignore storage write errors.
    }
  }, []);

  const handleResizerMouseDown = useCallback(
    (e: ReactMouseEvent<HTMLDivElement>) => {
      if (e.button !== 0) {
        return;
      }
      e.preventDefault();
      startRailResize(e.clientX);
    },
    [startRailResize],
  );

  const handleResizerKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLDivElement>) => {
      if (e.ctrlKey || e.metaKey || e.altKey) {
        return;
      }
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        stepRailResize(32);
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        stepRailResize(-32);
      } else if (e.key === "Home" || e.key === "0") {
        e.preventDefault();
        resetRailWidth();
      }
    },
    [resetRailWidth, stepRailResize],
  );

  const scrollCardIntoView = useCallback(
    (cardEl: HTMLElement | null, instant = false) => {
      const railEl = railRef.current;
      if (!railEl || !cardEl) {
        return;
      }
      const railRect = railEl.getBoundingClientRect();
      const cardRect = cardEl.getBoundingClientRect();
      const targetTop = computeRailScrollTop({
        railTop: railRect.top,
        railHeight: railEl.clientHeight,
        railScrollTop: railEl.scrollTop,
        cardTop: cardRect.top,
        cardHeight: cardRect.height,
      });
      if (targetTop === null) {
        return;
      }
      const reducedMotion =
        typeof window !== "undefined" &&
        window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
      railEl.scrollTo({
        top: targetTop,
        behavior: instant || reducedMotion ? "auto" : "smooth",
      });
    },
    [railRef],
  );

  const resizerProps = {
    role: "separator" as const,
    tabIndex: 0,
    "aria-orientation": "vertical" as const,
    "aria-label": "Resize walkthrough panel",
    title: "Drag to resize walkthrough panel (double-click to reset)",
    className: resizingRail
      ? "option-c-resizer option-c-resizer--active"
      : "option-c-resizer",
    onMouseDown: handleResizerMouseDown,
    onDoubleClick: resetRailWidth,
    onKeyDown: handleResizerKeyDown,
  };

  return {
    railWidth,
    railCollapsed,
    resizingRail,
    setRailCollapsed,
    toggleRailCollapsed,
    resizerProps,
    scrollCardIntoView,
  };
}
