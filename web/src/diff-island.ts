import {
  Virtualizer,
  VirtualizedFile,
  VirtualizedFileDiff,
  type DiffLineAnnotation,
  type FileContents,
  type LineAnnotation,
  type SelectedLineRange,
} from "@pierre/diffs";
import { getOrCreateWorkerPoolSingleton, type WorkerPoolManager } from "@pierre/diffs/worker";
import { FileTree } from "@pierre/trees";
import {
  buildReviewTreeEntries,
  groupFileAnnotations,
  normalizeReviewSide,
  shouldDefaultFocusedMode,
  toServerSide,
  type DiffSide,
  type ReviewFileIndexItem,
  type ServerAnnotationDescriptor,
} from "./island-helpers";

interface ReviewWorkbenchConfig {
  review_id: string;
  revision: number;
  revision_status?: string;
  compare_revision: number;
  compare_mode: boolean;
  files: ReviewFileIndexItem[];
  annotations: ServerAnnotationDescriptor[];
  initial_tab?: string;
  initial_file?: string;
  initial_view?: string;
  initial_diff?: string;
}

interface ReviewAnnotationsResponse {
  annotations: ServerAnnotationDescriptor[];
  files: ReviewFileIndexItem[];
  actionable_count: number;
  discussion_count: number;
}

interface ReviewFilePayload {
  id?: number;
  path: string;
  old_path?: string;
  change_type: string;
  before_content: string;
  after_content: string;
  unified_diff?: string;
  omitted_reason?: string;
  viewed?: boolean;
}

interface TutorialFileMetaConfig {
  path: string;
  old_path?: string;
  change_type: string;
  start_line?: number;
  end_line?: number;
  explanation?: string;
}

interface TutorialWorkbenchConfig {
  tutorial_id: string;
  step_index: number;
  view_mode: "guided" | "diff" | "full";
  build_mode: boolean;
  initial_file?: string;
  initial_line?: number;
  files: TutorialFileMetaConfig[];
  annotations: ServerAnnotationDescriptor[];
}

interface TutorialFilePayload {
  path: string;
  old_path?: string;
  change_type: string;
  before_content: string;
  after_content: string;
  omitted_reason?: string;
}

interface AnnotationPayload {
  items: ServerAnnotationDescriptor[];
  composer?: {
    filePath: string;
    side: DiffSide;
    startLine: number;
    endLine: number;
  };
}

interface MountedDiffEntry {
  file: ReviewFileIndexItem;
  container: HTMLElement;
  diffHost: HTMLElement;
  instance: VirtualizedFileDiff<AnnotationPayload> | null;
  loaded: boolean;
  loading: boolean;
  collapsed: boolean;
}

const DIFF_UNSAFE_CSS = `
:host {
  --diffs-font-family: "OpenMono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  --diffs-font-size: 13px;
  --diffs-line-height: 1.55;
}
code, pre {
  font-family: "OpenMono", ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-weight: 500;
}
`;

const TREE_UNSAFE_CSS = `
:host {
  --trees-font-family: -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", system-ui, sans-serif;
  font-size: 12.5px;
  color-scheme: inherit;
  background: transparent;
}
[data-file-tree-search-container] {
  display: none !important;
}
`;

const CLEANUPS = new WeakMap<HTMLElement, () => void>();
let workerPool: WorkerPoolManager | null = null;

function getCurrentTheme(): "dark" | "light" {
  return document.documentElement.getAttribute("data-theme") === "light" ? "light" : "dark";
}

function getWorkerPool(): WorkerPoolManager | undefined {
  if (typeof Worker === "undefined") {
    return undefined;
  }
  if (!workerPool) {
    const workerUrl = document.documentElement.dataset.diffWorkerUrl || "/assets/diff-worker.js";
    const poolSize = Math.max(1, Math.min(4, navigator.hardwareConcurrency || 2));
    workerPool = getOrCreateWorkerPoolSingleton({
      poolOptions: {
        workerFactory: () => new Worker(workerUrl, { type: "module" }),
        poolSize,
      },
      highlighterOptions: {
        theme: {
          dark: "gruvbox-dark-medium",
          light: "gruvbox-light-medium",
        },
        lineDiffType: "word-alt",
        preferredHighlighter: "shiki-js",
      },
    });
  }
  return workerPool;
}

