import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { mongoTarget, type Tab, useTabs } from "@/app/tabsStore";
import { ConnectionClosedBar, useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useConnections } from "@/features/connections/queries";
import { commands, type DocResultView_Serialize, type DocTarget } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { DocResultView, type DocWrites } from "./DocResultView";
import { IndexManager } from "./IndexManager";
import { defaultTabState, type MongoTabState } from "./mongoTabState";
import { useMongoCollections } from "./queries";
import { QueryBar, type FindFields } from "./QueryBar";

/** One shown page: its result, the query it answers and where it sits among the query's pages. */
interface ShownPage {
  view: DocResultView_Serialize;
  query: FindFields;
  /** Documents on the pages before this one. */
  before: number;
  /** `before` of each earlier page, oldest first (for Previous). */
  history: number[];
}

const releaseResult = (resultId: string) => void call(commands.releaseResult(resultId)).catch(() => undefined);

/**
 * The pages of a collection, each one `mongo_find(…, origin: "collection")`
 * of at most 500 documents. A result belongs to the connection, so before a
 * new page is shown (paging, running again, reloading after a write) the
 * previous page's result is released, and so is the shown one when the tab
 * closes (a page that arrives after that is released at once).
 *
 * Paging: the next page starts after the documents actually returned
 * (`skip + total_buffered`: the byte cap can cut a page short). A user
 * limit counts across pages: page one asks for `limit` (the backend keeps
 * 500 of it), each later page for what is left (`limit` minus the documents
 * shown before it); none is offered once it is used up.
 *
 * Every request has its own op id (a new UUID); while one runs another is
 * not started (Run and the pager wait), and Cancel stops it by that id.
 */
function useCollectionPages(connId: string | null, target: DocTarget, usable: boolean) {
  const [page, setPage] = useState<ShownPage | null>(null);
  const [running, setRunning] = useState<string | null>(null);
  const [error, setError] = useState<unknown>(null);
  const shown = useRef<string | null>(null);
  const runningRef = useRef<string | null>(null);
  const closed = useRef(false);
  // Read by `fetchPage` (a stable callback): nothing is sent while the connection cannot be used.
  const usableRef = useRef(usable);
  useEffect(() => {
    usableRef.current = usable;
  });

  useEffect(() => {
    closed.current = false;
    return () => {
      closed.current = true;
      // Checked once the commit is over: StrictMode (development) unmounts and
      // mounts again at once, and the page must survive that.
      queueMicrotask(() => {
        if (!closed.current) return;
        if (runningRef.current) void call(commands.mongoCancel(runningRef.current)).catch(() => undefined);
        if (shown.current) releaseResult(shown.current);
        shown.current = null;
      });
    };
  }, []);

  const fetchPage = useCallback(
    async (query: FindFields, before: number, history: number[]) => {
      if (!connId || !usableRef.current || runningRef.current) return;
      const opId = crypto.randomUUID();
      runningRef.current = opId;
      setRunning(opId);
      setError(null);
      try {
        const view = await call(
          commands.mongoFind(
            connId,
            {
              target,
              filter: query.filter,
              projection: query.projection,
              sort: query.sort,
              skip: query.skip + before,
              limit: query.limit === null ? null : query.limit - before,
            },
            opId,
            "collection",
          ),
        );
        if (closed.current) {
          releaseResult(view.result_id);
          return;
        }
        if (shown.current && shown.current !== view.result_id) releaseResult(shown.current);
        shown.current = view.result_id;
        setPage({ view, query, before, history });
      } catch (e) {
        if (!closed.current) setError(e);
      } finally {
        runningRef.current = null;
        if (!closed.current) setRunning(null);
      }
    },
    [connId, target],
  );

  const shownCount = page ? page.before + page.view.total_buffered : 0;
  const left = page?.query.limit === null || page === null ? Infinity : page.query.limit - shownCount;
  return {
    page,
    running: running !== null,
    error,
    run: (query: FindFields) => void fetchPage(query, 0, []),
    reload: () => {
      if (page) void fetchPage(page.query, page.before, page.history);
    },
    canNext: page !== null && page.view.page.has_more && page.view.total_buffered > 0 && left > 0,
    next: () => {
      if (page) void fetchPage(page.query, shownCount, [...page.history, page.before]);
    },
    canPrev: page !== null && page.history.length > 0,
    prev: () => {
      if (page && page.history.length > 0) void fetchPage(page.query, page.history[page.history.length - 1]!, page.history.slice(0, -1));
    },
    cancel: () => {
      if (runningRef.current) void call(commands.mongoCancel(runningRef.current)).catch(() => undefined);
    },
  };
}

