import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight } from "lucide-react";
import { type MouseEvent, type ReactNode, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type DocPage_Serialize, type DocRow_Serialize } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { ejsonToShell, ejsonTypeLabel, entriesOf, isContainer, parseEjson } from "./ejsonDisplay";

/** Longest value text shown on a node's line. */
const VALUE_MAX = 200;

const cut = (s: string) => (s.length > VALUE_MAX ? `${s.slice(0, VALUE_MAX - 1)}…` : s);

/** The `_id` of a row as shell-JSON. */
function idText(row: DocRow_Serialize): string | null {
  if (row.id === null) return null;
  try {
    return ejsonToShell(parseEjson(row.id), false);
  } catch {
    return row.id;
  }
}

/** The children of a nested value: fields of a document, elements (keyed by index) of an array. */
function childrenOf(v: unknown): [string, unknown][] {
  return Array.isArray(v) ? v.map((item, i) => [String(i), item]) : (entriesOf(v) ?? []);
}

function Toggle({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  const { t } = useTranslation();
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <button
      type="button"
      aria-label={open ? t("mongo.json.collapse") : t("mongo.json.expand")}
      className="rounded p-0.5 text-muted-foreground hover:bg-muted"
      onClick={onToggle}
    >
      <Icon className="size-3.5" aria-hidden />
    </button>
  );
}

function TypeLabel({ v }: { v: unknown }) {
  return <span className="ml-2 rounded bg-muted px-1 font-sans text-[10px] text-muted-foreground">{ejsonTypeLabel(v)}</span>;
}

/** One field (or element) of a document; a nested value opens on demand. */
function FieldNode({ name, value }: { name: string; value: unknown }) {
  const [open, setOpen] = useState(false);
  const nested = isContainer(value);
  const children = nested ? childrenOf(value) : [];
  const summary = nested ? (Array.isArray(value) ? `[${children.length}]` : `{${children.length}}`) : cut(ejsonToShell(value, false));
  return (
    <li role="treeitem" aria-label={name} aria-expanded={nested ? open : undefined} className="font-mono text-xs">
      <div className="flex items-center gap-1 py-0.5">
        {nested ? <Toggle open={open} onToggle={() => setOpen((o) => !o)} /> : <span className="w-[18px]" />}
        <span className="text-blue-700 dark:text-blue-300">{name}</span>
        <span className="text-muted-foreground">:</span>
        <span className="truncate">{summary}</span>
        <TypeLabel v={value} />
      </div>
      {nested && open ? <Fields entries={children} /> : null}
    </li>
  );
}

function Fields({ entries }: { entries: [string, unknown][] }) {
  return (
    <ul role="group" className="ml-4 border-l pl-2">
      {entries.map(([k, v], i) => (
        <FieldNode key={`${i}:${k}`} name={k} value={v} />
      ))}
    </ul>
  );
}

/** A document too large to come inline: its text, loaded when it is opened. */
function DocumentText({ resultId, index }: { resultId: string; index: number }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const text = useQuery({
    queryKey: ["mongo_document_text", resultId, index],
    queryFn: () => call(commands.mongoDocumentText(resultId, index)),
    gcTime: 0,
    staleTime: 0,
    retry: false,
  });
  if (text.isPending) return <p className="ml-6 text-xs text-muted-foreground">{t("mongo.doc.loading")}</p>;
  if (text.isError) {
    return (
      <p role="alert" className="ml-6 text-xs text-destructive">
        {errorText(text.error)}
      </p>
    );
  }
  return <pre className="ml-6 overflow-auto font-mono text-xs whitespace-pre">{text.data}</pre>;
}

/** The fields of an inline document, read when it is opened (and again whenever its text changes). */
function InlineDocument({ ejson }: { ejson: string }) {
  const { t } = useTranslation();
  const parsed = useMemo(() => {
    try {
      return { ok: true as const, value: parseEjson(ejson) };
    } catch {
      return { ok: false as const };
    }
  }, [ejson]);
  if (!parsed.ok) return <p className="ml-6 text-xs text-destructive">{t("mongo.json.unreadable")}</p>;
  return <Fields entries={childrenOf(parsed.value)} />;
}

function DocumentNode({
  row,
  n,
  index,
  resultId,
  selected,
  onSelect,
}: {
  row: DocRow_Serialize;
  n: number;
  index: number;
  resultId: string;
  selected: boolean;
  onSelect: (e: MouseEvent) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const id = idText(row);
  let body: ReactNode = null;
  if (open) body = row.ejson !== null ? <InlineDocument ejson={row.ejson} /> : <DocumentText resultId={resultId} index={index} />;
  return (
    <li role="treeitem" aria-label={t("mongo.json.document", { n })} aria-expanded={open} aria-selected={selected} className="text-xs">
      <div className={cn("flex items-center gap-1 rounded py-0.5", selected && "bg-accent")}>
        <Toggle open={open} onToggle={() => setOpen((o) => !o)} />
        <span className="flex min-w-0 flex-1 cursor-default items-center gap-1 font-mono" onClick={onSelect}>
          <span className="text-muted-foreground">{n}</span>
          <span className="truncate">{id ?? t("mongo.json.no_id")}</span>
          <span className="ml-2 rounded bg-muted px-1 font-sans text-[10px] text-muted-foreground">{ejsonTypeLabel({})}</span>
        </span>
      </div>
      {body}
    </li>
  );
}

/**
 * A page of documents as a tree: one node per document (its `_id`), opened
 * on demand; inside, a node per field with its value and BSON type, nested
 * documents and arrays opened on demand too. A document that did not come
 * inline (`ejson: null`) shows its text, loaded with `mongo_document_text`
 * when it is opened. Clicking a document selects it (⌘/Ctrl adds or removes).
 */
export function JsonTree({
  page,
  resultId,
  rowOffset,
  selected,
  onSelectedChange,
}: {
  page: DocPage_Serialize;
  resultId: string;
  /** Buffer index of the page's first document. */
  rowOffset: number;
  selected: number[];
  onSelectedChange: (rows: number[]) => void;
}) {
  const { t } = useTranslation();
  const select = (i: number, e: MouseEvent) => {
    if (e.metaKey || e.ctrlKey) onSelectedChange(selected.includes(i) ? selected.filter((r) => r !== i) : [...selected, i].sort((a, b) => a - b));
    else onSelectedChange([i]);
  };
  return (
    <ul role="tree" aria-label={t("mongo.json.tree")} aria-multiselectable className="h-full overflow-auto p-2">
      {page.rows.map((row, i) => (
        <DocumentNode
          // By `_id`: a node (and whether it is open) never passes to another document.
          key={row.id ?? `#${i}`}
          row={row}
          n={rowOffset + i + 1}
          index={rowOffset + i}
          resultId={resultId}
          selected={selected.includes(i)}
          onSelect={(e) => select(i, e)}
        />
      ))}
    </ul>
  );
}
