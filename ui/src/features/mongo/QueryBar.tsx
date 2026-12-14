import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { json } from "@codemirror/lang-json";
import { defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { EditorState, Prec, type Transaction } from "@codemirror/state";
import { EditorView, keymap, placeholder as placeholderExt } from "@codemirror/view";
import { Play, Square } from "lucide-react";
import { type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { EDITOR_FONT } from "@/features/sql-editor/editorSetup";
import { commands, type DocTarget, type JsonInput } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { codeContentAttributes, codeInputProps } from "@/lib/codeInput";
import { cn } from "@/lib/utils";

/** What a find asks: shell-JSON texts (empty = none) and paging. */
export interface FindFields {
  filter: string;
  projection: string;
  sort: string;
  skip: number;
  /** `null`: no limit (the collection tab pages through everything). */
  limit: number | null;
}

type JsonFieldName = "filter" | "projection" | "sort";
const JSON_FIELDS: JsonFieldName[] = ["filter", "projection", "sort"];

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
 * A one-line shell-JSON field (JSON highlighting; mongosh constructors such
 * as `ObjectId("…")` are accepted by the backend). Enter and ⌘/Ctrl+Enter
 * run (`onSubmit`, with the field's current text).
 */
export function JsonField(props: {
  value: string;
  onChange: (text: string) => void;
  onSubmit: (text: string) => void;
  label: string;
  placeholder: string;
  invalid?: boolean;
  className?: string;
}) {
  const host = useRef<HTMLDivElement | null>(null);
  const viewRef = useRef<EditorView | null>(null);
  const latest = useRef(props);
  useLayoutEffect(() => {
    latest.current = props;
  });

  useEffect(() => {
    const parent = host.current;
    if (!parent) return;
    const initial = latest.current;
    const submit = (v: EditorView) => {
      latest.current.onSubmit(v.state.doc.toString());
      return true;
    };
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc: initial.value,
        extensions: [
          singleLine,
          history(),
          json(),
          syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
          Prec.high(keymap.of([{ key: "Enter", run: submit }, { key: "Mod-Enter", run: submit }])),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          placeholderExt(initial.placeholder),
          fieldTheme,
          EditorView.contentAttributes.of({ ...codeContentAttributes, "aria-label": initial.label, "aria-multiline": "false" }),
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

  // A value set from outside replaces the text.
  useEffect(() => {
    const view = viewRef.current;
    if (view && view.state.doc.toString() !== props.value) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: props.value } });
    }
  }, [props.value]);

  return <div ref={host} aria-invalid={props.invalid} className={cn("min-w-0", props.invalid && "[&_.cm-editor]:border-destructive", props.className)} />;
}

/** A count field's text: empty, or a whole number ≥ 0 (`undefined` when it is neither). */
function readCount(text: string): number | null | undefined {
  const s = text.trim();
  if (s === "") return null;
  if (!/^\d+$/.test(s)) return undefined;
  const n = Number(s);
  return Number.isSafeInteger(n) ? n : undefined;
}

/**
 * The find fields of a Mongo tab: filter, projection and sort (one-line
 * shell-JSON), skip and limit (empty: none; pages are 500 documents), Run
 * (also Enter / ⌘/Ctrl+Enter in a field), Cancel while it runs, and Count
 * (`mongo_count` of the filter).
 *
 * Every change goes to `onChange` as typed (the owner keeps it in the tab
 * state, autosaved). Run first checks each non-empty text
 * (`mongo_check_json`): a text that is not valid is shown with its line and
 * column, and nothing runs; otherwise `onRun` gets the checked fields.
 */
export function QueryBar({
  connId,
  target,
  value,
  onChange,
  running,
  onRun,
  onCancel,
}: {
  connId: string | null;
  target: DocTarget;
  value: FindFields;
  onChange: (patch: Partial<FindFields>) => void;
  running: boolean;
  onRun: (fields: FindFields) => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [skipText, setSkipText] = useState(() => (value.skip === 0 ? "" : String(value.skip)));
  const [limitText, setLimitText] = useState(() => (value.limit === null ? "" : String(value.limit)));
  const [problem, setProblem] = useState<{ field: JsonFieldName | "count"; error: unknown } | null>(null);
  const [checking, setChecking] = useState(false);
  const [count, setCount] = useState<number | null>(null);
  const skipInvalid = readCount(skipText) === undefined;
  const limitInvalid = readCount(limitText) === undefined;
  // Checked here, not only by a disabled button: Enter and ⌘/Ctrl+Enter in a field run too.
  const usable = useConnectionUsable(connId);
  const canRun = connId !== null && usable && !running && !checking && !skipInvalid && !limitInvalid;

  // Set at once (state updates later): a second Run in the same moment is ignored.
  const checkingRef = useRef(false);
  const run = async (fields: FindFields) => {
    if (!canRun || !connId || checkingRef.current) return;
    checkingRef.current = true;
    setProblem(null);
    setChecking(true);
    try {
      for (const field of JSON_FIELDS) {
        const text = fields[field];
        if (text.trim() === "") continue;
        try {
          await call(commands.mongoCheckJson(connId, text, field satisfies JsonInput));
        } catch (error) {
          setProblem({ field, error });
          return;
        }
      }
    } finally {
      checkingRef.current = false;
      setChecking(false);
    }
    onRun(fields);
  };

  const countDocuments = async () => {
    if (!connId || !usable) return;
    setProblem(null);
    setCount(null);
    try {
      setCount(await call(commands.mongoCount(connId, target, value.filter)));
    } catch (error) {
      setProblem({ field: "count", error });
    }
  };

  const onKeyDown = (e: KeyboardEvent) => {
    // A field's own Enter already ran.
    if (e.defaultPrevented) return;
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void run(value);
    }
  };

  return (
    <div className="grid gap-1 border-b p-2" onKeyDown={onKeyDown}>
      <div className="flex flex-wrap items-center gap-2">
        {JSON_FIELDS.map((field) => (
          <JsonField
            key={field}
            label={t(`mongo.query.${field}`)}
            placeholder={t(`mongo.query.${field}_placeholder`)}
            value={value[field]}
            invalid={problem?.field === field}
            onChange={(text) => onChange({ [field]: text })}
            onSubmit={(text) => void run({ ...value, [field]: text })}
            className={field === "filter" ? "min-w-64 flex-[2]" : "min-w-40 flex-1"}
          />
        ))}
        <Input
          aria-label={t("mongo.query.skip")}
          placeholder={t("mongo.query.skip")}
          inputMode="numeric"
          value={skipText}
          aria-invalid={skipInvalid}
          onChange={(e) => {
            setSkipText(e.target.value);
            const n = readCount(e.target.value);
            if (n !== undefined) onChange({ skip: n ?? 0 });
          }}
          className="h-7 w-20 text-xs"
          {...codeInputProps}
        />
        <Input
          aria-label={t("mongo.query.limit")}
          placeholder={t("mongo.query.limit_placeholder")}
          inputMode="numeric"
          value={limitText}
          aria-invalid={limitInvalid}
          onChange={(e) => {
            setLimitText(e.target.value);
            const n = readCount(e.target.value);
            if (n !== undefined) onChange({ limit: n });
          }}
          className="h-7 w-24 text-xs"
          {...codeInputProps}
        />
        <Button type="button" size="sm" className="h-7" disabled={!canRun} onClick={() => void run(value)} title={t("mongo.query.run_hint")}>
          <Play className="size-3.5" aria-hidden />
          {t("mongo.query.run")}
        </Button>
        {running ? (
          <Button type="button" size="sm" variant="outline" className="h-7" onClick={onCancel}>
            <Square className="size-3.5" aria-hidden />
            {t("mongo.query.cancel")}
          </Button>
        ) : null}
        <Button type="button" size="sm" variant="ghost" className="h-7" disabled={connId === null} onClick={() => void countDocuments()}>
          {t("mongo.query.count")}
        </Button>
        {count !== null ? (
          <span role="status" className="text-xs text-muted-foreground">
            {t("mongo.query.counted", { count })}
          </span>
        ) : null}
      </div>
      {problem ? (
        <p role="alert" className="text-xs text-destructive">
          {problem.field === "count" ? errorText(problem.error) : `${t(`mongo.query.${problem.field}`)}: ${errorText(problem.error)}`}
        </p>
      ) : null}
    </div>
  );
}