const fieldsOf = (s: MongoTabState): FindFields => ({ filter: s.filter, projection: s.projection, sort: s.sort, skip: s.skip, limit: s.limit });

/**
 * The documents of one collection (or view): the query bar (its fields
 * live in the tab's `mongoState`, so they are autosaved and restored), then
 * the page of documents as a table or JSON tree, with paging, export and
 * document edits. The first page is read when the tab opens.
 *
 * A collection (not a view: it has no indexes of its own) also has its
 * index manager (`tab.mongoView`); the page of documents is kept while it
 * is shown.
 *
 * While the connection cannot be used (closed, lost, deleted) a line says so
 * and offers to open it; what is shown stays, its controls disabled. The
 * first page waits for the connection to be open.
 */
export function MongoCollectionTab({ tab }: { tab: Tab }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  // The store's tab: the query bar writes to it as the user types.
  const live = useTabs((s) => s.tabs.find((x) => x.id === tab.id)) ?? tab;
  const target = mongoTarget(live) ?? { database: live.database ?? "", collection: "" };
  const state = live.mongoState ?? defaultTabState(target);
  const connection = useConnections().data?.find((c) => c.config.id === live.connId);
  const usable = useConnectionUsable(live.connId);
  const pages = useCollectionPages(live.connId, target, usable);
  const isView = useMongoCollections(live.connId ?? "", target.database, live.connId !== null).data?.find((c) => c.name === target.collection)?.kind === "view";
  const showIndexes = live.mongoView === "indexes" && !isView && connection !== undefined && live.connId !== null;

  // The first page, once.
  const started = useRef(false);
  const run = pages.run;
  const initial = useRef(fieldsOf(state));
  useEffect(() => {
    if (started.current || !live.connId || !usable) return;
    started.current = true;
    run(initial.current);
  }, [live.connId, usable, run]);

  const writes: DocWrites | null =
    connection && live.connId ? { connection, connId: live.connId, target, reload: pages.reload } : null;
  const page = pages.page;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <ConnectionClosedBar connId={live.connId} />
      {/* Every control that needs the connection is disabled while it cannot be used. */}
      <fieldset disabled={!usable} className="contents">
        <header className="flex items-center gap-2 border-b px-2 py-1 text-xs">
          <span className="font-mono text-muted-foreground">{`${target.database}.${target.collection}`}</span>
          {isView ? null : (
            <div role="group" aria-label={t("mongo.index.sub_view")} className="ml-auto flex">
              <SubViewButton active={!showIndexes} onClick={() => useTabs.getState().update(live.id, { mongoView: "documents" })}>
                {t("mongo.index.documents")}
              </SubViewButton>
              <SubViewButton active={showIndexes} onClick={() => useTabs.getState().update(live.id, { mongoView: "indexes" })}>
                {t("mongo.index.title")}
              </SubViewButton>
            </div>
          )}
        </header>
        {/* Hidden, not unmounted, while the indexes are shown: the page, its view and the typed fields stay. */}
        <div hidden={showIndexes} className={showIndexes ? "hidden" : "flex min-h-0 flex-1 flex-col"}>
          <QueryBar
            connId={live.connId}
            target={target}
            value={fieldsOf(state)}
            onChange={(patch) => useTabs.getState().updateMongoState(live.id, patch)}
            running={pages.running}
            onRun={pages.run}
            onCancel={pages.cancel}
          />
          {pages.error ? (
            <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
              {errorText(pages.error)}
            </p>
          ) : null}
          <div className="min-h-0 flex-1">
            {page ? (
              <DocResultView
                view={page.view}
                rowOffset={0}
                busy={pages.running}
                pager={{
                  from: page.before + 1,
                  to: page.before + page.view.total_buffered,
                  canPrev: pages.canPrev,
                  canNext: pages.canNext,
                  onPrev: pages.prev,
                  onNext: pages.next,
                }}
                writes={writes}
                exportName={target.collection}
                exportPageOnly
              />
            ) : pages.running ? (
              <p className="p-3 text-sm text-muted-foreground">{t("mongo.result.loading")}</p>
            ) : null}
          </div>
        </div>
        {showIndexes && connection && live.connId ? (
          <div className="min-h-0 flex-1">
            <IndexManager connection={connection} connId={live.connId} target={target} />
          </div>
        ) : null}
      </fieldset>
    </div>
  );
}

function SubViewButton({ active, onClick, children }: { active: boolean; onClick: () => void; children: string }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={cn("rounded px-2 py-0.5", active ? "bg-accent font-medium text-accent-foreground" : "text-muted-foreground hover:bg-muted")}
    >
      {children}
    </button>
  );
}
