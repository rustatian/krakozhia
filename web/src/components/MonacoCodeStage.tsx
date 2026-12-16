import { useCallback, useEffect, useRef, useState } from "react";
import { MessageSquarePlus, X } from "lucide-react";
import { resolveLanguageId, shikiThemeName, type UITheme } from "../lib/highlight";
import { applyMonacoTheme, ensureMonacoReady, type monaco as MonacoNS } from "../lib/monacoSetup";
import {
  getActiveRangeForMode,
  shouldReplaceDiffModels,
  type CodeCanvasMode,
  type DiffModelSnapshot,
  type WalkthroughItem,
} from "../lib/walkthroughUtils";

export interface EditorAnchorMetrics {
  top: number;
  bottom: number;
  midY: number;
  visible: boolean;
}

interface MonacoCodeStageProps {
  filePath: string;
  language?: string;
  beforeContent: string;
  afterContent: string;
  codeMode: CodeCanvasMode;
  diffSplit: boolean;
  diffShowFull: boolean;
  showMinimap: boolean;
  theme: UITheme;
  items: WalkthroughItem[];
  activeItemId: string | null;
  peekActiveDiff: boolean;
  compareMode?: boolean;
  onSelectItem: (id: string) => void;
  onAskRange?: (range: { side: "after" | "before"; startLine: number; endLine: number }) => void;
  onActiveAnchorChange?: (anchor: EditorAnchorMetrics | null) => void;
}

function buildPeekDomNode(item: WalkthroughItem): { domNode: HTMLDivElement; heightInPx: number } {
  const root = document.createElement("div");
  root.className = "monaco-peek-zone";

  const head = document.createElement("div");
  head.className = "monaco-peek-head";
  head.textContent = `Peek diff · #${item.index} ${item.title}`;
  root.appendChild(head);

  const body = document.createElement("div");
  body.className = "monaco-peek-body";
  const visibleLines = item.diffLines.slice(0, 18);
  for (const line of visibleLines) {
    const row = document.createElement("div");
    row.className = `monaco-peek-line monaco-peek-line--${line.kind}`;
    const prefix = line.kind === "del" ? "- " : line.kind === "add" ? "+ " : "  ";
    row.textContent = prefix + line.text;
    body.appendChild(row);
  }
  if (item.diffLines.length > visibleLines.length) {
    const more = document.createElement("div");
    more.className = "monaco-peek-more";
    more.textContent = `... ${item.diffLines.length - visibleLines.length} more lines in walkthrough card`;
    body.appendChild(more);
  }
  root.appendChild(body);

  const lineCount = visibleLines.length + (item.diffLines.length > visibleLines.length ? 1 : 0);
  const heightInPx = Math.max(58, 34 + lineCount * 19 + 14);
  return { domNode: root, heightInPx };
}

