import * as monaco from "monaco-editor/editor/editor.api.js";
import "monaco-editor/editor/browser/widget/codeEditor/codeEditorWidget.js";
import "monaco-editor/editor/browser/widget/diffEditor/diffEditor.contribution.js";
import "monaco-editor/editor/browser/coreCommands.js";
import "monaco-editor/editor/contrib/bracketMatching/browser/bracketMatching.js";
import "monaco-editor/editor/contrib/clipboard/browser/clipboard.js";
import "monaco-editor/editor/contrib/contextmenu/browser/contextmenu.js";
import "monaco-editor/editor/contrib/find/browser/findController.js";
import "monaco-editor/editor/contrib/folding/browser/folding.js";
import "monaco-editor/editor/contrib/lineSelection/browser/lineSelection.js";
import "monaco-editor/editor/contrib/stickyScroll/browser/stickyScrollContribution.js";
import "monaco-editor/editor/contrib/structuralDiff/common/structuralDiff.contribution.js";
import "monaco-editor/editor/contrib/wordHighlighter/browser/wordHighlighter.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneGotoLineQuickAccess.js";
import "monaco-editor/editor/standalone/browser/quickAccess/standaloneGotoSymbolQuickAccess.js";
import "monaco-editor/editor/common/standaloneStrings.js";
import EditorWorker from "monaco-editor/editor/editor.worker.js?worker";
import { shikiToMonaco } from "@shikijs/monaco";
import {
  getSharedShikiHighlighter,
  shikiThemeName,
  SUPPORTED_LANGUAGES,
  type UITheme,
} from "./highlight";

declare global {
  interface Window {
    MonacoEnvironment?: {
      getWorker: () => Worker;
    };
  }
}

if (typeof window !== "undefined" && !window.MonacoEnvironment) {
  window.MonacoEnvironment = {
    getWorker: () => new EditorWorker(),
  };
}

const BRACE_LANGUAGE_CONFIG: monaco.languages.LanguageConfiguration = {
  brackets: [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
  ],
  autoClosingPairs: [
    { open: "{", close: "}" },
    { open: "[", close: "]" },
    { open: "(", close: ")" },
    { open: '"', close: '"' },
    { open: "'", close: "'" },
  ],
  folding: {
    offSide: false,
    markers: {
      start: /^\s*\/\/\s*#?region\b/,
      end: /^\s*\/\/\s*#?endregion\b/,
    },
  },
};

const INDENT_LANGUAGE_CONFIG: monaco.languages.LanguageConfiguration = {
  brackets: [
    ["{", "}"],
    ["[", "]"],
    ["(", ")"],
  ],
  folding: {
    offSide: true,
  },
};

let monacoInitPromise: Promise<typeof monaco> | null = null;

export function ensureMonacoReady(initialTheme: UITheme): Promise<typeof monaco> {
  if (!monacoInitPromise) {
    monacoInitPromise = (async () => {
      const existingIds = new Set(monaco.languages.getLanguages().map((l) => l.id));
      for (const langId of SUPPORTED_LANGUAGES) {
        if (!existingIds.has(langId)) {
          monaco.languages.register({ id: langId });
          const isIndent =
            langId === "python" || langId === "yaml" || langId === "markdown";
          monaco.languages.setLanguageConfiguration(
            langId,
            isIndent ? INDENT_LANGUAGE_CONFIG : BRACE_LANGUAGE_CONFIG,
          );
        }
      }

      const highlighter = await getSharedShikiHighlighter();
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      shikiToMonaco(highlighter, monaco as any);
      monaco.editor.setTheme(shikiThemeName(initialTheme));
      return monaco;
    })();
  }
  return monacoInitPromise;
}

export function applyMonacoTheme(theme: UITheme): void {
  if (!monacoInitPromise) {
    return;
  }
  void monacoInitPromise.then((m) => {
    m.editor.setTheme(shikiThemeName(theme));
  });
}

export { monaco };