function escapeHtml(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function buildComposerFormHtml(opts: {
  postUrl: string;
  filePath: string;
  side: DiffSide;
  serverSideOverride?: string;
  startLine: number;
  endLine: number;
  revision?: number;
  compareRevision?: number;
  stepIndex?: number;
  draft: string;
}): string {
  const serverSide = opts.serverSideOverride ?? toServerSide(opts.side);
  const lineLabel =
    opts.endLine > opts.startLine ? `L${opts.startLine}-${opts.endLine}` : `L${opts.startLine}`;
  const revInput =
    typeof opts.revision === "number" && opts.revision > 0
      ? `<input type="hidden" name="revision" value="${opts.revision}">`
      : "";
  const cmpInput =
    typeof opts.compareRevision === "number" && opts.compareRevision > 0
      ? `<input type="hidden" name="compare" value="${opts.compareRevision}">`
      : "";
  const stepInput =
    typeof opts.stepIndex === "number" && opts.stepIndex >= 0
      ? `<input type="hidden" name="step_index" value="${opts.stepIndex}"><input type="hidden" name="view_step" value="${opts.stepIndex}">`
      : "";
  return `<form class="inline-composer stack stack--sm" hx-post="${escapeHtml(opts.postUrl)}" hx-swap="none" data-composer-key="${escapeHtml(`${opts.filePath}:${opts.side}:${opts.endLine}`)}">
    <input type="hidden" name="file_path" value="${escapeHtml(opts.filePath)}">
    <input type="hidden" name="side" value="${escapeHtml(serverSide)}">
    <input type="hidden" name="start_line" value="${opts.startLine}">
    <input type="hidden" name="end_line" value="${opts.endLine}">
    ${revInput}
    ${cmpInput}
    ${stepInput}
    <div class="row row--between">
      <span class="mono muted" style="font-size:11.5px">Comment on ${escapeHtml(opts.filePath)} (${lineLabel})</span>
      <button type="button" class="btn btn--ghost btn--xs" data-cancel-composer>Cancel</button>
    </div>
    <textarea class="textarea" name="body" rows="3" required aria-label="Review comment" placeholder="Write a question or review comment (Ctrl+Enter to submit)...">${escapeHtml(opts.draft)}</textarea>
    <div class="row row--between">
      <span class="subtle" style="font-size:11.5px">Press Ctrl+Enter to submit</span>
      <button type="submit" class="btn btn--primary btn--xs">Post comment</button>
    </div>
  </form>`;
}

function parseJsonScript<T>(root: HTMLElement, selector: string): T | null {
  const script = root.querySelector<HTMLScriptElement>(selector);
  if (!script?.textContent) {
    return null;
  }
  try {
    return JSON.parse(script.textContent) as T;
  } catch (err) {
    console.error("Failed to parse island config:", err);
    return null;
  }
}

function mountReviewWorkbench(root: HTMLElement): void {
  if (CLEANUPS.has(root)) {
    return;
  }
  const parsedConfig = parseJsonScript<ReviewWorkbenchConfig>(
    root,
    "script#review-workbench-config, script[data-review-config]",
  );
  if (!parsedConfig) {
    return;
  }
  const config: ReviewWorkbenchConfig = parsedConfig;

  const fileByPath = new Map<string, ReviewFileIndexItem>();
  for (const f of config.files ?? []) {
    fileByPath.set(f.path, f);
  }

  const fileCache = new Map<string, ReviewFilePayload>();
  const fileAnnotations = new Map<string, ServerAnnotationDescriptor[]>();
  for (const ann of config.annotations ?? []) {
    const list = fileAnnotations.get(ann.file_path) ?? [];
    list.push(ann);
    fileAnnotations.set(ann.file_path, list);
  }

  const activeComposers = new Map<
    string,
    { side: DiffSide; startLine: number; endLine: number; draft: string }
  >();

  const posStorageKey = `krakozhia.review.pos:${config.review_id}:${config.revision}:${config.compare_revision}`;
  interface SavedReviewPos {
    tab?: string;
    file?: string;
    view?: "focused" | "stream";
    diff?: "unified" | "split";
    canvasScroll?: number;
    treeScroll?: number;
    overviewScroll?: number;
  }
  function loadSavedPos(): SavedReviewPos | null {
    try {
      const raw = sessionStorage.getItem(posStorageKey);
      return raw ? (JSON.parse(raw) as SavedReviewPos) : null;
    } catch {
      return null;
    }
  }
  const savedPos = loadSavedPos();
  const initialSearch = new URLSearchParams(window.location.search);

  let currentTab =
    (initialSearch.get("tab") || config.initial_tab) ||
    savedPos?.tab ||
    "changes";
  let viewMode: "focused" | "stream" =
    config.initial_view === "focused" || config.initial_view === "stream"
      ? config.initial_view
      : savedPos?.view === "focused" || savedPos?.view === "stream"
        ? savedPos.view
        : shouldDefaultFocusedMode(config.files.length)
          ? "focused"
          : "stream";
  let diffStyle: "unified" | "split" =
    config.initial_diff === "split" || config.initial_diff === "unified"
      ? config.initial_diff
      : savedPos?.diff === "split" || savedPos?.diff === "unified"
        ? savedPos.diff
        : "unified";
  let expandUnchanged = false;
  let findingsOnly = false;
  const candidateInitialFile =
    initialSearch.get("file") || config.initial_file || savedPos?.file || "";
  let activeFilePath =
    (candidateInitialFile && fileByPath.has(candidateInitialFile) ? candidateInitialFile : "") ||
    config.files[0]?.path ||
    "";

  const canvas = root.querySelector<HTMLElement>("[data-diff-canvas]");
  const streamRoot = root.querySelector<HTMLElement>("[data-diff-stream]");
  const treeHost = root.querySelector<HTMLElement>("[data-file-tree]");
  const splitEl = root.querySelector<HTMLElement>("[data-wb-split]");
  const overviewPanel = root.querySelector<HTMLElement>('[data-wb-panel="overview"]');

  let scrollSaveTimer: number | null = null;
  function saveReviewPos(): void {
    try {
      const payload: SavedReviewPos = {
        tab: currentTab,
        file: activeFilePath,
        view: viewMode,
        diff: diffStyle,
        canvasScroll: canvas?.scrollTop ?? 0,
        treeScroll: treeHost?.scrollTop ?? 0,
        overviewScroll: overviewPanel?.scrollTop ?? 0,
      };
      sessionStorage.setItem(posStorageKey, JSON.stringify(payload));
    } catch {
      // Ignore storage quota or private mode errors.
    }
  }
  function scheduleSavePos(): void {
    if (scrollSaveTimer !== null) {
      return;
    }
    scrollSaveTimer = window.setTimeout(() => {
      scrollSaveTimer = null;
      saveReviewPos();
    }, 120);
  }

  function buildReviewStateURL(): string {
    const u = new URL(window.location.href);
    if (currentTab && currentTab !== "changes") {
      u.searchParams.set("tab", currentTab);
    } else {
      u.searchParams.delete("tab");
    }
    if (activeFilePath) {
      u.searchParams.set("file", activeFilePath);
    } else {
      u.searchParams.delete("file");
    }
    u.searchParams.set("view", viewMode);
    if (diffStyle === "split") {
      u.searchParams.set("diff", "split");
    } else {
      u.searchParams.delete("diff");
    }
    return u.toString();
  }

  function syncHistory(mode: "push" | "replace"): void {
    const nextURL = buildReviewStateURL();
    const state = {
      tab: currentTab,
      file: activeFilePath,
      view: viewMode,
      diff: diffStyle,
    };
    try {
      if (mode === "push" && nextURL !== window.location.href) {
        window.history.pushState(state, "", nextURL);
      } else {
        window.history.replaceState(state, "", nextURL);
      }
    } catch {
      // Ignore history API errors in restricted contexts.
    }
    saveReviewPos();
  }

  const virtualizer = new Virtualizer({
    overscrollSize: 800,
    intersectionObserverMargin: 2400,
  });
  if (canvas) {
    virtualizer.setup(canvas, streamRoot ?? undefined);
  }

  const mountedEntries = new Map<string, MountedDiffEntry>();
  let observer: IntersectionObserver | null = null;
  let tree: FileTree | null = null;
  let syncingTreeSelection = false;

  function syncTreeSelection(nextPath: string, prevPath?: string): void {
    if (!tree) {
      return;
    }
    syncingTreeSelection = true;
    try {
      if (prevPath && prevPath !== nextPath) {
        tree.getItem(prevPath)?.deselect();
      }
      for (const selected of tree.getSelectedPaths()) {
        if (selected !== nextPath) {
          tree.getItem(selected)?.deselect();
        }
      }
      if (nextPath) {
        tree.getItem(nextPath)?.select();
        tree.scrollToPath(nextPath);
      }
    } finally {
      syncingTreeSelection = false;
    }
  }

  function visibleFiles(): ReviewFileIndexItem[] {
    if (!config.compare_mode && findingsOnly) {
      return config.files.filter((f) => f.finding_count > 0);
    }
    return config.files;
  }

  function buildLineAnnotationsForFile(filePath: string): DiffLineAnnotation<AnnotationPayload>[] {
    const anns = fileAnnotations.get(filePath) ?? [];
    const buckets = groupFileAnnotations(anns, filePath);
    const out: DiffLineAnnotation<AnnotationPayload>[] = buckets.map((b) => ({
      side: b.side,
      lineNumber: b.lineNumber,
      metadata: { items: b.items },
    }));

    const composer = activeComposers.get(filePath);
    if (composer) {
      const existing = out.find(
        (a) => a.side === composer.side && a.lineNumber === composer.endLine,
      );
      const compMeta = {
        filePath,
        side: composer.side,
        startLine: composer.startLine,
        endLine: composer.endLine,
      };
      if (existing) {
        existing.metadata = { items: existing.metadata.items, composer: compMeta };
      } else {
        out.push({
          side: composer.side,
          lineNumber: composer.endLine,
          metadata: { items: [], composer: compMeta },
        });
      }
    }
    return out;
  }

  function renderAnnotationNode(
    annotation: DiffLineAnnotation<AnnotationPayload>,
  ): HTMLElement | undefined {
    const { items, composer } = annotation.metadata;
    if (items.length === 0 && !composer) {
      return undefined;
    }
    const wrapper = document.createElement("div");
    wrapper.className = "annotation-stack";
    const parts = items.map((item) => item.html);
    if (composer) {
      const draft = activeComposers.get(composer.filePath)?.draft ?? "";
      parts.push(
        buildComposerFormHtml({
          postUrl: `/reviews/${encodeURIComponent(config.review_id)}/htmx/comments`,
          filePath: composer.filePath,
          side: composer.side,
          startLine: composer.startLine,
          endLine: composer.endLine,
          revision: config.revision,
          compareRevision: config.compare_revision,
          draft,
        }),
      );
    }
    wrapper.innerHTML = parts.join("");

    wrapper.addEventListener("input", (ev) => {
      const target = ev.target;
      if (target instanceof HTMLTextAreaElement && composer) {
        const current = activeComposers.get(composer.filePath);
        if (current) {
          current.draft = target.value;
        }
      }
    });

    wrapper.addEventListener("click", (ev) => {
      const target = ev.target as HTMLElement | null;
      if (target?.closest("[data-cancel-composer]") && composer) {
        activeComposers.delete(composer.filePath);
        refreshMountedFileAnnotations(composer.filePath);
      }
    });

    if (window.htmx) {
      window.htmx.process(wrapper);
    }
    return wrapper;
  }

  function refreshMountedFileAnnotations(filePath: string): void {
    const entry = mountedEntries.get(filePath);
    if (!entry?.instance) {
      return;
    }
    entry.instance.setLineAnnotations(buildLineAnnotationsForFile(filePath));
    entry.instance.rerender();
  }

  function openLineComposer(filePath: string, range: SelectedLineRange): void {
    const startLine = Math.min(range.start, range.end);
    const endLine = Math.max(range.start, range.end);
    const side = normalizeReviewSide(range.endSide ?? range.side);
    const prevDraft = activeComposers.get(filePath)?.draft ?? "";
    activeComposers.set(filePath, { side, startLine, endLine, draft: prevDraft });
    refreshMountedFileAnnotations(filePath);
  }

  async function fetchFilePayload(file: ReviewFileIndexItem): Promise<ReviewFilePayload> {
    const cacheKey = config.compare_mode
      ? `cmp:${config.compare_revision}:${config.revision}:${file.path}`
      : `file:${file.id}`;
    const cached = fileCache.get(cacheKey);
    if (cached) {
      return cached;
    }
    const url = config.compare_mode
      ? `/reviews/api/reviews/${encodeURIComponent(config.review_id)}/compare-file?base=${config.compare_revision}&head=${config.revision}&path=${encodeURIComponent(file.path)}`
      : `/reviews/api/reviews/${encodeURIComponent(config.review_id)}/files/${file.id}`;
    const res = await fetch(url, { headers: { Accept: "application/json" } });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} while loading ${file.path}`);
    }
    const data = (await res.json()) as ReviewFilePayload;
    fileCache.set(cacheKey, data);
    return data;
  }

  async function hydrateEntry(entry: MountedDiffEntry): Promise<void> {
    if (entry.loaded || entry.loading || entry.collapsed) {
      return;
    }
    if (entry.file.omitted_reason) {
      entry.loaded = true;
      entry.diffHost.innerHTML = `<div class="file-card__status">Diff omitted: ${escapeHtml(entry.file.omitted_reason)}</div>`;
      return;
    }
    entry.loading = true;
    entry.diffHost.innerHTML = `<div class="file-card__status">Loading ${escapeHtml(entry.file.path)}...</div>`;
    try {
      const payload = await fetchFilePayload(entry.file);
      if (!entry.container.isConnected) {
        return;
      }
      if (payload.omitted_reason) {
        entry.loaded = true;
        entry.diffHost.innerHTML = `<div class="file-card__status">Diff omitted: ${escapeHtml(payload.omitted_reason)}</div>`;
        return;
      }
      entry.diffHost.innerHTML = "";
      const instance = new VirtualizedFileDiff<AnnotationPayload>(
        {
          theme: { dark: "gruvbox-dark-medium", light: "gruvbox-light-medium" },
          themeType: getCurrentTheme(),
          diffStyle,
          diffIndicators: "classic",
          expandUnchanged,
          disableFileHeader: true,
          enableLineSelection: true,
          enableGutterUtility: !config.compare_mode,
          onGutterUtilityClick: (range) => openLineComposer(entry.file.path, range),
          renderAnnotation: renderAnnotationNode,
          unsafeCSS: DIFF_UNSAFE_CSS,
        },
        virtualizer,
        undefined,
        getWorkerPool(),
      );

      const oldFile: FileContents = {
        name: payload.old_path || payload.path,
        contents: payload.before_content ?? "",
        cacheKey: `old:${config.review_id}:${config.compare_revision}:${config.revision}:${payload.path}`,
      };
      const newFile: FileContents = {
        name: payload.path,
        contents: payload.after_content ?? "",
        cacheKey: `new:${config.review_id}:${config.revision}:${payload.path}`,
      };

      instance.render({
        oldFile,
        newFile,
        containerWrapper: entry.diffHost,
        lineAnnotations: buildLineAnnotationsForFile(entry.file.path),
      });
      entry.instance = instance;
      entry.loaded = true;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      entry.diffHost.innerHTML = `<div class="file-card__status" style="color:var(--danger)">Failed to load file: ${escapeHtml(message)}</div>`;
    } finally {
      entry.loading = false;
    }
  }

  function buildFileBadgesHtml(file: ReviewFileIndexItem): string {
    const badges: string[] = [];
    badges.push(`<span class="badge">${escapeHtml(file.change_type)}</span>`);
    if (file.added_lines > 0) {
      badges.push(`<span class="delta-add">+${file.added_lines}</span>`);
    }
    if (file.deleted_lines > 0) {
      badges.push(`<span class="delta-del">-${file.deleted_lines}</span>`);
    }
    if (file.finding_count > 0) {
      badges.push(`<span class="badge badge--warn">${file.finding_count} findings</span>`);
    }
    if (file.open_comment_count > 0) {
      badges.push(`<span class="badge badge--info">${file.open_comment_count} comments</span>`);
    }
    return badges.join("");
  }

  function createFileCard(file: ReviewFileIndexItem): MountedDiffEntry {
    const card = document.createElement("section");
    card.className = "file-card";
    card.dataset.filePath = file.path;

    const head = document.createElement("header");
    head.className = "file-card__head";

    const viewedBtn =
      !config.compare_mode && file.id > 0
        ? `<button type="button" class="btn btn--xs ${file.viewed ? "btn--ok" : ""}" data-toggle-viewed="${file.id}" data-viewed-path="${escapeHtml(file.path)}" aria-pressed="${file.viewed ? "true" : "false"}">${file.viewed ? "Viewed" : "Mark viewed"}</button>`
        : "";

    head.innerHTML = `
      <div class="row" style="min-width:0">
        <button type="button" class="btn btn--ghost btn--xs" data-toggle-collapse aria-label="Collapse file" title="Collapse file">▾</button>
        <span class="file-card__path">${escapeHtml(file.path)}</span>
        <span class="row" data-file-badges>${buildFileBadgesHtml(file)}</span>
      </div>
      <div class="row">
        ${viewedBtn}
      </div>
    `;

    const body = document.createElement("div");
    body.className = "file-card__body";

    card.appendChild(head);
    card.appendChild(body);

    const entry: MountedDiffEntry = {
      file,
      container: card,
      diffHost: body,
      instance: null,
      loaded: false,
      loading: false,
      collapsed: false,
    };

    head.querySelector("[data-toggle-collapse]")?.addEventListener("click", () => {
      entry.collapsed = !entry.collapsed;
      body.classList.toggle("is-collapsed", entry.collapsed);
      const btn = head.querySelector<HTMLButtonElement>("[data-toggle-collapse]");
      if (btn) {
        btn.textContent = entry.collapsed ? "▸" : "▾";
      }
      if (!entry.collapsed && !entry.loaded) {
        void hydrateEntry(entry);
      }
    });

    head.querySelector<HTMLButtonElement>("[data-toggle-viewed]")?.addEventListener("click", async (ev) => {
      const btn = ev.currentTarget as HTMLButtonElement;
      const nextViewed = !file.viewed;
      btn.disabled = true;
      try {
        const res = await fetch(
          `/reviews/api/reviews/${encodeURIComponent(config.review_id)}/files/${file.id}/viewed`,
          {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ viewed: nextViewed }),
          },
        );
        if (res.ok) {
          file.viewed = nextViewed;
          btn.classList.toggle("btn--ok", nextViewed);
          btn.setAttribute("aria-pressed", nextViewed ? "true" : "false");
          btn.textContent = nextViewed ? "Viewed" : "Mark viewed";
          updateViewedCounter();
          syncTree();
        }
      } finally {
        btn.disabled = false;
      }
    });

    return entry;
  }

  function updateViewedCounter(): void {
    const counter = root.querySelector<HTMLElement>("[data-viewed-counter]");
    if (!counter) {
      return;
    }
    const viewed = config.files.filter((f) => f.viewed).length;
    counter.textContent = `Viewed ${viewed}/${config.files.length}`;
  }

  function destroyMountedDiffs(): void {
    observer?.disconnect();
    observer = null;
    for (const entry of mountedEntries.values()) {
      entry.instance?.cleanUp();
    }
    mountedEntries.clear();
    if (streamRoot) {
      streamRoot.innerHTML = "";
    }
  }

  function scrollEntryToLine(entry: MountedDiffEntry, line?: number, side?: DiffSide): void {
    if (!line || line <= 0 || !entry.instance) {
      return;
    }
    if (!expandUnchanged && entry.instance.isLineInCollapsedContext(line, side)) {
      expandUnchanged = true;
      syncToolbarButtons();
      rerenderMountedDiffs();
    }
    const pos = entry.instance.getLinePosition(line, side);
    if (pos && canvas) {
      const hostRect = entry.diffHost.getBoundingClientRect();
      const canvasRect = canvas.getBoundingClientRect();
      const targetTop =
        hostRect.top - canvasRect.top + canvas.scrollTop + pos.top - canvas.clientHeight / 2;
      canvas.scrollTo({ top: Math.max(0, targetTop), behavior: "smooth" });
      return;
    }
    entry.instance.scrollToLine(line, "center", () => {});
  }

  function renderDiffCanvas(scrollTargetLine?: number, scrollTargetSide?: DiffSide): void {
    if (!streamRoot) {
      return;
    }
    destroyMountedDiffs();
    const list = visibleFiles();
    if (list.length === 0) {
      streamRoot.innerHTML = `<div class="empty"><p class="empty__title">No files match the current filter</p><p>Switch back to All files or clear the file search filter.</p></div>`;
      return;
    }

    if (viewMode === "focused") {
      const selected = list.find((f) => f.path === activeFilePath) ?? list[0];
      activeFilePath = selected.path;
      const idx = list.findIndex((f) => f.path === selected.path);

      const navBar = document.createElement("div");
      navBar.className = "row row--between";
      navBar.style.marginBottom = "10px";
      navBar.innerHTML = `
        <span class="mono muted" style="font-size:12px">File ${idx + 1} of ${list.length}</span>
        <div class="row">
          <button type="button" class="btn btn--xs" data-file-prev ${idx <= 0 ? "disabled" : ""}>Previous</button>
          <button type="button" class="btn btn--xs" data-file-next ${idx >= list.length - 1 ? "disabled" : ""}>Next</button>
        </div>
      `;
      navBar.querySelector("[data-file-prev]")?.addEventListener("click", () => {
        if (idx > 0) {
          selectFile(list[idx - 1].path);
        }
      });
      navBar.querySelector("[data-file-next]")?.addEventListener("click", () => {
        if (idx < list.length - 1) {
          selectFile(list[idx + 1].path);
        }
      });

      streamRoot.appendChild(navBar);
      const entry = createFileCard(selected);
      mountedEntries.set(selected.path, entry);
      streamRoot.appendChild(entry.container);
      void hydrateEntry(entry).then(() => {
        scrollEntryToLine(entry, scrollTargetLine, scrollTargetSide);
      });
      return;
    }

    // Stream mode: lightweight placeholder cards hydrated on scroll.
    observer = new IntersectionObserver(
      (records) => {
        for (const rec of records) {
          if (!rec.isIntersecting) {
            continue;
          }
          const path = (rec.target as HTMLElement).dataset.filePath;
          if (!path) {
            continue;
          }
          const entry = mountedEntries.get(path);
          if (entry && !entry.loaded && !entry.loading) {
            void hydrateEntry(entry);
          }
        }
      },
      { root: canvas ?? null, rootMargin: "650px 0px" },
    );

    for (const file of list) {
      const entry = createFileCard(file);
      mountedEntries.set(file.path, entry);
      streamRoot.appendChild(entry.container);
      observer.observe(entry.container);
    }

    if (activeFilePath) {
      const target = mountedEntries.get(activeFilePath);
      if (target) {
        void hydrateEntry(target).then(() => {
          scrollEntryToLine(target, scrollTargetLine, scrollTargetSide);
        });
      }
    }
  }

  function selectFile(
    path: string,
    line?: number,
    side?: DiffSide,
    historyMode: "push" | "replace" | "none" = "push",
  ): void {
    if (!fileByPath.has(path)) {
      return;
    }
    const prevPath = activeFilePath;
    activeFilePath = path;
    syncTreeSelection(path, prevPath);
    if (historyMode !== "none") {
      syncHistory(historyMode);
    }

    if (viewMode === "focused") {
      renderDiffCanvas(line, side);
      if (canvas && (!line || line <= 0)) {
        canvas.scrollTop = 0;
      }
      return;
    }

    const entry = mountedEntries.get(path);
    if (entry) {
      if (entry.collapsed) {
        entry.collapsed = false;
        entry.diffHost.classList.remove("is-collapsed");
        const toggleBtn = entry.container.querySelector<HTMLButtonElement>("[data-toggle-collapse]");
        if (toggleBtn) {
          toggleBtn.textContent = "▾";
        }
      }
      entry.container.scrollIntoView({ block: "start", behavior: "smooth" });
      void hydrateEntry(entry).then(() => {
        scrollEntryToLine(entry, line, side);
      });
    } else {
      renderDiffCanvas(line, side);
    }
  }

  function setTab(nextTab: string, historyMode: "push" | "replace" | "none" = "push"): void {
    currentTab = nextTab;
    root.querySelectorAll<HTMLButtonElement>("[data-wb-tab]").forEach((btn) => {
      const active = btn.dataset.wbTab === nextTab;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
    root.querySelectorAll<HTMLElement>("[data-wb-panel]").forEach((panel) => {
      panel.hidden = panel.dataset.wbPanel !== nextTab;
    });
    if (historyMode !== "none") {
      syncHistory(historyMode);
    }
    window.dispatchEvent(new CustomEvent("krakozhia:render-diagrams"));
  }

  function syncTree(): void {
    const entries = buildReviewTreeEntries(config.files, {
      findingsOnly,
      compareMode: config.compare_mode,
    });
    if (!tree && treeHost) {
      tree = new FileTree({
        paths: entries.paths,
        initialExpansion: "open",
        flattenEmptyDirectories: true,
        gitStatus: entries.gitStatus,
        search: true,
        fileTreeSearchMode: "hide-non-matches",
        unsafeCSS: TREE_UNSAFE_CSS,
        onSelectionChange: (selectedPaths) => {
          if (syncingTreeSelection) {
            return;
          }
          const picked =
            selectedPaths.find((p) => p !== activeFilePath && fileByPath.has(p)) ??
            selectedPaths.find((p) => fileByPath.has(p));
          if (picked && picked !== activeFilePath) {
            selectFile(picked);
          }
        },
        renderRowDecoration: ({ item }) => {
          const meta = fileByPath.get(item.path);
          if (!meta) {
            return null;
          }
          const tokens: string[] = [];
          if (meta.finding_count > 0) {
            tokens.push(`!${meta.finding_count}`);
          }
          if (meta.open_comment_count > 0) {
            tokens.push(`#${meta.open_comment_count}`);
          }
          if (meta.viewed) {
            tokens.push("✓");
          }
          return tokens.length > 0 ? { text: tokens.join(" ") } : null;
        },
      });
      tree.render({ containerWrapper: treeHost });
      if (activeFilePath) {
        syncTreeSelection(activeFilePath);
      }
    } else if (tree) {
      tree.resetPaths(entries.paths);
      tree.setGitStatus(entries.gitStatus);
      if (activeFilePath && entries.paths.includes(activeFilePath)) {
        syncTreeSelection(activeFilePath);
      }
    }
  }

  async function reloadAnnotationsFromServer(onlyFile?: string): Promise<void> {
    if (config.compare_mode) {
      return;
    }
    const params = new URLSearchParams();
    if (config.revision > 0) {
      params.set("revision", String(config.revision));
    }
    if (onlyFile) {
      params.set("file", onlyFile);
    }
    const qs = params.toString();
    const url = `/reviews/${encodeURIComponent(config.review_id)}/partials/annotations${qs ? `?${qs}` : ""}`;
    const res = await fetch(url, { headers: { Accept: "application/json" } });
    if (!res.ok) {
      return;
    }
    const payload = (await res.json()) as ReviewAnnotationsResponse | ServerAnnotationDescriptor[];
    const items = Array.isArray(payload) ? payload : (payload.annotations ?? []);

    if (!Array.isArray(payload)) {
      let findingsFilterSetChanged = false;
      for (const updated of payload.files ?? []) {
        const existing = fileByPath.get(updated.path);
        if (!existing) {
          continue;
        }
        const hadFindings = existing.finding_count > 0;
        const nowHasFindings = updated.finding_count > 0;
        if (hadFindings !== nowHasFindings) {
          findingsFilterSetChanged = true;
        }
        existing.finding_count = updated.finding_count;
        existing.open_comment_count = updated.open_comment_count;
        existing.viewed = updated.viewed;

        const mounted = mountedEntries.get(updated.path);
        if (mounted) {
          const badgeHost = mounted.container.querySelector<HTMLElement>("[data-file-badges]");
          if (badgeHost) {
            badgeHost.innerHTML = buildFileBadgesHtml(existing);
          }
          const viewedBtn = mounted.container.querySelector<HTMLButtonElement>("[data-toggle-viewed]");
          if (viewedBtn) {
            viewedBtn.classList.toggle("btn--ok", existing.viewed);
            viewedBtn.setAttribute("aria-pressed", existing.viewed ? "true" : "false");
            viewedBtn.textContent = existing.viewed ? "Viewed" : "Mark viewed";
          }
        }
      }
      const findingsTab = root.querySelector<HTMLElement>('[data-tab-count="findings"]');
      if (findingsTab && typeof payload.actionable_count === "number") {
        findingsTab.textContent = String(payload.actionable_count);
      }
      const discussionTab = root.querySelector<HTMLElement>('[data-tab-count="discussion"]');
      if (discussionTab && typeof payload.discussion_count === "number") {
        discussionTab.textContent = String(payload.discussion_count);
      }
      updateViewedCounter();
      syncTree();
      if (findingsOnly && findingsFilterSetChanged && activeComposers.size === 0) {
        renderDiffCanvas();
      }
    }

    if (onlyFile) {
      fileAnnotations.set(onlyFile, items);
      refreshMountedFileAnnotations(onlyFile);
      return;
    }
    fileAnnotations.clear();
    for (const item of items) {
      const list = fileAnnotations.get(item.file_path) ?? [];
      list.push(item);
      fileAnnotations.set(item.file_path, list);
    }
    for (const path of mountedEntries.keys()) {
      refreshMountedFileAnnotations(path);
    }
  }

  function syncToolbarButtons(): void {
    root.querySelectorAll<HTMLButtonElement>("[data-view-mode]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.dataset.viewMode === viewMode);
    });
    root.querySelectorAll<HTMLButtonElement>("[data-diff-style]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.dataset.diffStyle === diffStyle);
    });
    root.querySelectorAll<HTMLButtonElement>("[data-tree-mode]").forEach((btn) => {
      const active = (btn.dataset.treeMode === "findings") === findingsOnly;
      btn.classList.toggle("is-active", active);
    });
    const expandBtn = root.querySelector<HTMLButtonElement>("[data-expand-unchanged]");
    if (expandBtn) {
      expandBtn.classList.toggle("is-active", expandUnchanged);
      expandBtn.setAttribute("aria-pressed", expandUnchanged ? "true" : "false");
    }
  }

  function rerenderMountedDiffs(): void {
    for (const entry of mountedEntries.values()) {
      if (!entry.instance) {
        continue;
      }
      entry.instance.setOptions({
        theme: { dark: "gruvbox-dark-medium", light: "gruvbox-light-medium" },
        themeType: getCurrentTheme(),
        diffStyle,
        diffIndicators: "classic",
        expandUnchanged,
        disableFileHeader: true,
        enableLineSelection: true,
        enableGutterUtility: !config.compare_mode,
        onGutterUtilityClick: (range) => openLineComposer(entry.file.path, range),
        renderAnnotation: renderAnnotationNode,
        unsafeCSS: DIFF_UNSAFE_CSS,
      });
      entry.instance.rerender();
    }
  }

  function triggerJumpElement(jumpEl: Element): void {
    const targetFile = jumpEl.getAttribute("data-jump-file") || "";
    if (!targetFile) {
      return;
    }
    const lineNum = Number.parseInt(jumpEl.getAttribute("data-jump-line") || "0", 10);
    const rawSide = jumpEl.getAttribute("data-jump-side") || "";
    const jumpSide = rawSide ? normalizeReviewSide(rawSide) : undefined;
    saveReviewPos();
    setTab("changes", "none");
    if (findingsOnly && !visibleFiles().some((f) => f.path === targetFile)) {
      findingsOnly = false;
      syncToolbarButtons();
      syncTree();
    }
    selectFile(targetFile, Number.isFinite(lineNum) ? lineNum : undefined, jumpSide, "push");
  }

  const onRootClick = (ev: Event) => {
    const target = ev.target as Element | null;
    if (!target) {
      return;
    }

    const tabBtn = target.closest<HTMLButtonElement>("[data-wb-tab]");
    if (tabBtn?.dataset.wbTab) {
      setTab(tabBtn.dataset.wbTab, "push");
      return;
    }

    const jumpBtn = target.closest("[data-jump-file]");
    if (jumpBtn) {
      triggerJumpElement(jumpBtn);
      return;
    }

    const viewBtn = target.closest<HTMLButtonElement>("[data-view-mode]");
    if (viewBtn?.dataset.viewMode === "focused" || viewBtn?.dataset.viewMode === "stream") {
      viewMode = viewBtn.dataset.viewMode;
      syncToolbarButtons();
      syncHistory("replace");
      renderDiffCanvas();
      return;
    }

    const styleBtn = target.closest<HTMLButtonElement>("[data-diff-style]");
    if (styleBtn?.dataset.diffStyle === "unified" || styleBtn?.dataset.diffStyle === "split") {
      diffStyle = styleBtn.dataset.diffStyle;
      syncToolbarButtons();
      syncHistory("replace");
      rerenderMountedDiffs();
      return;
    }

    if (target.closest("[data-expand-unchanged]")) {
      expandUnchanged = !expandUnchanged;
      syncToolbarButtons();
      rerenderMountedDiffs();
      return;
    }

    const treeModeBtn = target.closest<HTMLButtonElement>("[data-tree-mode]");
    if (treeModeBtn?.dataset.treeMode) {
      findingsOnly = treeModeBtn.dataset.treeMode === "findings";
      syncToolbarButtons();
      syncTree();
      renderDiffCanvas();
      return;
    }

    if (target.closest("[data-tree-toggle]")) {
      splitEl?.classList.toggle("tree-collapsed");
    }
  };

  root.addEventListener("click", onRootClick);

  const filterInput = root.querySelector<HTMLInputElement>("[data-file-filter]");
  const onFilterInput = () => {
    tree?.setSearch(filterInput?.value.trim() || null);
  };
  filterInput?.addEventListener("input", onFilterInput);

  const onThemeChange = (ev: Event) => {
    const next = (ev as CustomEvent<{ theme: "dark" | "light" }>).detail?.theme ?? getCurrentTheme();
    for (const entry of mountedEntries.values()) {
      entry.instance?.setThemeType(next);
    }
  };
  window.addEventListener("krakozhia:theme", onThemeChange);

  const onRefreshAnnotations = (ev: Event) => {
    const detail = (ev as CustomEvent<{ file?: string; closeComposer?: string }>).detail;
    if (detail?.closeComposer) {
      activeComposers.delete(detail.closeComposer);
    }
    void reloadAnnotationsFromServer(detail?.file);
  };
  document.body.addEventListener("krakozhia:refresh-annotations", onRefreshAnnotations);

  // Targeted SSE updates: refresh only lightweight HTML fragments and annotations.
  let sse: EventSource | null = null;
  let refreshTimer: number | null = null;
  const pendingTargets = new Set<string>();

  function hasUnsavedDrafts(): boolean {
    if (activeComposers.size > 0) {
      return true;
    }
    return Array.from(root.querySelectorAll<HTMLTextAreaElement>("textarea")).some(
      (ta) => ta.value.trim().length > 0,
    );
  }

  function snapshotPanelDrafts(el: HTMLElement): Map<string, { value: string; open: boolean }> {
    const drafts = new Map<string, { value: string; open: boolean }>();
    el.querySelectorAll<HTMLTextAreaElement>("textarea").forEach((ta, i) => {
      if (!ta.value.trim()) {
        return;
      }
      const key = ta.closest("form")?.getAttribute("data-form-key") || String(i);
      const details = ta.closest("details");
      drafts.set(key, { value: ta.value, open: Boolean(details?.open) });
    });
    return drafts;
  }

  function restorePanelDrafts(id: string, drafts: Map<string, { value: string; open: boolean }>): void {
    if (drafts.size === 0) {
      return;
    }
    const next = document.getElementById(id);
    if (!next) {
      return;
    }
    next.querySelectorAll<HTMLTextAreaElement>("textarea").forEach((ta, i) => {
      const key = ta.closest("form")?.getAttribute("data-form-key") || String(i);
      const saved = drafts.get(key);
      if (saved) {
        ta.value = saved.value;
        const details = ta.closest("details");
        if (details && saved.open) {
          details.open = true;
        }
      }
    });
  }

  function showRevisionNotice(html: string): void {
    const bar = document.getElementById("revision-notice-bar");
    if (!bar) {
      return;
    }
    bar.innerHTML = html;
    bar.hidden = false;
  }

  function schedulePartialRefresh(targets: string[], reloadAnns = false): void {
    for (const t of targets) {
      pendingTargets.add(t);
    }
    if (reloadAnns) {
      pendingTargets.add("__annotations__");
    }
    if (refreshTimer !== null) {
      return;
    }
    refreshTimer = window.setTimeout(() => {
      refreshTimer = null;
      const batch = Array.from(pendingTargets);
      pendingTargets.clear();
      const base = `/reviews/${encodeURIComponent(config.review_id)}/partials`;
      for (const item of batch) {
        if (item === "__annotations__") {
          void reloadAnnotationsFromServer();
          continue;
        }
        const el = document.getElementById(item);
        if (el && window.htmx) {
          const partialPath = el.dataset.partialUrl || `${base}/${item}`;
          const drafts =
            item === "discussion-panel" || item === "findings-panel"
              ? snapshotPanelDrafts(el)
              : null;
          void window.htmx
            .ajax("get", partialPath, { source: el, target: el, swap: "outerHTML" })
            .then(() => {
              if (drafts) {
                restorePanelDrafts(item, drafts);
              }
            });
        }
      }
    }, 150);
  }

  if (typeof EventSource !== "undefined") {
    sse = new EventSource(`/reviews/api/reviews/${encodeURIComponent(config.review_id)}/events`);
    const onPresence = (ev: MessageEvent) => {
      try {
        const msg = JSON.parse(ev.data) as { agent_status?: string };
        const online = msg.agent_status === "listening" || msg.agent_status === "replying";
        const prev = root.dataset.agentOnline;
        const nextStr = online ? "true" : "false";
        root.dataset.agentOnline = nextStr;
        root.querySelectorAll<HTMLElement>("[data-presence-label]").forEach((el) => {
          el.textContent =
            msg.agent_status === "replying"
              ? "Agent replying"
              : online
                ? "Agent online"
                : "Agent offline";
        });
        root.querySelectorAll<HTMLElement>("[data-presence-dot]").forEach((el) => {
          el.classList.toggle("badge--ok", online);
          el.classList.toggle("badge--warn", !online);
        });
        if (prev !== undefined && prev !== nextStr) {
          schedulePartialRefresh(["audit-strip", "fix-queue-bar", "findings-panel"], true);
        }
      } catch {
        // Ignore malformed SSE payload.
      }
    };
    sse.addEventListener("presence", onPresence);
    sse.addEventListener("audit.updated", () => {
      schedulePartialRefresh(
        ["review-header-actions", "audit-strip", "fix-queue-bar", "findings-panel"],
        true,
      );
    });
    sse.addEventListener("findings.fix_approved", () => {
      schedulePartialRefresh(
        ["review-header-actions", "audit-strip", "fix-queue-bar", "findings-panel"],
        true,
      );
    });
    const onComment = () => {
      schedulePartialRefresh(["review-header-actions", "discussion-panel"], true);
    };
    sse.addEventListener("comment.created", onComment);
    sse.addEventListener("comment.replied", onComment);
    sse.addEventListener("comment.status", onComment);
    sse.addEventListener("review.status", () => {
      schedulePartialRefresh(
        ["review-header-actions", "audit-strip", "fix-queue-bar", "findings-panel"],
        true,
      );
    });
    sse.addEventListener("revision.ready", (ev: MessageEvent) => {
      try {
        const msg = JSON.parse(ev.data) as { revision?: number };
        if (!msg.revision) {
          return;
        }
        const revURL = `/reviews/${encodeURIComponent(config.review_id)}?revision=${msg.revision}`;
        if (msg.revision === config.revision && config.revision_status === "draft") {
          config.revision_status = "ready";
          if (!hasUnsavedDrafts()) {
            window.location.reload();
          } else {
            schedulePartialRefresh(
              ["review-header-actions", "audit-strip", "fix-queue-bar", "findings-panel"],
              true,
            );
            showRevisionNotice(
              `<div class="row"><span>Revision r${msg.revision} is now ready.</span></div><div class="row"><a class="btn btn--primary btn--xs" href="${escapeHtml(revURL)}">Reload full overview</a></div>`,
            );
          }
          return;
        }
        if (msg.revision > config.revision) {
          const cmpURL = `/reviews/${encodeURIComponent(config.review_id)}?revision=${msg.revision}&compare=${config.revision}`;
          showRevisionNotice(
            `<div class="row"><span>New revision r${msg.revision} is ready.</span></div><div class="row"><a class="btn btn--xs" href="${escapeHtml(cmpURL)}">Compare r${config.revision}..r${msg.revision}</a><a class="btn btn--primary btn--xs" href="${escapeHtml(revURL)}">Open r${msg.revision}</a></div>`,
          );
        }
      } catch {
        // Ignore malformed SSE payload.
      }
    });
    sse.addEventListener("review.deleted", () => {
      window.location.href = "/reviews";
    });
  }

  const onRootKeyDown = (ev: KeyboardEvent) => {
    if (ev.key !== "Enter" && ev.key !== " ") {
      return;
    }
    const target = ev.target as Element | null;
    const jumpNode = target?.closest(".diagram-svg-node[data-jump-file]");
    if (jumpNode) {
      ev.preventDefault();
      triggerJumpElement(jumpNode);
    }
  };
  root.addEventListener("keydown", onRootKeyDown);

  const onPopState = () => {
    const params = new URLSearchParams(window.location.search);
    const nextTab = params.get("tab") || "changes";
    const nextView = params.get("view");
    const nextDiff = params.get("diff");
    const nextFile = params.get("file") || "";

    let needsCanvasRerender = false;
    if ((nextView === "focused" || nextView === "stream") && nextView !== viewMode) {
      viewMode = nextView;
      needsCanvasRerender = true;
    }
    if ((nextDiff === "unified" || nextDiff === "split") && nextDiff !== diffStyle) {
      diffStyle = nextDiff;
      syncToolbarButtons();
      rerenderMountedDiffs();
    } else if (nextDiff === null && diffStyle !== "unified") {
      diffStyle = "unified";
      syncToolbarButtons();
      rerenderMountedDiffs();
    }
    syncToolbarButtons();
    setTab(nextTab, "none");

    if (nextFile && fileByPath.has(nextFile) && (nextFile !== activeFilePath || needsCanvasRerender)) {
      selectFile(nextFile, undefined, undefined, "none");
    } else if (needsCanvasRerender) {
      renderDiffCanvas();
    }
    if (nextTab === "overview" && overviewPanel) {
      const latestSaved = loadSavedPos();
      if (latestSaved?.overviewScroll) {
        overviewPanel.scrollTop = latestSaved.overviewScroll;
      }
    }
  };
  window.addEventListener("popstate", onPopState);
  canvas?.addEventListener("scroll", scheduleSavePos, { passive: true });
  treeHost?.addEventListener("scroll", scheduleSavePos, { passive: true });
  overviewPanel?.addEventListener("scroll", scheduleSavePos, { passive: true });
  window.addEventListener("pagehide", saveReviewPos);

  setTab(currentTab, "none");
  syncToolbarButtons();
  updateViewedCounter();
  syncTree();
  renderDiffCanvas();
  syncHistory("replace");

  if (savedPos) {
    requestAnimationFrame(() => {
      if (treeHost && typeof savedPos.treeScroll === "number" && savedPos.treeScroll > 0) {
        treeHost.scrollTop = savedPos.treeScroll;
      }
      if (
        canvas &&
        savedPos.file === activeFilePath &&
        typeof savedPos.canvasScroll === "number" &&
        savedPos.canvasScroll > 0
      ) {
        canvas.scrollTop = savedPos.canvasScroll;
      }
      if (
        overviewPanel &&
        currentTab === "overview" &&
        typeof savedPos.overviewScroll === "number" &&
        savedPos.overviewScroll > 0
      ) {
        overviewPanel.scrollTop = savedPos.overviewScroll;
      }
    });
  }

  CLEANUPS.set(root, () => {
    if (refreshTimer !== null) {
      window.clearTimeout(refreshTimer);
    }
    if (scrollSaveTimer !== null) {
      window.clearTimeout(scrollSaveTimer);
    }
    sse?.close();
    root.removeEventListener("click", onRootClick);
    root.removeEventListener("keydown", onRootKeyDown);
    window.removeEventListener("popstate", onPopState);
    canvas?.removeEventListener("scroll", scheduleSavePos);
    treeHost?.removeEventListener("scroll", scheduleSavePos);
    overviewPanel?.removeEventListener("scroll", scheduleSavePos);
    window.removeEventListener("pagehide", saveReviewPos);
    filterInput?.removeEventListener("input", onFilterInput);
    window.removeEventListener("krakozhia:theme", onThemeChange);
    document.body.removeEventListener("krakozhia:refresh-annotations", onRefreshAnnotations);
    destroyMountedDiffs();
    tree?.cleanUp();
    virtualizer.cleanUp();
    CLEANUPS.delete(root);
  });
}

