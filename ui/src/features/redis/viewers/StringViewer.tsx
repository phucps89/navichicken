import { json } from "@codemirror/lang-json";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { baseExtensions } from "@/features/sql-editor/editorSetup";
import type { KvItem } from "@/ipc/bindings";
import { editableHead, sameBytes, toByteArray } from "../bytes";
import { HexView } from "./HexView";
import {
  BytesField,
  byteLength,
  type Draft,
  draftOf,
  Failure,
  HEAD_SHOWN,
  isPreview,
  isTooLargeToEdit,
  readValue,
  useRead,
  useValueEdits,
  valueKey,
  type ViewerProps,
} from "./shared";

type View = "text" | "json" | "hex";
const VIEWS: View[] = ["text", "json", "hex"];

/** Whether `text` is one JSON value. */
function isJson(text: string): boolean {
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

/**
 * Valid JSON re-indented by two spaces, for reading. Only whitespace
 * between tokens changes: every string, number and literal stays exactly as
 * written (so `12345678901234567890` is not rounded, as `JSON.parse` would).
 */
export function prettyJson(text: string): string {
  let out = "";
  let depth = 0;
  const newline = () => "\n" + "  ".repeat(depth);
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === '"') {
      // Copy the whole string, escapes included.
      let j = i + 1;
      while (j < text.length && text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      out += text.slice(i, j + 1);
      i = j;
    } else if (ch === "{" || ch === "[") {
      const close = ch === "{" ? "}" : "]";
      let j = i + 1;
      while (/\s/.test(text[j] ?? "")) j++;
      if (text[j] === close) {
        out += ch + close;
        i = j;
      } else {
        depth++;
        out += ch + newline();
      }
    } else if (ch === "}" || ch === "]") {
      depth--;
      out += newline() + ch;
    } else if (ch === ",") {
      out += "," + newline();
    } else if (ch === ":") {
      out += ": ";
    } else if (!/\s/.test(ch)) {
      out += ch;
    }
  }
  return out;
}

/** What the editor starts with: the value, or only its head when it is too large to edit. */
function startDraft(item: KvItem): Draft {
  return isTooLargeToEdit(item) ? editableHead(item.bytes, HEAD_SHOWN) : draftOf(item.bytes, true);
}

/**
 * A string value in three views: Text (editable, as text or escaped
 * bytes), JSON (CodeMirror; pretty-printed for reading only) and Hex
 * (read-only). A preview (text over 64 KiB, binary over 1 KiB) is
 * read-only until "Load full value". A value over 4 MiB of editor text
 * ([`EDIT_MAX`], escapes counted) is read-only: Text and JSON show its
 * first 64 KiB, Hex all of it. Save (`SetString`, keeping the TTL) is
 * enabled only when the bytes differ from the value read; switching views
 * alone never changes them.
 */
export function StringViewer(props: ViewerProps) {
  const { t } = useTranslation();
  const [wantFull, setWantFull] = useState(false);
  const preview = useQuery({ queryKey: valueKey(props, "string", false), queryFn: () => readValue(props, { t: "string", v: { full: false } }) });
  const full = useQuery({ queryKey: valueKey(props, "string", true), queryFn: () => readValue(props, { t: "string", v: { full: true } }), enabled: wantFull });
  const page = full.data ?? preview.data;
  const item = page?.t === "string" ? page.v.value : undefined;

  if (!item) {
    return preview.isError ? <Failure error={preview.error} /> : <p className="text-sm text-muted-foreground">{t("redis.value.loading")}</p>;
  }
  return (
    <StringEditor
      props={props}
      item={item}
      loadingFull={full.isFetching}
      fullError={full.error}
      onLoadFull={() => (wantFull ? void full.refetch() : setWantFull(true))}
    />
  );
}

