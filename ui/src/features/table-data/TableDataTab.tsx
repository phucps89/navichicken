import { useInfiniteQuery } from "@tanstack/react-query";
import { Hash, Loader2, RefreshCw } from "lucide-react";
import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useTabGuard } from "@/app/tabGuards";
import type { Tab } from "@/app/tabsStore";
import { Button } from "@/components/ui/button";
import { useConnections, useOpenConnection } from "@/features/connections/queries";
import { useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useSessions } from "@/features/connections/sessionStore";
import { qualifiedName } from "@/features/grid/cellContent";
import { type GridSorting, type GridSource, ResultGrid } from "@/features/grid/ResultGrid";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import { commands, type CopyPart, type TablePage_Serialize, type TableRef_Serialize } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { handleShortcuts, isTextTarget, shortcutLabel } from "@/lib/shortcuts";
import { cn } from "@/lib/utils";
import { EMPTY_QUERY, FilterBar, type TableQuery } from "./FilterBar";
import { EditBar, useGridEdits } from "./useGridEdits";

/** Rows per `open_table_page` call. */
const PAGE_ROWS = 500;
/** Load the next page when the grid shows a row this close to the last loaded one. */
const PREFETCH_ROWS = 100;

function releaseAll(ids: Iterable<string>) {
  for (const id of ids) call(commands.releaseResult(id)).catch(() => undefined);
}

/**
 * The data of one table: pages read on the server (sorted and filtered
 * there, 500 rows at a time as the grid scrolls), editing with pending
 * changes applied in one transaction, and a row count on demand.
 */
