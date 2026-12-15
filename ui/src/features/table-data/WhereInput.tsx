import {
  autocompletion,
  type Completion,
  type CompletionContext,
  type CompletionResult,
  completionStatus,
} from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { MySQL, PostgreSQL } from "@codemirror/lang-sql";
import { defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { Compartment, EditorState, type Extension, Prec, type Transaction } from "@codemirror/state";
import { EditorView, keymap, placeholder as placeholderExt } from "@codemirror/view";
import { useEffect, useRef } from "react";
import { quoteIdent } from "@/features/grid/cellContent";
import { EDITOR_FONT } from "@/features/sql-editor/editorSetup";
import type { DataSourceKind } from "@/ipc/bindings";
import { codeContentAttributes } from "@/lib/codeInput";
import { cn } from "@/lib/utils";

const COMMON_RESERVED = `all and any as asc between both by case cast check collate column constraint create cross
current_date current_time current_timestamp current_user default delete desc distinct drop else end exists
false fetch for foreign from full grant group having in inner insert intersect into is join leading left like
limit natural not null offset on or order outer primary references right select some table then to trailing
true union unique update using values when where window with`;
const MYSQL_RESERVED = `${COMMON_RESERVED} change condition database databases div dual fulltext groups index
interval key keys lag lead match mod option range rank read release row rows schema signal spatial usage`;
const PG_RESERVED = `${COMMON_RESERVED} analyse analyze array asymmetric authorization binary concurrently
deferrable do freeze ilike initially isnull lateral localtime localtimestamp notnull only overlaps placing
returning session_user similar symmetric tablesample user variadic verbose`;
/** Reserved words of the SQL kinds (other kinds have no SQL `WHERE`). */
const RESERVED: Partial<Record<DataSourceKind, Set<string>>> = {
  MySql: new Set(MYSQL_RESERVED.split(/\s+/)),
  Postgres: new Set(PG_RESERVED.split(/\s+/)),
};

/**
 * `name` as written in SQL of the dialect: bare when it can be (MySQL: a
 * plain identifier; Postgres: also all lower case, since unquoted names
 * fold to lower case), quoted when it is reserved or has other characters.
 */
export function sqlIdent(name: string, kind: DataSourceKind): string {
  const plain = kind === "Postgres" ? /^[a-z_][a-z0-9_$]*$/ : /^[A-Za-z_][A-Za-z0-9_$]*$/;
  return plain.test(name) && !RESERVED[kind]?.has(name.toLowerCase()) ? name : quoteIdent(name, kind);
}

/** Offered after the column names. */
const KEYWORDS = ["AND", "OR", "NOT", "IN", "LIKE", "IS NULL", "IS NOT NULL", "BETWEEN", "NULL", "TRUE", "FALSE"];

/** Completion of the table's columns (quoted as needed) and the WHERE keywords. */
export function whereCompletionSource(columns: () => string[], kind: () => DataSourceKind) {
  return (context: CompletionContext): CompletionResult | null => {
    const word = context.matchBefore(/[\p{L}\p{N}_$]+/u);
    if (!word && !context.explicit) return null;
    // Not inside a string literal or a quoted name.
    const before = context.state.sliceDoc(0, context.pos);
    if ((before.match(/'/g)?.length ?? 0) % 2 === 1) return null;
    const columnOptions: Completion[] = columns().map((name) => ({
      label: name,
      apply: sqlIdent(name, kind()),
      type: "property",
      boost: 1,
    }));
    const keywordOptions: Completion[] = KEYWORDS.map((label) => ({ label, type: "keyword" }));
    return {
      from: word?.from ?? context.pos,
      options: [...columnOptions, ...keywordOptions],
      validFor: /^[\p{L}\p{N}_$]*$/u,
    };
  };
}

/** Line breaks (typed or pasted) become spaces: the field is one line. */
const singleLine = EditorState.transactionFilter.of((tr: Transaction) => {
  if (!tr.docChanged || tr.newDoc.lines <= 1) return tr;
  const changes = [];
  for (let n = 1; n < tr.newDoc.lines; n++) {
    const end = tr.newDoc.line(n).to;
    changes.push({ from: end, to: end + 1, insert: " " });
  }
  return [tr, { changes, sequential: true }];
});

const fieldTheme = EditorView.theme({
  "&": {
    fontSize: "12px",
    border: "1px solid var(--input)",
    borderRadius: "calc(var(--radius) - 2px)",
    backgroundColor: "transparent",
    minHeight: "28px",
  },
  "&.cm-focused": { outline: "none", borderColor: "var(--ring)", boxShadow: "0 0 0 3px color-mix(in oklab, var(--ring) 50%, transparent)" },
  ".cm-scroller": { fontFamily: EDITOR_FONT, overflow: "hidden", lineHeight: "26px" },
  ".cm-content": { padding: "0 8px" },
  ".cm-line": { padding: "0" },
  ".cm-placeholder": { color: "var(--muted-foreground)" },
});

/**
 * A one-line SQL field for a `WHERE` body: highlighting for the
 * connection's dialect, completion of the table's columns (quoted as the
 * dialect needs) and keywords. Enter applies (`onSubmit`) unless the
 * completion list is open (it accepts, and Escape closes it first).
 */
export function WhereInput(props: {
  value: string;
  onChange: (text: string) => void;
  /** Enter: applies, with the field's current text. */
  onSubmit: (text: string) => void;
  columns: string[];
  kind: DataSourceKind;
  label: string;
  placeholder: string;
  className?: string;
}) {
  const host = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const latest = useRef(props);
  const language = useRef(new Compartment());
  useEffect(() => {
    latest.current = props;
  });

  useEffect(() => {
    const parent = host.current;
    if (!parent) return;
    const initial = latest.current;
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: initial.value,
        extensions: [
          singleLine,
          history(),
          language.current.of(dialectOf(initial.kind)),
          syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
          autocompletion({
            override: [whereCompletionSource(() => latest.current.columns, () => latest.current.kind)],
            icons: false,
          }),
          Prec.high(
            keymap.of([
              {
                key: "Enter",
                // The completion's own Enter (higher precedence) accepts an open list;
                // otherwise (also while completions are still being looked up after a
                // keystroke) Enter applies. Never a line break.
                run: (v) => {
                  if (completionStatus(v.state) !== "active") latest.current.onSubmit(v.state.doc.toString());
                  return true;
                },
              },
            ]),
          ),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          placeholderExt(initial.placeholder),
          fieldTheme,
          EditorView.contentAttributes.of({
            ...codeContentAttributes,
            "aria-label": initial.label,
            "aria-multiline": "false",
          }),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) latest.current.onChange(u.state.doc.toString());
          }),
        ],
      }),
    });
    viewRef.current = view;
    return () => {
      viewRef.current = null;
      view.destroy();
    };
  }, []);

  // The dialect follows the connection.
  useEffect(() => {
    viewRef.current?.dispatch({ effects: language.current.reconfigure(dialectOf(props.kind)) });
  }, [props.kind]);

  // A value set from outside (e.g. cleared) replaces the text.
  useEffect(() => {
    const view = viewRef.current;
    if (view && view.state.doc.toString() !== props.value) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: props.value } });
    }
  }, [props.value]);

  return <div ref={host} className={cn("min-w-0", props.className)} />;
}

function dialectOf(kind: DataSourceKind): Extension {
  return (kind === "Postgres" ? PostgreSQL : MySQL).language;
}