function StringEditor({
  props,
  item,
  loadingFull,
  fullError,
  onLoadFull,
}: {
  props: ViewerProps;
  item: KvItem;
  loadingFull: boolean;
  fullError: unknown;
  onLoadFull: () => void;
}) {
  const { t } = useTranslation();
  const edits = useValueEdits(props);
  const [view, setView] = useState<View>("text");
  const [base, setBase] = useState(item);
  const [draft, setDraft] = useState<Draft>(() => startDraft(item));
  /** Bumped when a new value is read, so an open JSON editor starts again from it. */
  const [generation, setGeneration] = useState(0);
  // A new value read (the full one, or after a save): start again from it.
  if (base !== item) {
    setBase(item);
    setDraft(startDraft(item));
    setGeneration((g) => g + 1);
  }

  // Measured once per value read (a full value may be 64 MiB).
  const shown = useMemo(() => byteLength(item.bytes), [item]);
  const preview = isPreview(item);
  const tooLarge = isTooLargeToEdit(item);
  const readOnly = preview || tooLarge;
  // Parsed once per change of the text; compared once per change too.
  const read = useRead(draft);
  const changed = useMemo(() => !readOnly && read.bytes !== null && !sameBytes(read.bytes, item.bytes), [readOnly, read, item]);
  // A value too large to edit holds only its head in the draft: hex shows the value itself.
  const hexBytes = useMemo(() => (view === "hex" ? toByteArray(tooLarge ? item.bytes : (read.bytes ?? item.bytes)) : null), [view, tooLarge, read, item]);
  const jsonValid = useMemo(() => (view === "json" && draft.mode === "text" ? isJson(draft.text) : false), [view, draft]);
  const save = () => {
    if (!changed) return;
    void edits.run({ t: "set_string", v: { key: props.redisKey, value: read.bytes!, keep_ttl: true } });
  };

  return (
    <div className="grid gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <Tabs value={view} onValueChange={(v) => setView(v as View)} className="gap-0">
          <TabsList aria-label={t("redis.value.view.label")}>
            {VIEWS.map((v) => (
              <TabsTrigger key={v} value={v}>
                {t(`redis.value.view.${v}`)}
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        <span className="flex-1" />
        <Button type="button" size="sm" disabled={!changed || edits.pending} onClick={save}>
          {t("redis.value.save")}
        </Button>
      </div>

      {preview ? (
        <div className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
          <span className="min-w-0 flex-1">{t("redis.value.preview", { shown, total: item.len })}</span>
          <Button type="button" variant="outline" size="sm" disabled={loadingFull} onClick={onLoadFull}>
            {t("redis.value.load_full_value")}
          </Button>
        </div>
      ) : null}
      {tooLarge ? <p className="text-sm text-muted-foreground">{t("redis.value.too_large")}</p> : null}
      {fullError ? <Failure error={fullError} /> : null}
      {edits.failure ? <Failure error={edits.failure} /> : null}

      {view === "text" ? <BytesField label={t("redis.value.value")} draft={draft} read={read} onChange={setDraft} multiline readOnly={readOnly} /> : null}
      {view === "json" ? (
        draft.mode !== "text" ? (
          <p className="text-sm text-muted-foreground">{t("redis.value.json_needs_text")}</p>
        ) : (
          <>
            {readOnly ? null : <p className="text-xs text-muted-foreground">{t("redis.value.json_hint")}</p>}
            {jsonValid ? null : <p className="text-xs text-muted-foreground">{t("redis.value.json_invalid")}</p>}
            <JsonEditor
              key={generation}
              text={draft.text}
              readOnly={readOnly}
              label={t("redis.value.json_editor")}
              // An edit here is the text to save, exactly as in the editor.
              onEdit={(text) => setDraft({ mode: "text", text })}
            />
          </>
        )
      ) : null}
      {hexBytes ? (
        <>
          <p className="text-xs text-muted-foreground">{t("redis.value.hex_readonly")}</p>
          <HexView bytes={hexBytes} />
        </>
      ) : null}
    </div>
  );
}

/**
 * CodeMirror with JSON highlighting. It opens with `text`, pretty-printed
 * when it is valid JSON (read once, when it mounts); `onEdit` receives the
 * whole document after each user edit (nothing else changes it).
 */
function JsonEditor({ text, readOnly, label, onEdit }: { text: string; readOnly: boolean; label: string; onEdit: (text: string) => void }) {
  const host = useRef<HTMLDivElement>(null);
  const latest = useRef(onEdit);
  useLayoutEffect(() => {
    latest.current = onEdit;
  });
  const [opening] = useState(() => (isJson(text) ? prettyJson(text) : text));
  /** The document as last edited: an editor made again (another label) keeps it. */
  const doc = useRef(opening);

  useEffect(() => {
    if (!host.current) return;
    const view = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: doc.current,
        extensions: [
          ...baseExtensions(readOnly),
          json(),
          EditorView.contentAttributes.of({ "aria-label": label }),
          EditorView.updateListener.of((u) => {
            if (!u.docChanged) return;
            doc.current = u.state.doc.toString();
            latest.current(doc.current);
          }),
        ],
      }),
    });
    return () => view.destroy();
  }, [readOnly, label]);

  return <div ref={host} className="h-96 overflow-hidden rounded-md border" />;
}