export function TableDataTab({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const connections = useConnections();
  const connection = connections.data?.find((c) => c.config.id === tab.connId);
  // Changes on every (re)open: pages and their result ids belong to one opening.
  const generation = useSessions((s) => (tab.connId ? s.open[tab.connId]?.generation : undefined));
  // A connection whose tunnel gave up (`down`) must be opened again first.
  const isOpen = useConnectionUsable(tab.connId) && generation !== undefined;
  const openConnection = useOpenConnection();
  const [shown, setShown] = useState(active);
  if (active && !shown) setShown(true);
  const [query, setQuery] = useState<TableQuery>(EMPTY_QUERY);
  const [reload, setReload] = useState(0);
  const [count, setCount] = useState<{ value: number } | { error: unknown } | { loading: true } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const table = tab.table as TableRef_Serialize;
  const connId = tab.connId ?? "";

  const pages = useInfiniteQuery({
    queryKey: ["table-page", connId, generation, table, query, reload],
    queryFn: ({ pageParam }) =>
      call(
        commands.openTablePage(connId, table, {
          offset: pageParam,
          limit: PAGE_ROWS,
          sort: query.sort,
          filters: query.filters,
          raw_where: query.rawWhere.trim() === "" ? null : query.rawWhere,
        }),
      ),
    initialPageParam: 0,
    getNextPageParam: (last: TablePage_Serialize, all: TablePage_Serialize[]) =>
      last.has_more ? all.reduce((n, p) => n + p.rows.length, 0) : undefined,
    enabled: isOpen && shown && tab.table !== undefined,
    gcTime: 0,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
    retry: false,
  });

  // Page results are held by the backend for `fetch_cell`: release those no longer shown.
  const held = useRef(new Set<string>());
  useEffect(() => {
    const current = new Set((pages.data?.pages ?? []).map((p) => p.result_id));
    releaseAll([...held.current].filter((id) => !current.has(id)));
    held.current = current;
  }, [pages.data]);
  useEffect(() => () => releaseAll(held.current), []);

  const loaded = pages.data?.pages;
  const first = loaded?.[0];
  const rows = useMemo(() => loaded?.flatMap((p) => p.rows) ?? [], [loaded]);
  const columns = useMemo(() => first?.columns ?? [], [first]);
  const editable = first !== undefined && first.key_columns.length > 0 && first.read_only_reason === null;
  const edits = useGridEdits(
    editable ? { connId, table, only: false } : null,
    {
      keyColumns: first?.key_columns ?? [],
      // Never the display name: without a source column the backend marks
      // the page read-only (`edit.source_column_unknown`).
      sourceColumns: columns.map((c) => c.source_column),
      original: (i) => rows[i],
    },
    (n) => {
      setNotice(t("edit.applied", { count: n }));
      setCount(null);
      setReload((r) => r + 1);
    },
  );

  // Pending edits make "Close others / all" ask first.
  useTabGuard({ pendingEdits: edits.pending > 0 });

  const { hasNextPage, isFetchingNextPage, fetchNextPage } = pages;
  const source: GridSource | null = useMemo(() => {
    if (!loaded || !first) return null;
    return {
      key: first.result_id,
      columns,
      rowCount: rows.length,
      row: (i) => rows[i],
      partial: hasNextPage,
      insertTable: table,
      requestRows: (_start, end) => {
        if (end >= rows.length - PREFETCH_ROWS && hasNextPage && !isFetchingNextPage) void fetchNextPage();
      },
      copyParts: (indexes) => {
        // Each loaded page is its own buffered result: rows by page, in order
        // (never re-sorted on the backend: always its order 0).
        const parts: CopyPart[] = [];
        for (const i of indexes) {
          let offset = i;
          for (const page of loaded) {
            if (offset < page.rows.length) {
              const last = parts.at(-1);
              if (last?.result_id === page.result_id) last.rows.push(offset);
              else parts.push({ result_id: page.result_id, rows: [offset], generation: 0 });
              break;
            }
            offset -= page.rows.length;
          }
        }
        return parts;
      },
      // The loaded pages, in order (each its own buffered result, never re-sorted: order 0).
      findParts: loaded.map((page) => ({ result_id: page.result_id, generation: 0 })),
      fetchFull: (i, col) => {
        let offset = i;
        for (const page of loaded) {
          if (offset < page.rows.length) return call(commands.fetchCell(page.result_id, offset, col, 0));
          offset -= page.rows.length;
        }
        return Promise.reject(new Error(`row ${i} is not loaded`));
      },
    };
  }, [loaded, first, columns, rows, hasNextPage, isFetchingNextPage, fetchNextPage, table]);

  if (!tab.table) return null;
  if (connections.data && !connection) {
    return <p className="p-6 text-center text-muted-foreground">{t("editor.connection_missing")}</p>;
  }
  const kind = connection?.config.kind ?? "MySql";
  const env = connection ? envStyles(connection.config.environment) : null;
  const busy = edits.pending > 0;
  // Header clicks sort on the server, like the sort controls (page 1 again;
  // the backend still breaks ties by the key). Not while changes are pending.
  const sorting: GridSorting = {
    by: query.sort
      .map((s) => ({ col: columns.findIndex((c) => c.name === s.column), desc: s.desc }))
      .filter((s) => s.col >= 0),
    disabledHint: busy ? t("table_data.pending_first") : null,
    onChange: (next) => {
      setNotice(null);
      setCount(null);
      setQuery((q) => ({ ...q, sort: next.map((s) => ({ column: columns[s.col]?.name ?? "", desc: s.desc })) }));
    },
  };

  const refresh = () => {
    setNotice(null);
    setCount(null);
    setReload((r) => r + 1);
  };
  // Table shortcuts (`SHORTCUTS`, area "grid") while focus is in this tab,
  // except in its text fields (filters, the WHERE box).
  const onKeyDownCapture = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!isOpen || isTextTarget(e.target)) return;
    const editing = edits.editing !== null;
    handleShortcuts(e, {
      "grid.apply": editing ? () => (edits.pending > 0 ? edits.start() : setNotice(t("edit.nothing_to_apply"))) : undefined,
      "grid.refresh": () => (busy ? setNotice(t("table_data.pending_first")) : refresh()),
      "grid.discard": editing ? edits.requestDiscard : undefined,
      "grid.add_row": editing ? edits.addRow : undefined,
    });
  };

  const countRows = () => {
    setCount({ loading: true });
    call(commands.countRows(connId, table, query.filters, query.rawWhere.trim() === "" ? null : query.rawWhere)).then(
      (value) => setCount({ value }),
      (error: unknown) => setCount({ error }),
    );
  };

  return (
    <div className="flex h-full flex-col" onKeyDownCapture={onKeyDownCapture}>
      <div className={cn("flex flex-wrap items-center gap-2 border-b border-t-2 px-2 py-1 text-xs", env?.border)}>
        {connection ? <EnvBadge environment={connection.config.environment} /> : null}
        <span className="font-medium">{qualifiedName(table, kind)}</span>
        {connection ? <span className="text-muted-foreground">{connection.config.name}</span> : null}
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-6 px-2 text-xs"
          disabled={!isOpen || busy}
          title={
            busy
              ? t("table_data.pending_first")
              : t("shortcuts.hint", { label: t("table_data.refresh"), keys: shortcutLabel("grid.refresh") })
          }
          onClick={refresh}
        >
          <RefreshCw className="size-3" aria-hidden />
          {t("table_data.refresh")}
        </Button>
        <Button type="button" variant="ghost" size="sm" className="h-6 px-2 text-xs" disabled={!isOpen} onClick={countRows}>
          <Hash className="size-3" aria-hidden />
          {t("table_data.count")}
        </Button>
        {count && "value" in count ? <span role="status">{t("table_data.counted", { count: count.value })}</span> : null}
        {count && "loading" in count ? <Loader2 className="size-3 animate-spin" aria-label={t("table_data.counting")} /> : null}
        {count && "error" in count ? (
          <span role="alert" className="text-destructive">
            {errorText(count.error)}
          </span>
        ) : null}
        <span className="ml-auto text-muted-foreground">
          {pages.isFetching ? t("table_data.loading") : t("table_data.loaded", { count: rows.length })}
          {hasNextPage ? ` · ${t("table_data.more")}` : null}
        </span>
      </div>
      {!isOpen ? (
        <div className="grid justify-items-center gap-2 p-6 text-center text-muted-foreground">
          <p>{t("table_data.connection_closed")}</p>
          {connection ? (
            <Button type="button" size="sm" disabled={openConnection.isPending} onClick={() => openConnection.mutate(connection)}>
              {t("editor.open_connection")}
            </Button>
          ) : null}
        </div>
      ) : (
        <>
          <FilterBar
            columns={columns.map((c) => ({ name: c.name, dbType: c.db_type }))}
            disabled={busy}
            disabledHint={t("table_data.pending_first")}
            kind={kind}
            sort={query.sort}
            onApply={(q) => {
              setNotice(null);
              setCount(null);
              setQuery(q);
            }}
          />
          <EditBar edits={edits} readOnlyReason={first?.read_only_reason ?? null} notice={notice} addRowShortcut />
          {pages.error ? (
            <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
              {errorText(pages.error)}
            </p>
          ) : null}
          <div className="min-h-0 flex-1">
            {source ? (
              <ResultGrid
                source={source}
                kind={kind}
                tableName={qualifiedName(table, kind)}
                editing={edits.editing}
                label={t("table_data.grid_label", { name: table.name })}
                sorting={sorting}
              />
            ) : pages.isFetching ? (
              <p className="flex items-center justify-center gap-2 p-6 text-sm text-muted-foreground">
                <Loader2 className="size-4 animate-spin" aria-hidden />
                {t("table_data.loading")}
              </p>
            ) : null}
          </div>
        </>
      )}
    </div>
  );
}