function sliceLines(content: string, startLine?: number, endLine?: number): string {
  if (!startLine || startLine <= 0) {
    return content;
  }
  const lines = content.split("\n");
  const from = Math.max(0, startLine - 1);
  const to = endLine && endLine >= startLine ? Math.min(lines.length, endLine) : lines.length;
  return lines.slice(from, to).join("\n");
}

function mountTutorialWorkbench(root: HTMLElement): void {
  if (CLEANUPS.has(root)) {
    return;
  }
  const parsedConfig = parseJsonScript<TutorialWorkbenchConfig>(
    root,
    "script#tutorial-workbench-config, script[data-tutorial-config]",
  );
  if (!parsedConfig) {
    return;
  }
  const config: TutorialWorkbenchConfig = parsedConfig;

  const canvas = root.querySelector<HTMLElement>("[data-tutorial-canvas]");
  const hostEl = root.querySelector<HTMLElement>("[data-tutorial-files]");
  if (!hostEl) {
    return;
  }
  const host: HTMLElement = hostEl;

  let viewMode = config.view_mode;
  let revealed = !config.build_mode;
  let payloads: TutorialFilePayload[] | null = null;
  let annotations = (config.annotations ?? []).slice();

  const virtualizer = new Virtualizer({
    overscrollSize: 600,
    intersectionObserverMargin: 1800,
  });
  if (canvas) {
    virtualizer.setup(canvas, host);
  }

  const activeDiffs: Array<VirtualizedFileDiff<AnnotationPayload>> = [];
  const activeFiles: Array<VirtualizedFile<AnnotationPayload>> = [];
  const renderedCards = new Map<
    string,
    {
      card: HTMLElement;
      diff?: VirtualizedFileDiff<AnnotationPayload>;
      file?: VirtualizedFile<AnnotationPayload>;
      lineOffset: number;
    }
  >();
  const activeComposers = new Map<
    string,
    { side: DiffSide; startLine: number; endLine: number; draft: string }
  >();

  function clearInstances(): void {
    for (const d of activeDiffs) {
      d.cleanUp();
    }
    for (const f of activeFiles) {
      f.cleanUp();
    }
    activeDiffs.length = 0;
    activeFiles.length = 0;
    renderedCards.clear();
    host.innerHTML = "";
  }

  function openTutorialComposer(
    filePath: string,
    range: SelectedLineRange,
    lineOffset: number,
    plainFile: boolean,
  ): void {
    const startLine = Math.min(range.start, range.end) + lineOffset;
    const endLine = Math.max(range.start, range.end) + lineOffset;
    const side: DiffSide = plainFile ? "additions" : normalizeReviewSide(range.endSide ?? range.side);
    const prevDraft = activeComposers.get(filePath)?.draft ?? "";
    activeComposers.set(filePath, { side, startLine, endLine, draft: prevDraft });
    renderFiles();
  }

  function renderAnnotationHtml(meta: AnnotationPayload): HTMLElement | undefined {
    if (meta.items.length === 0 && !meta.composer) {
      return undefined;
    }
    const wrapper = document.createElement("div");
    wrapper.className = "annotation-stack";
    const parts = meta.items.map((item) => item.html);
    if (meta.composer) {
      const draft = activeComposers.get(meta.composer.filePath)?.draft ?? "";
      parts.push(
        buildComposerFormHtml({
          postUrl: `/tutorials/${encodeURIComponent(config.tutorial_id)}/htmx/comments`,
          filePath: meta.composer.filePath,
          side: meta.composer.side,
          serverSideOverride: viewMode !== "diff" ? "file" : undefined,
          startLine: meta.composer.startLine,
          endLine: meta.composer.endLine,
          stepIndex: config.step_index,
          draft,
        }),
      );
    }
    wrapper.innerHTML = parts.join("");
    wrapper.addEventListener("input", (ev) => {
      if (ev.target instanceof HTMLTextAreaElement && meta.composer) {
        const cur = activeComposers.get(meta.composer.filePath);
        if (cur) {
          cur.draft = ev.target.value;
        }
      }
    });
    wrapper.addEventListener("click", (ev) => {
      if ((ev.target as HTMLElement | null)?.closest("[data-cancel-composer]") && meta.composer) {
        activeComposers.delete(meta.composer.filePath);
        renderFiles();
      }
    });
    if (window.htmx) {
      window.htmx.process(wrapper);
    }
    return wrapper;
  }

  function renderFiles(): void {
    if (!payloads) {
      return;
    }
    clearInstances();
    const skipRiskOnly = config.build_mode && !revealed;

    const entriesToRender: TutorialFileMetaConfig[] = [];
    if (viewMode === "guided") {
      entriesToRender.push(...config.files);
    } else {
      const seenPaths = new Set<string>();
      for (const fm of config.files) {
        if (!seenPaths.has(fm.path)) {
          seenPaths.add(fm.path);
          entriesToRender.push(fm);
        }
      }
    }

    for (const fileMeta of entriesToRender) {
      const payload = payloads.find((p) => p.path === fileMeta.path);
      if (!payload) {
        continue;
      }
      const card = document.createElement("section");
      card.className = "file-card";
      card.dataset.filePath = payload.path;
      const rangeBadge =
        viewMode === "guided" && (fileMeta.start_line || fileMeta.end_line)
          ? `<span class="badge mono">L${fileMeta.start_line ?? 1}-${fileMeta.end_line ?? "end"}</span>`
          : "";
      card.innerHTML = `
        <header class="file-card__head">
          <div class="row">
            <span class="file-card__path">${escapeHtml(payload.path)}</span>
            <span class="badge">${escapeHtml(payload.change_type)}</span>
            ${rangeBadge}
          </div>
          ${fileMeta.explanation ? `<span class="muted" style="font-size:12px">${escapeHtml(fileMeta.explanation)}</span>` : ""}
        </header>
        <div class="file-card__body" data-file-body></div>
      `;
      host.appendChild(card);
      const body = card.querySelector<HTMLElement>("[data-file-body]")!;

      if (payload.omitted_reason) {
        body.innerHTML = `<div class="file-card__status">File omitted: ${escapeHtml(payload.omitted_reason)}</div>`;
        renderedCards.set(payload.path, { card, lineOffset: 0 });
        continue;
      }

      // Build Mode hides implementation code until the learner clicks Reveal,
      // while keeping skip-risk warnings and Q&A comment threads visible.
      if (skipRiskOnly) {
        const visibleBuckets = groupFileAnnotations(annotations, payload.path, {
          plainFileOnly: true,
          skipRiskOnly: true,
        });
        const isGuidedBounds =
          viewMode === "guided" &&
          ((fileMeta.start_line ?? 0) > 1 || (fileMeta.end_line ?? 0) > 0);
        const startBound = fileMeta.start_line ?? 1;
        const endBound = fileMeta.end_line ?? Number.MAX_SAFE_INTEGER;
        const visibleHtml: string[] = [];
        for (const b of visibleBuckets) {
          if (isGuidedBounds && b.lineNumber > 0 && (b.lineNumber < startBound || b.lineNumber > endBound)) {
            continue;
          }
          for (const item of b.items) {
            visibleHtml.push(item.html);
          }
        }
        body.innerHTML = `
          <div class="file-card__status stack stack--sm" style="text-align:left">
            <div class="row row--between">
              <span class="muted">Implementation hidden in Build Mode. Implement this section yourself, then reveal code to compare.</span>
              <button type="button" class="btn btn--xs" data-tutorial-reveal>Reveal code &amp; notes</button>
            </div>
            ${visibleHtml.length > 0 ? `<div class="annotation-stack">${visibleHtml.join("")}</div>` : ""}
          </div>
        `;
        if (window.htmx) {
          window.htmx.process(body);
        }
        if (!renderedCards.has(payload.path)) {
          renderedCards.set(payload.path, { card, lineOffset: 0 });
        }
        continue;
      }

      if (viewMode === "diff") {
        const buckets = groupFileAnnotations(annotations, payload.path, { skipRiskOnly: false });
        const lineAnnotations: DiffLineAnnotation<AnnotationPayload>[] = buckets.map((b) => ({
          side: b.side,
          lineNumber: b.lineNumber,
          metadata: { items: b.items },
        }));
        const comp = activeComposers.get(payload.path);
        if (comp) {
          const compMeta = {
            filePath: payload.path,
            side: comp.side,
            startLine: comp.startLine,
            endLine: comp.endLine,
          };
          const existing = lineAnnotations.find(
            (a) => a.side === comp.side && a.lineNumber === comp.endLine,
          );
          if (existing) {
            existing.metadata = { items: existing.metadata.items, composer: compMeta };
          } else {
            lineAnnotations.push({
              side: comp.side,
              lineNumber: comp.endLine,
              metadata: { items: [], composer: compMeta },
            });
          }
        }
        const diff = new VirtualizedFileDiff<AnnotationPayload>(
          {
            theme: { dark: "gruvbox-dark-medium", light: "gruvbox-light-medium" },
            themeType: getCurrentTheme(),
            diffStyle: "unified",
            disableFileHeader: true,
            enableLineSelection: true,
            enableGutterUtility: true,
            onGutterUtilityClick: (range) => openTutorialComposer(payload.path, range, 0, false),
            renderAnnotation: (ann) => renderAnnotationHtml(ann.metadata),
            unsafeCSS: DIFF_UNSAFE_CSS,
          },
          virtualizer,
          undefined,
          getWorkerPool(),
        );
        diff.render({
          oldFile: { name: payload.old_path || payload.path, contents: payload.before_content ?? "" },
          newFile: { name: payload.path, contents: payload.after_content ?? "" },
          containerWrapper: body,
          lineAnnotations,
        });
        activeDiffs.push(diff);
        renderedCards.set(payload.path, { card, diff, lineOffset: 0 });
      } else {
        // Guided and Full files show final after_content (falling back to before_content on deleted files).
        const fullText =
          payload.change_type === "deleted"
            ? (payload.before_content ?? "")
            : (payload.after_content ?? "");
        const isGuidedSlice =
          viewMode === "guided" &&
          ((fileMeta.start_line ?? 0) > 1 || (fileMeta.end_line ?? 0) > 0);
        const lineOffset = isGuidedSlice ? Math.max(0, (fileMeta.start_line ?? 1) - 1) : 0;
        const contents = isGuidedSlice
          ? sliceLines(fullText, fileMeta.start_line, fileMeta.end_line)
          : fullText;
        const maxSliceLine = contents.split("\n").length;
        const buckets = groupFileAnnotations(annotations, payload.path, {
          plainFileOnly: true,
          skipRiskOnly: false,
        });
        const lineAnnotations: LineAnnotation<AnnotationPayload>[] = [];
        for (const b of buckets) {
          const mappedLine = b.lineNumber > 0 ? b.lineNumber - lineOffset : 0;
          if (isGuidedSlice && (mappedLine < 1 || mappedLine > maxSliceLine)) {
            continue;
          }
          lineAnnotations.push({
            lineNumber: mappedLine,
            metadata: { items: b.items },
          });
        }
        const comp = activeComposers.get(payload.path);
        if (comp) {
          const mappedCompLine = comp.endLine - lineOffset;
          if (!isGuidedSlice || (mappedCompLine >= 1 && mappedCompLine <= maxSliceLine)) {
            const compMeta = {
              filePath: payload.path,
              side: "additions" as DiffSide,
              startLine: comp.startLine,
              endLine: comp.endLine,
            };
            const existing = lineAnnotations.find((a) => a.lineNumber === mappedCompLine);
            if (existing) {
              existing.metadata = { items: existing.metadata.items, composer: compMeta };
            } else {
              lineAnnotations.push({
                lineNumber: mappedCompLine,
                metadata: { items: [], composer: compMeta },
              });
            }
          }
        }
        const fileView = new VirtualizedFile<AnnotationPayload>(
          {
            theme: { dark: "gruvbox-dark-medium", light: "gruvbox-light-medium" },
            themeType: getCurrentTheme(),
            disableFileHeader: true,
            enableLineSelection: true,
            enableGutterUtility: true,
            onGutterUtilityClick: (range) =>
              openTutorialComposer(payload.path, range, lineOffset, true),
            renderAnnotation: (ann) => renderAnnotationHtml(ann.metadata),
            unsafeCSS: DIFF_UNSAFE_CSS,
          },
          virtualizer,
          undefined,
          getWorkerPool(),
        );
        fileView.render({
          file: { name: payload.path, contents },
          containerWrapper: body,
          lineAnnotations,
        });
        activeFiles.push(fileView);
        if (!renderedCards.has(payload.path)) {
          renderedCards.set(payload.path, { card, file: fileView, lineOffset });
        }
      }
    }
  }

  function jumpToTutorialFile(filePath: string, line?: number): void {
    const target = renderedCards.get(filePath);
    if (!target) {
      return;
    }
    target.card.scrollIntoView({ block: "start", behavior: "smooth" });
    if (line && line > 0) {
      if (target.diff) {
        target.diff.scrollToLine(line, "center", () => {});
      } else if (target.file) {
        const mapped = Math.max(1, line - target.lineOffset);
        target.file.scrollToLine(mapped, "center", () => {});
      }
    }
  }

  async function loadStepFiles(): Promise<void> {
    host.innerHTML = `<div class="file-card__status">Loading step files...</div>`;
    try {
      const res = await fetch(
        `/tutorials/api/tutorials/${encodeURIComponent(config.tutorial_id)}/steps/${config.step_index}/files`,
        { headers: { Accept: "application/json" } },
      );
      if (!res.ok) {
        throw new Error(`HTTP ${res.status}`);
      }
      const data = (await res.json()) as { files?: TutorialFilePayload[] } | TutorialFilePayload[];
      payloads = Array.isArray(data) ? data : (data.files ?? []);
      renderFiles();
      if (config.initial_file) {
        jumpToTutorialFile(config.initial_file, config.initial_line);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      host.innerHTML = `<div class="file-card__status" style="color:var(--danger)">Failed to load step files: ${escapeHtml(msg)}</div>`;
    }
  }

  const onClick = (ev: Event) => {
    const target = ev.target as HTMLElement | null;
    const modeBtn = target?.closest<HTMLButtonElement>("[data-tutorial-mode]");
    if (
      modeBtn?.dataset.tutorialMode === "guided" ||
      modeBtn?.dataset.tutorialMode === "diff" ||
      modeBtn?.dataset.tutorialMode === "full"
    ) {
      viewMode = modeBtn.dataset.tutorialMode;
      root.querySelectorAll<HTMLButtonElement>("[data-tutorial-mode]").forEach((b) => {
        b.classList.toggle("is-active", b.dataset.tutorialMode === viewMode);
      });
      renderFiles();
      return;
    }
    if (target?.closest("[data-tutorial-reveal]")) {
      revealed = !revealed;
      const btn = root.querySelector<HTMLButtonElement>("[data-tutorial-reveal]");
      if (btn) {
        btn.textContent = revealed ? "Hide code & notes" : "Reveal code & notes";
      }
      renderFiles();
      return;
    }
    const jumpBtn = target?.closest<HTMLElement>("[data-jump-file]");
    if (jumpBtn?.dataset.jumpFile) {
      const lineNum = Number.parseInt(jumpBtn.dataset.jumpLine || "0", 10);
      jumpToTutorialFile(jumpBtn.dataset.jumpFile, Number.isFinite(lineNum) ? lineNum : undefined);
    }
  };
  root.addEventListener("click", onClick);

  const onTheme = (ev: Event) => {
    const next = (ev as CustomEvent<{ theme: "dark" | "light" }>).detail?.theme ?? getCurrentTheme();
    for (const d of activeDiffs) {
      d.setThemeType(next);
    }
    for (const f of activeFiles) {
      f.setThemeType(next);
    }
  };
  window.addEventListener("krakozhia:theme", onTheme);

  const onRefreshTutorialAnnotations = async (ev: Event) => {
    const detail = (ev as CustomEvent<{ closeComposer?: string }>).detail;
    if (detail?.closeComposer) {
      activeComposers.delete(detail.closeComposer);
    }
    const res = await fetch(
      `/tutorials/${encodeURIComponent(config.tutorial_id)}/partials/annotations?step=${config.step_index}`,
    );
    if (res.ok) {
      annotations = (await res.json()) as ServerAnnotationDescriptor[];
      renderFiles();
    }
  };
  document.body.addEventListener("krakozhia:refresh-tutorial-annotations", onRefreshTutorialAnnotations);

  void loadStepFiles();

  CLEANUPS.set(root, () => {
    root.removeEventListener("click", onClick);
    window.removeEventListener("krakozhia:theme", onTheme);
    document.body.removeEventListener("krakozhia:refresh-tutorial-annotations", onRefreshTutorialAnnotations);
    clearInstances();
    virtualizer.cleanUp();
    CLEANUPS.delete(root);
  });
}

function mountAll(scope: ParentNode = document): void {
  scope.querySelectorAll<HTMLElement>("[data-review-workbench]").forEach(mountReviewWorkbench);
  scope.querySelectorAll<HTMLElement>("[data-tutorial-workbench]").forEach(mountTutorialWorkbench);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", () => mountAll(document), { once: true });
} else {
  mountAll(document);
}

document.body.addEventListener("htmx:afterSwap", (ev) => {
  const target = (ev as CustomEvent<{ target?: HTMLElement }>).detail?.target;
  if (target) {
    mountAll(target);
  }
});

document.body.addEventListener("htmx:beforeCleanupElement", (ev) => {
  const target = ev.target as HTMLElement | null;
  if (!target) {
    return;
  }
  const cleanup = CLEANUPS.get(target);
  if (cleanup) {
    cleanup();
  }
  target.querySelectorAll<HTMLElement>("[data-review-workbench], [data-tutorial-workbench]").forEach((el) => {
    CLEANUPS.get(el)?.();
  });
});
