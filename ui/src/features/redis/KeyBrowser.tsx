import { useVirtualizer } from "@tanstack/react-virtual";
import { ChevronDown, ChevronRight, Folder, KeyRound } from "lucide-react";
import { type CSSProperties, type FormEvent, type KeyboardEvent, useCallback, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { commands, type IpcBytes, type KeyEntry, type KeyType, type KvOverview } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { bytesId, bytesToDisplay, displayToBytes, sameBytes } from "./bytes";
import { keyTypeLabel } from "./KeyHeader";
import { buildKeyTree, type TreeRow, visibleRows } from "./keyTree";

/** Keys asked for per scan page (the backend's default page). */
export const SCAN_PAGE = 1000;
/** Separator used until the overview says otherwise. */
const DEFAULT_SEPARATOR = ":";
const ROW_HEIGHT = 24;

/** What a scan matches: the `MATCH` pattern and `TYPE` filter it was started with. */
interface ScanFilter {
  pattern: IpcBytes | null;
  key_type: KeyType | null;
}

interface ScanState {
  /** The connection and database these keys belong to. */
  scope: string;
  entries: KeyEntry[];
  /** Where "Load more" continues; `null` once the scan is finished. */
  cursor: string | null;
  /** The running scan's filter; `null` before the first scan. */
  filter: ScanFilter | null;
  loading: boolean;
  error: unknown;
}

/** The keys loaded so far and the actions on them. */
export interface KeyScan {
  entries: KeyEntry[];
  cursor: string | null;
  /** A scan was started (the list reflects it). */
  started: boolean;
  loading: boolean;
  error: unknown;
  /** Starts a fresh scan: one `redis_scan` page. */
  scan: (pattern: IpcBytes | null, keyType: KeyType | null) => void;
  /** The next page of the current scan (same filter): one `redis_scan` page. */
  loadMore: () => void;
  remove: (key: IpcBytes) => void;
  rename: (from: IpcBytes, to: IpcBytes) => void;
  add: (entry: KeyEntry) => void;
}

const initial = (scope: string): ScanState => ({ scope, entries: [], cursor: null, filter: null, loading: false, error: null });

/** `entries` then the keys of `more` not already there (by bytes). */
function appendNew(entries: KeyEntry[], more: KeyEntry[]): KeyEntry[] {
  const seen = new Set(entries.map((e) => bytesId(e.key)));
  const out = [...entries];
  for (const e of more) {
    const id = bytesId(e.key);
    if (!seen.has(id)) {
      seen.add(id);
      out.push(e);
    }
  }
  return out;
}

/**
 * The key list of database `db`, read with `SCAN` (never `KEYS`) one page
 * per call of `scan` / `loadMore`, and only then: nothing is read on its
 * own. While a page loads, further calls are ignored. Pages are merged by
 * key bytes (SCAN may return a key twice).
 */
export function useKeyScan(connId: string, db: number): KeyScan {
  const scope = `${connId}\u0000${db}`;
  const [stored, setState] = useState<ScanState>(() => initial(scope));
  const state = stored.scope === scope ? stored : initial(scope);
  /** The scope whose page is loading, if any. */
  const inFlight = useRef<string | null>(null);

  const page = useCallback(
    async (filter: ScanFilter, cursor: string | null) => {
      if (inFlight.current === scope) return;
      inFlight.current = scope;
      const update = (f: (s: ScanState) => ScanState) => setState((s) => f(s.scope === scope ? s : initial(scope)));
      update((s) => ({ ...s, loading: true, error: null }));
      try {
        const p = await call(commands.redisScan(connId, { db, cursor, pattern: filter.pattern, key_type: filter.key_type, limit: SCAN_PAGE }));
        update((s) => ({
          ...s,
          entries: appendNew(cursor === null ? [] : s.entries, p.keys),
          cursor: p.cursor,
          filter,
          loading: false,
        }));
      } catch (e) {
        update((s) => ({ ...s, loading: false, error: e }));
      } finally {
        if (inFlight.current === scope) inFlight.current = null;
      }
    },
    [connId, db, scope],
  );

  const edit = useCallback(
    (f: (entries: KeyEntry[]) => KeyEntry[]) =>
      setState((s) => {
        const base = s.scope === scope ? s : initial(scope);
        return { ...base, entries: f(base.entries) };
      }),
    [scope],
  );

  return {
    entries: state.entries,
    cursor: state.cursor,
    started: state.filter !== null,
    loading: state.loading,
    error: state.error,
    scan: (pattern, keyType) => void page({ pattern, key_type: keyType }, null),
    loadMore: () => {
      if (state.filter && state.cursor !== null) void page(state.filter, state.cursor);
    },
    remove: (key) => edit((es) => es.filter((e) => !sameBytes(e.key, key))),
    rename: (from, to) =>
      edit((es) => es.filter((e) => !sameBytes(e.key, to)).map((e) => (sameBytes(e.key, from) ? { ...e, key: to } : e))),
    add: (entry) => edit((es) => appendNew(es, [entry])),
  };
}

const TYPE_FILTERS = ["string", "hash", "list", "set", "zset", "stream"] as const;

/**
 * The key browser: a pattern (glob, `*` by default, sent as typed) and a
 * type filter, applied only when submitted (Scan or Enter); the loaded keys
 * as a tree split on the overview's separator, in a windowed list; "Load
 * more" continues the scan's cursor. Shows the keys loaded and the
 * database's total from the overview.
 */
export function KeyBrowser({
  scan,
  overview,
  db,
  selected,
  onSelect,
  onNewKey,
  ready = true,
}: {
  scan: KeyScan;
  overview: KvOverview | undefined;
  db: number;
  selected: IpcBytes | null;
  onSelect: (entry: KeyEntry) => void;
  onNewKey: () => void;
  /** Scanning is allowed (the database is known). */
  ready?: boolean;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const [pattern, setPattern] = useState("*");
  const [typeFilter, setTypeFilter] = useState("");
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const [focusIndex, setFocusIndex] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);

  const separator = overview?.separator ?? DEFAULT_SEPARATOR;
  const root = useMemo(() => buildKeyTree(scan.entries, separator), [scan.entries, separator]);
  const rows = useMemo(() => visibleRows(root, expanded), [root, expanded]);
  const selectedId = selected ? `k:${bytesId(selected)}` : null;
  const total = overview?.databases.find((d) => d.index === db)?.keys;
  const canScan = ready && !scan.loading;

  // The virtualizer is read on every render (nothing here is memoized by the compiler).
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => listRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 12,
  });

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!canScan) return;
    scan.scan(pattern === "" ? null : displayToBytes(pattern, "text"), typeFilter ? ({ t: typeFilter } as KeyType) : null);
  };

  const toggle = (folderId: string, open?: boolean) =>
    setExpanded((s) => {
      const isOpen = s.has(folderId);
      if (open === isOpen) return s;
      const next = new Set(s);
      if (isOpen) next.delete(folderId);
      else next.add(folderId);
      return next;
    });

  const activate = (row: TreeRow) => {
    if (row.node.kind === "folder") toggle(row.node.id);
    else onSelect(row.node.entry);
  };

  const focusRow = (index: number) => {
    if (index < 0 || index >= rows.length) return;
    setFocusIndex(index);
    const find = () => listRef.current?.querySelector<HTMLElement>(`[data-row="${index}"]`);
    const el = find();
    if (el) return el.focus();
    virtualizer.scrollToIndex(index);
    requestAnimationFrame(() => find()?.focus());
  };

  const onRowKey = (e: KeyboardEvent, row: TreeRow, index: number) => {
    const folder = row.node.kind === "folder";
    switch (e.key) {
      case "Enter":
      case " ":
        activate(row);
        break;
      case "ArrowDown":
        focusRow(index + 1);
        break;
      case "ArrowUp":
        focusRow(index - 1);
        break;
      case "ArrowRight":
        if (folder) toggle(row.id, true);
        break;
      case "ArrowLeft":
        if (folder) toggle(row.id, false);
        break;
      default:
        return;
    }
    e.preventDefault();
  };

  const tabStop = Math.min(focusIndex, Math.max(rows.length - 1, 0));

  return (
    <div className="flex h-full min-h-0 flex-col">
      <form className="grid gap-2 border-b p-2" onSubmit={submit}>
        <div className="grid gap-1">
          <Label htmlFor={`${id}-pattern`}>{t("redis.keys.pattern")}</Label>
          <Input id={`${id}-pattern`} className="font-mono" value={pattern} onChange={(e) => setPattern(e.target.value)} />
        </div>
        <div className="flex items-end gap-2">
          <div className="grid flex-1 gap-1">
            <Label htmlFor={`${id}-type`}>{t("redis.keys.type_filter")}</Label>
            <NativeSelect id={`${id}-type`} value={typeFilter} onChange={(e) => setTypeFilter(e.target.value)}>
              <option value="">{t("redis.keys.all_types")}</option>
              {TYPE_FILTERS.map((k) => (
                <option key={k} value={k}>
                  {t(`redis.type.${k}`)}
                </option>
              ))}
            </NativeSelect>
          </div>
          <Button type="submit" disabled={!canScan}>
            {t("redis.keys.scan")}
          </Button>
          <Button type="button" variant="outline" onClick={onNewKey}>
            {t("redis.keys.new_key")}
          </Button>
        </div>
      </form>

      {scan.error ? (
        <p role="alert" className="border-b p-2 text-sm text-destructive">
          {errorText(scan.error)}
        </p>
      ) : null}
      {!scan.started && !scan.loading ? <p className="p-2 text-sm text-muted-foreground">{t("redis.keys.not_scanned")}</p> : null}
      {scan.started && !scan.loading && rows.length === 0 ? <p className="p-2 text-sm text-muted-foreground">{t("redis.keys.none")}</p> : null}

      <div ref={listRef} role="tree" aria-label={t("redis.keys.tree")} aria-busy={scan.loading || undefined} className="min-h-0 flex-1 overflow-auto">
        <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
          {virtualizer.getVirtualItems().map((item) => {
            const row = rows[item.index];
            if (!row) return null;
            return (
              <Row
                key={row.id}
                row={row}
                index={item.index}
                selected={row.id === selectedId}
                tabbable={item.index === tabStop}
                style={{ transform: `translateY(${item.start}px)`, height: item.size }}
                onActivate={() => {
                  setFocusIndex(item.index);
                  activate(row);
                }}
                onKeyDown={(e) => onRowKey(e, row, item.index)}
              />
            );
          })}
        </div>
      </div>

      <div className="flex items-center gap-2 border-t p-2 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">
          {scan.started
            ? total === undefined
              ? t("redis.keys.loaded", { loaded: scan.entries.length })
              : t("redis.keys.loaded_of", { loaded: scan.entries.length, total })
            : total === undefined
              ? null
              : t("redis.keys.total", { total })}
          {scan.loading ? ` ${t("redis.keys.loading")}` : null}
        </span>
        {scan.started && scan.cursor !== null ? (
          <Button type="button" variant="outline" size="sm" disabled={!canScan} onClick={scan.loadMore}>
            {t("redis.keys.load_more")}
          </Button>
        ) : null}
        {scan.started && scan.cursor === null && !scan.loading && !scan.error ? <span>{t("redis.keys.all_loaded")}</span> : null}
      </div>
    </div>
  );
}

