import { useQueryClient } from "@tanstack/react-query";
import { type KeyboardEvent, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { hasData, openDdlTab, openTableTab } from "@/app/tabActions";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import type { CompletionMeta } from "@/features/sql-editor/completion";
import type { CompletionTable_Serialize, ObjectRef_Serialize } from "@/ipc/bindings";
import { cn } from "@/lib/utils";
import { useUiStore } from "@/stores/ui";
import { ObjectKindIcon } from "./objectKindIcon";

const MAX_ITEMS = 50;

export interface QuickItem {
  connId: string;
  obj: ObjectRef_Serialize;
}

function itemKey(i: QuickItem): string {
  const o = i.obj;
  return [i.connId, o.kind, o.database, o.schema ?? "", o.parent ?? "", o.name, o.signature ?? ""].join("\u0000");
}

/**
 * The objects quick open can offer: those the object tree has loaded, plus
 * the tables of every cached completion schema, on open connections only.
 */
export function useQuickItems(enabled: boolean): QuickItem[] {
  const client = useQueryClient();
  const open = useSessions((s) => s.open);
  return useMemo(() => {
    if (!enabled) return [];
    const items = new Map<string, QuickItem>();
    const add = (item: QuickItem) => {
      if (open[item.connId]) items.set(itemKey(item), item);
    };
    for (const q of client.getQueryCache().findAll({ queryKey: ["explorer"] })) {
      const [, connId, level] = q.queryKey as [string, string, string];
      if (level !== "objects" || !Array.isArray(q.state.data)) continue;
      for (const obj of q.state.data as ObjectRef_Serialize[]) add({ connId, obj });
    }
    for (const q of client.getQueryCache().findAll({ queryKey: ["completion_schema"] })) {
      const meta = q.meta as CompletionMeta | undefined;
      if (!meta || !Array.isArray(q.state.data)) continue;
      for (const t of q.state.data as CompletionTable_Serialize[]) {
        add({
          connId: meta.connId,
          obj: { kind: "Table", database: meta.db, schema: t.schema, name: t.name, parent: null, signature: null },
        });
      }
    }
    return [...items.values()];
  }, [client, open, enabled]);
}

/** Items whose name contains `query` (case-insensitive), names starting with it first. */
export function filterItems(items: QuickItem[], query: string): QuickItem[] {
  const q = query.trim().toLowerCase();
  if (!q) return items.slice(0, MAX_ITEMS);
  const matches = items.filter((i) => i.obj.name.toLowerCase().includes(q));
  matches.sort((a, b) => {
    const pa = a.obj.name.toLowerCase().startsWith(q) ? 0 : 1;
    const pb = b.obj.name.toLowerCase().startsWith(q) ? 0 : 1;
    return pa - pb || a.obj.name.localeCompare(b.obj.name);
  });
  return matches.slice(0, MAX_ITEMS);
}

/** ⌘/Ctrl+P: find an object among those already loaded and open it. */
export function QuickOpen() {
  const open = useUiStore((s) => s.quickOpen);
  const setOpen = useUiStore((s) => s.setQuickOpen);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      {open ? <QuickOpenContent onDone={() => setOpen(false)} /> : null}
    </Dialog>
  );
}

function QuickOpenContent({ onDone }: { onDone: () => void }) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState(0);
  const items = useQuickItems(true);
  const matches = useMemo(() => filterItems(items, query), [items, query]);
  const connections = useConnections().data;
  const nameOf = (id: string) => connections?.find((c) => c.config.id === id)?.config.name ?? "";

  const choose = (item: QuickItem | undefined) => {
    if (!item) return;
    if (hasData(item.obj)) openTableTab(item.connId, item.obj);
    else openDdlTab(item.connId, item.obj);
    onDone();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSelected((i) => Math.min(i + 1, matches.length - 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSelected((i) => Math.max(i - 1, 0));
    } else if (e.key === "Enter") {
      e.preventDefault();
      choose(matches[selected]);
    }
  };

  return (
    <DialogContent className="sm:max-w-lg">
      <DialogHeader>
        <DialogTitle>{t("quick_open.title")}</DialogTitle>
        <DialogDescription>{t("quick_open.description")}</DialogDescription>
      </DialogHeader>
      <Input
        autoFocus
        role="combobox"
        aria-expanded
        aria-controls="quick-open-list"
        aria-label={t("quick_open.placeholder")}
        placeholder={t("quick_open.placeholder")}
        value={query}
        onChange={(e) => {
          setQuery(e.target.value);
          setSelected(0);
        }}
        onKeyDown={onKeyDown}
      />
      <ul id="quick-open-list" role="listbox" aria-label={t("quick_open.title")} className="max-h-80 overflow-auto">
        {matches.map((item, i) => (
          <li
            key={itemKey(item)}
            role="option"
            aria-selected={i === selected}
            className={cn(
              "flex cursor-default items-center gap-2 rounded-sm px-2 py-1 text-sm",
              i === selected && "bg-accent",
            )}
            onMouseEnter={() => setSelected(i)}
            onClick={() => choose(item)}
          >
            <ObjectKindIcon kind={item.obj.kind} />
            <span className="truncate font-medium">
              {item.obj.name}
              {typeof item.obj.signature === "string" ? `(${item.obj.signature})` : null}
            </span>
            <span className="truncate text-xs text-muted-foreground">
              {t("quick_open.where", {
                kind: t(`explorer.kind_one.${item.obj.kind}`),
                path: [item.obj.database, item.obj.schema].filter(Boolean).join("."),
                connection: nameOf(item.connId),
              })}
            </span>
          </li>
        ))}
        {matches.length === 0 ? (
          <li className="px-2 py-1 text-sm text-muted-foreground">
            {items.length === 0 ? t("quick_open.nothing_loaded") : t("quick_open.no_match")}
          </li>
        ) : null}
      </ul>
    </DialogContent>
  );
}