export function MonacoCodeStage({
  filePath,
  language,
  beforeContent,
  afterContent,
  codeMode,
  diffSplit,
  diffShowFull,
  showMinimap,
  theme,
  items,
  activeItemId,
  peekActiveDiff,
  compareMode = false,
  onSelectItem,
  onAskRange,
  onActiveAnchorChange,
}: MonacoCodeStageProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const monacoRef = useRef<typeof MonacoNS | null>(null);
  const codeEditorRef = useRef<MonacoNS.editor.IStandaloneCodeEditor | null>(null);
  const diffEditorRef = useRef<MonacoNS.editor.IStandaloneDiffEditor | null>(null);
  const decorationsRef = useRef<MonacoNS.editor.IEditorDecorationsCollection | null>(null);
  const peekZoneIdRef = useRef<string | null>(null);
  const mountedKindRef = useRef<"code" | "diff" | null>(null);
  const lastFileKeyRef = useRef<string>("");
  const lastDiffSnapshotRef = useRef<DiffModelSnapshot | null>(null);

  const [ready, setReady] = useState(false);
  const [selectedLines, setSelectedLines] = useState<{ startLine: number; endLine: number } | null>(
    null,
  );

  const itemsRef = useRef(items);
  itemsRef.current = items;
  const activeItemIdRef = useRef(activeItemId);
  activeItemIdRef.current = activeItemId;
  const codeModeRef = useRef(codeMode);
  codeModeRef.current = codeMode;
  const onSelectItemRef = useRef(onSelectItem);
  onSelectItemRef.current = onSelectItem;
  const onActiveAnchorChangeRef = useRef(onActiveAnchorChange);
  onActiveAnchorChangeRef.current = onActiveAnchorChange;

  const langId = resolveLanguageId(filePath, language);

  const emitActiveAnchor = useCallback(() => {
    const cb = onActiveAnchorChangeRef.current;
    if (!cb) {
      return;
    }
    const editor = codeEditorRef.current;
    const mode = codeModeRef.current;
    if (!editor || mode === "diff") {
      cb(null);
      return;
    }
    const active = itemsRef.current.find((it) => it.id === activeItemIdRef.current);
    if (!active) {
      cb(null);
      return;
    }
    const model = editor.getModel();
    if (!model) {
      cb(null);
      return;
    }
    const maxLine = Math.max(1, model.getLineCount());
    const range = getActiveRangeForMode(active, mode);
    const startLine = Math.min(Math.max(1, range.start), maxLine);
    const endLine = Math.min(Math.max(startLine, range.end), maxLine);

    const scrollTop = editor.getScrollTop();
    const top = editor.getTopForLineNumber(startLine) - scrollTop;
    const bottom = editor.getBottomForLineNumber(endLine) - scrollTop;
    const viewHeight = editor.getLayoutInfo().height;
    const visible = bottom >= 8 && top <= viewHeight - 8;
    const midY = Math.min(Math.max(16, (top + bottom) / 2), Math.max(16, viewHeight - 16));
    cb({ top, bottom, midY, visible });
  }, []);

  useEffect(() => {
    let cancelled = false;
    void ensureMonacoReady(theme).then((m) => {
      if (!cancelled) {
        monacoRef.current = m;
        setReady(true);
      }
    });
    return () => {
      cancelled = true;
    };
    // Initialize Monaco once with the starting theme; subsequent theme switches run in applyMonacoTheme.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (ready) {
      applyMonacoTheme(theme);
    }
  }, [ready, theme]);

  // Mount or switch between standalone CodeEditor and DiffEditor.
  useEffect(() => {
    if (!ready || !hostRef.current || !monacoRef.current) {
      return;
    }
    const m = monacoRef.current;
    const wantKind: "code" | "diff" = codeMode === "diff" ? "diff" : "code";

    const disposeCurrent = () => {
      decorationsRef.current?.clear();
      decorationsRef.current = null;
      peekZoneIdRef.current = null;
      if (codeEditorRef.current) {
        const model = codeEditorRef.current.getModel();
        codeEditorRef.current.dispose();
        codeEditorRef.current = null;
        model?.dispose();
      }
      if (diffEditorRef.current) {
        const diffModel = diffEditorRef.current.getModel();
        diffEditorRef.current.dispose();
        diffEditorRef.current = null;
        diffModel?.original?.dispose();
        diffModel?.modified?.dispose();
      }
      lastDiffSnapshotRef.current = null;
      mountedKindRef.current = null;
    };

    if (mountedKindRef.current === wantKind) {
      return;
    }
    disposeCurrent();
    setSelectedLines(null);

    if (wantKind === "code") {
      const editor = m.editor.create(hostRef.current, {
        value: "",
        language: "plaintext",
        theme: shikiThemeName(theme),
        readOnly: true,
        domReadOnly: true,
        automaticLayout: true,
        fontFamily: '"OpenMono", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace',
        fontWeight: "500",
        fontSize: 13,
        lineHeight: 21,
        fontLigatures: false,
        folding: true,
        showFoldingControls: "mouseover",
        glyphMargin: true,
        lineDecorationsWidth: 14,
        lineNumbersMinChars: 4,
        renderLineHighlight: "line",
        scrollBeyondLastLine: false,
        smoothScrolling: true,
        stickyScroll: { enabled: true },
        bracketPairColorization: { enabled: true },
        minimap: { enabled: showMinimap, renderCharacters: false },
        overviewRulerBorder: false,
        scrollbar: {
          verticalScrollbarSize: 10,
          horizontalScrollbarSize: 10,
        },
        padding: { top: 10, bottom: 24 },
      });

      const scrollSub = editor.onDidScrollChange(() => emitActiveAnchor());
      const layoutSub = editor.onDidLayoutChange(() => emitActiveAnchor());
      const foldSub = editor.onDidChangeHiddenAreas(() => emitActiveAnchor());
      const mouseSub = editor.onMouseDown((e) => {
        const line = e.target.position?.lineNumber;
        if (!line) {
          return;
        }
        const mode = codeModeRef.current;
        if (mode === "diff") {
          return;
        }
        const hit = itemsRef.current.find((it) => {
          const r = getActiveRangeForMode(it, mode);
          return line >= r.start && line <= r.end;
        });
        if (hit) {
          onSelectItemRef.current(hit.id);
        }
        if (
          e.target.type === m.editor.MouseTargetType.GUTTER_LINE_NUMBERS ||
          e.target.type === m.editor.MouseTargetType.GUTTER_GLYPH_MARGIN
        ) {
          setSelectedLines({ startLine: line, endLine: line });
        }
      });
      const selSub = editor.onDidChangeCursorSelection((e) => {
        const sel = e.selection;
        if (sel.isEmpty()) {
          return;
        }
        setSelectedLines({
          startLine: Math.min(sel.startLineNumber, sel.endLineNumber),
          endLine: Math.max(sel.startLineNumber, sel.endLineNumber),
        });
      });

      codeEditorRef.current = editor;
      decorationsRef.current = editor.createDecorationsCollection([]);
      mountedKindRef.current = "code";
      lastFileKeyRef.current = "";

      return () => {
        scrollSub.dispose();
        layoutSub.dispose();
        foldSub.dispose();
        mouseSub.dispose();
        selSub.dispose();
        disposeCurrent();
      };
    }

    const diffEditor = m.editor.createDiffEditor(hostRef.current, {
      theme: shikiThemeName(theme),
      readOnly: true,
      domReadOnly: true,
      originalEditable: false,
      automaticLayout: true,
      renderSideBySide: diffSplit,
      hideUnchangedRegions: { enabled: !diffShowFull },
      fontFamily: '"OpenMono", ui-monospace, "SFMono-Regular", Menlo, Monaco, Consolas, monospace',
      fontWeight: "500",
      fontSize: 13,
      lineHeight: 21,
      fontLigatures: false,
      scrollBeyondLastLine: false,
      minimap: { enabled: false },
      overviewRulerBorder: false,
      padding: { top: 10, bottom: 24 },
    });
    diffEditorRef.current = diffEditor;
    mountedKindRef.current = "diff";
    lastFileKeyRef.current = "";
    lastDiffSnapshotRef.current = null;
    onActiveAnchorChangeRef.current?.(null);

    const bindDiffClick = (
      targetEditor: MonacoNS.editor.IStandaloneCodeEditor,
      side: "original" | "final",
    ) =>
      targetEditor.onMouseDown((e) => {
        const line = e.target.position?.lineNumber;
        if (!line) {
          return;
        }
        const hit = itemsRef.current.find((it) => {
          const r = side === "original" ? it.originalRange : it.finalRange;
          return line >= r.start && line <= r.end;
        });
        if (hit) {
          onSelectItemRef.current(hit.id);
        }
      });

    const origMouseSub = bindDiffClick(diffEditor.getOriginalEditor(), "original");
    const modMouseSub = bindDiffClick(diffEditor.getModifiedEditor(), "final");

    return () => {
      origMouseSub.dispose();
      modMouseSub.dispose();
      disposeCurrent();
    };
    // Only recreate editor widget when ready or switching code <-> diff mode.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ready, codeMode === "diff"]);

  // Sync editor options when toggles change.
  useEffect(() => {
    if (codeEditorRef.current) {
      codeEditorRef.current.updateOptions({
        minimap: { enabled: showMinimap, renderCharacters: false },
      });
    }
    if (diffEditorRef.current) {
      diffEditorRef.current.updateOptions({
        renderSideBySide: diffSplit,
        hideUnchangedRegions: { enabled: !diffShowFull },
      });
    }
  }, [showMinimap, diffSplit, diffShowFull]);

  // Sync document text and language into the mounted editor.
  useEffect(() => {
    const m = monacoRef.current;
    if (!ready || !m) {
      return;
    }

    if (codeMode === "diff") {
      const diffEditor = diffEditorRef.current;
      if (!diffEditor) {
        return;
      }
      const nextSnapshot: DiffModelSnapshot = {
        filePath,
        langId,
        beforeContent,
        afterContent,
      };
      if (!shouldReplaceDiffModels(lastDiffSnapshotRef.current, nextSnapshot)) {
        return;
      }
      const prev = diffEditor.getModel();
      const origModel = m.editor.createModel(beforeContent, langId);
      const modModel = m.editor.createModel(afterContent, langId);
      diffEditor.setModel({ original: origModel, modified: modModel });
      prev?.original?.dispose();
      prev?.modified?.dispose();
      lastDiffSnapshotRef.current = nextSnapshot;
      return;
    }

    const editor = codeEditorRef.current;
    if (!editor) {
      return;
    }
    const content = codeMode === "original" ? beforeContent : afterContent;
    const model = editor.getModel();
    if (!model) {
      return;
    }
    const key = `${codeMode}:${filePath}:${langId}`;
    const fileChanged = lastFileKeyRef.current !== key;
    if (model.getValue() !== content) {
      model.setValue(content);
    }
    if (model.getLanguageId() !== langId) {
      m.editor.setModelLanguage(model, langId);
    }
    if (fileChanged) {
      editor.setScrollTop(0);
      editor.setScrollLeft(0);
      setSelectedLines(null);
      lastFileKeyRef.current = key;
    }
    requestAnimationFrame(() => emitActiveAnchor());
  }, [ready, filePath, langId, beforeContent, afterContent, codeMode, emitActiveAnchor]);

  // Apply hunk bracket decorations and overview-ruler colors when selection or theme changes.
  useEffect(() => {
    const m = monacoRef.current;
    if (!ready || !m || codeMode === "diff") {
      return;
    }
    const editor = codeEditorRef.current;
    const collection = decorationsRef.current;
    if (!editor || !collection) {
      return;
    }
    const model = editor.getModel();
    if (!model) {
      return;
    }
    const maxLine = Math.max(1, model.getLineCount());
    const nextDecorations: MonacoNS.editor.IModelDeltaDecoration[] = [];

    const isLight = theme === "light";
    for (const item of items) {
      const range = getActiveRangeForMode(item, codeMode);
      const start = Math.min(Math.max(1, range.start), maxLine);
      const end = Math.min(Math.max(start, range.end), maxLine);
      const isActive = item.id === activeItemId;
      const tone = item.changeKind;
      const rulerColor = isActive
        ? (isLight ? "#7c4b00" : "#fabd2f")
        : tone === "added"
          ? (isLight ? "#79740e" : "#b8bb26")
          : tone === "deleted"
            ? (isLight ? "#9d0006" : "#fb4934")
            : (isLight ? "#076678" : "#83a598");

      nextDecorations.push({
        range: new m.Range(start, 1, end, 1),
        options: {
          isWholeLine: true,
          className: isActive
            ? `monaco-hunk-line monaco-hunk-line--active monaco-hunk-line--${tone}`
            : `monaco-hunk-line monaco-hunk-line--${tone}`,
          linesDecorationsClassName: isActive
            ? `monaco-hunk-bar monaco-hunk-bar--active monaco-hunk-bar--${tone}`
            : `monaco-hunk-bar monaco-hunk-bar--${tone}`,
          overviewRuler: {
            color: rulerColor,
            position: m.editor.OverviewRulerLane.Right,
          },
        },
      });

      nextDecorations.push({
        range: new m.Range(start, 1, start, 1),
        options: {
          glyphMarginClassName: isActive
            ? `monaco-hunk-glyph monaco-hunk-glyph--active monaco-hunk-glyph--${tone}`
            : `monaco-hunk-glyph monaco-hunk-glyph--${tone}`,
          glyphMarginHoverMessage: {
            value: `**#${item.index}** ${item.title}`,
          },
        },
      });
    }

    collection.set(nextDecorations);
    requestAnimationFrame(() => emitActiveAnchor());
  }, [ready, items, activeItemId, codeMode, theme, emitActiveAnchor]);

  // Reveal active hunk when selection or editor mode changes without scrolling on theme switches.
  useEffect(() => {
    const m = monacoRef.current;
    if (!ready || !m) {
      return;
    }
    const active = items.find((it) => it.id === activeItemId);
    if (!active) {
      return;
    }
    if (codeMode === "diff") {
      const diffEditor = diffEditorRef.current;
      if (!diffEditor) {
        return;
      }
      const useOrig = active.changeKind === "deleted" && !active.originalRange.anchorOnly;
      const targetEditor = useOrig
        ? diffEditor.getOriginalEditor()
        : diffEditor.getModifiedEditor();
      const range = useOrig ? active.originalRange : active.finalRange;
      const maxLine = Math.max(1, targetEditor.getModel()?.getLineCount() ?? 1);
      const s = Math.min(Math.max(1, range.start), maxLine);
      const e = Math.min(Math.max(s, range.end), maxLine);
      targetEditor.revealLinesInCenterIfOutsideViewport(s, e, m.editor.ScrollType.Smooth);
      return;
    }
    const editor = codeEditorRef.current;
    const model = editor?.getModel();
    if (!editor || !model) {
      return;
    }
    const maxLine = Math.max(1, model.getLineCount());
    const r = getActiveRangeForMode(active, codeMode);
    const s = Math.min(Math.max(1, r.start), maxLine);
    const e = Math.min(Math.max(s, r.end), maxLine);
    editor.revealLinesInCenterIfOutsideViewport(s, e, m.editor.ScrollType.Smooth);
    requestAnimationFrame(() => emitActiveAnchor());
  }, [ready, items, activeItemId, codeMode, emitActiveAnchor]);

  // Mount or clear inline Peek Diff view zone below the active item.
  useEffect(() => {
    const editor = codeEditorRef.current;
    if (!ready || !editor || codeMode === "diff") {
      return;
    }

    const clearZone = () => {
      if (peekZoneIdRef.current !== null) {
        const idToRemove = peekZoneIdRef.current;
        peekZoneIdRef.current = null;
        editor.changeViewZones((accessor) => {
          accessor.removeZone(idToRemove);
        });
      }
    };

    clearZone();
    if (!peekActiveDiff || !activeItemId) {
      requestAnimationFrame(() => emitActiveAnchor());
      return;
    }
    const active = items.find((it) => it.id === activeItemId);
    if (!active || active.diffLines.length === 0) {
      requestAnimationFrame(() => emitActiveAnchor());
      return;
    }
    const model = editor.getModel();
    if (!model) {
      return;
    }
    const maxLine = Math.max(1, model.getLineCount());
    const range = getActiveRangeForMode(active, codeMode);
    const afterLine = Math.min(Math.max(1, range.end), maxLine);
    const { domNode, heightInPx } = buildPeekDomNode(active);

    editor.changeViewZones((accessor) => {
      peekZoneIdRef.current = accessor.addZone({
        afterLineNumber: afterLine,
        heightInPx,
        domNode,
      });
    });
    requestAnimationFrame(() => emitActiveAnchor());

    return () => {
      clearZone();
    };
  }, [ready, peekActiveDiff, activeItemId, items, codeMode, emitActiveAnchor]);

  const askSide: "before" | "after" = codeMode === "original" ? "before" : "after";

  return (
    <div className="monaco-stage">
      {!compareMode && codeMode !== "diff" && selectedLines && onAskRange ? (
        <div className="monaco-selection-bar">
          <button
            type="button"
            className="btn-primary btn-sm"
            onClick={() => {
              onAskRange({
                side: askSide,
                startLine: selectedLines.startLine,
                endLine: selectedLines.endLine,
              });
              setSelectedLines(null);
            }}
          >
            <MessageSquarePlus size={13} />
            <span>
              Ask about{" "}
              {selectedLines.startLine === selectedLines.endLine
                ? `L${selectedLines.startLine}`
                : `L${selectedLines.startLine}-${selectedLines.endLine}`}
            </span>
          </button>
          <button
            type="button"
            className="icon-btn"
            aria-label="Clear line selection prompt"
            onClick={() => setSelectedLines(null)}
          >
            <X size={13} />
          </button>
        </div>
      ) : null}

      <div ref={hostRef} className="monaco-host" />
      {!ready ? <div className="monaco-loading">Loading Monaco editor...</div> : null}
    </div>
  );
}