function Row({
  row,
  index,
  selected,
  tabbable,
  style,
  onActivate,
  onKeyDown,
}: {
  row: TreeRow;
  index: number;
  selected: boolean;
  tabbable: boolean;
  style: CSSProperties;
  onActivate: () => void;
  onKeyDown: (e: KeyboardEvent) => void;
}) {
  const { t } = useTranslation();
  const node = row.node;
  const label =
    node.kind === "folder"
      ? t("redis.keys.folder", { name: node.name, keys: node.count })
      : // A key ending with the separator has an empty last segment: show it whole.
        node.name || bytesToDisplay(node.entry.key);
  return (
    <div
      role="treeitem"
      aria-level={row.depth + 1}
      aria-expanded={node.kind === "folder" ? row.expanded : undefined}
      aria-selected={node.kind === "key" ? selected : undefined}
      aria-label={label}
      title={node.kind === "key" ? bytesToDisplay(node.entry.key) : undefined}
      data-row={index}
      tabIndex={tabbable ? 0 : -1}
      style={{ ...style, paddingLeft: 8 + row.depth * 14 }}
      className={cn(
        "absolute top-0 left-0 flex w-full cursor-default items-center gap-1 pr-2 text-sm outline-none select-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring",
        selected && "bg-accent font-medium",
      )}
      onClick={onActivate}
      onKeyDown={onKeyDown}
    >
      {node.kind === "folder" ? (
        <>
          {row.expanded ? <ChevronDown className="size-3.5 shrink-0" aria-hidden /> : <ChevronRight className="size-3.5 shrink-0" aria-hidden />}
          <Folder className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
          <span className="truncate">{label}</span>
        </>
      ) : (
        <>
          <span className="w-3.5 shrink-0" />
          <KeyRound className="size-3.5 shrink-0 text-muted-foreground" aria-hidden />
          <span className="min-w-0 flex-1 truncate font-mono">{label}</span>
          <span aria-hidden className="shrink-0 rounded bg-muted px-1 text-[10px] text-muted-foreground uppercase">
            {keyTypeLabel(t, node.entry.key_type)}
          </span>
        </>
      )}
    </div>
  );
}
