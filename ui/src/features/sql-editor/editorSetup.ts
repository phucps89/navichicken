import { autocompletion, closeBrackets, closeBracketsKeymap, completionKeymap } from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { MySQL, PostgreSQL, type SQLNamespace, sql } from "@codemirror/lang-sql";
import { bracketMatching, defaultHighlightStyle, indentOnInput, syntaxHighlighting } from "@codemirror/language";
import { highlightSelectionMatches, searchKeymap } from "@codemirror/search";
import { EditorState, type Extension, Prec } from "@codemirror/state";
import {
  drawSelection,
  EditorView,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import type { DataSourceKind, RunMode } from "@/ipc/bindings";
import { codeContentAttributes } from "@/lib/codeInput";

/**
 * What to run for a shortcut. Offsets are CodeMirror's, i.e. UTF-16 code
 * units, sent as they are (the backend converts them to bytes).
 *
 * `statement`: the selection when there is one, else the statement under the
 * cursor. `all`: the whole script.
 */
export function runModeFor(state: EditorState, scope: "statement" | "all"): RunMode {
  if (scope === "all") return { kind: "all" };
  const { from, to, head } = state.selection.main;
  if (from !== to) return { kind: "selection", start_utf16: from, end_utf16: to };
  return { kind: "at_cursor", offset_utf16: head };
}

/**
 * Formats SQL in the connection's dialect (rejects text it cannot parse).
 * The formatter is large, so it is loaded the first time it is used.
 */
export async function formatSql(text: string, kind: DataSourceKind): Promise<string> {
  const { format } = await import("sql-formatter");
  return format(text, { language: kind === "Postgres" ? "postgresql" : "mysql" });
}

/** Formats the selection, or the whole script when nothing is selected. */
export async function formatEditor(view: EditorView, kind: DataSourceKind): Promise<void> {
  const { from, to } = view.state.selection.main;
  const [start, end] = from === to ? [0, view.state.doc.length] : [from, to];
  const original = view.state.sliceDoc(start, end);
  const formatted = await formatSql(original, kind);
  // Edited meanwhile: formatting the old text would undo the edit.
  if (view.state.sliceDoc(start, end) !== original) return;
  view.dispatch({
    changes: { from: start, to: end, insert: formatted },
    selection: { anchor: start + formatted.length },
    scrollIntoView: true,
  });
}

/** The language extension of a connection kind, completing from `schema`. */
export function sqlLanguage(kind: DataSourceKind | undefined, schema: Record<string, SQLNamespace>): Extension {
  return sql({
    dialect: kind === "Postgres" ? PostgreSQL : MySQL,
    schema,
    upperCaseKeywords: true,
  });
}

/** The editor's commands, read when a key is pressed (so they are always current). */
export interface EditorActions {
  run: (mode: RunMode) => void;
  format: () => void;
  /** Saves the text as a saved query. */
  save: () => void;
  /** Cancels the running statement; `false` when nothing runs (Esc then does its usual job). */
  cancel: () => boolean;
}

/** ⌘/Ctrl+↵ runs the statement (or selection), ⌘/Ctrl+⇧+↵ everything, ⌘/Ctrl+⇧+F formats, ⌘/Ctrl+S saves the query, Esc cancels. */
export function editorKeymap(actions: () => EditorActions): Extension {
  return Prec.highest(
    keymap.of([
      {
        key: "Mod-Enter",
        run: (view) => {
          actions().run(runModeFor(view.state, "statement"));
          return true;
        },
      },
      {
        key: "Mod-Shift-Enter",
        run: (view) => {
          actions().run(runModeFor(view.state, "all"));
          return true;
        },
      },
      {
        key: "Mod-Shift-f",
        run: () => {
          actions().format();
          return true;
        },
      },
      {
        key: "Mod-s",
        run: () => {
          actions().save();
          return true;
        },
      },
      { key: "Escape", run: () => actions().cancel() },
    ]),
  );
}

/** The editors' monospace font stack. */
export const EDITOR_FONT = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";

const theme = EditorView.theme({
  "&": { height: "100%", fontSize: "13px", backgroundColor: "transparent" },
  ".cm-scroller": { fontFamily: EDITOR_FONT },
  ".cm-gutters": { backgroundColor: "transparent", borderRight: "1px solid var(--border)" },
  "&.cm-focused": { outline: "none" },
});

/** Everything an editor needs besides its language and commands. */
export function baseExtensions(readOnly: boolean): Extension[] {
  const common = [
    lineNumbers(),
    highlightActiveLineGutter(),
    drawSelection(),
    bracketMatching(),
    highlightSelectionMatches(),
    syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
    theme,
    EditorView.lineWrapping,
    EditorView.contentAttributes.of(codeContentAttributes),
  ];
  if (readOnly) return [...common, EditorState.readOnly.of(true), keymap.of([...defaultKeymap, ...searchKeymap])];
  return [
    ...common,
    history(),
    highlightActiveLine(),
    indentOnInput(),
    closeBrackets(),
    autocompletion(),
    keymap.of([
      ...closeBracketsKeymap,
      ...defaultKeymap,
      ...searchKeymap,
      ...historyKeymap,
      ...completionKeymap,
      indentWithTab,
    ]),
  ];
}
