import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { Tab } from "@/app/tabsStore";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ConnectionClosedBar, useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useConnections } from "@/features/connections/queries";
import type { KeyEntry } from "@/ipc/bindings";
import { bytesId } from "./bytes";
import { Console } from "./Console";
import { KeyBrowser, useKeyScan } from "./KeyBrowser";
import { KeyHeader } from "./KeyHeader";
import { NewKeyDialog } from "./NewKeyDialog";
import { redisKeys, useRedisOverview } from "./queries";
import { ServerPanel } from "./ServerPanel";
import { ValueEditor } from "./ValueEditor";

/** The sub-views of a Redis tab. */
export type RedisView = "keys" | "console" | "server";

const VIEWS: RedisView[] = ["keys", "console", "server"];

/**
 * A Redis tab: one database (`tab.redisDb`) of a connection, with its key
 * browser, console and server panel as sub-tabs. A cluster has only
 * database 0, whatever the tab says.
 *
 * The console and the server panel are mounted when first shown (the
 * console opens its backend session then) and stay mounted until the tab
 * closes, which closes the console.
 *
 * While the connection cannot be used (closed, lost, deleted) a line says so
 * and offers to open it; the views stay as they were, their controls
 * disabled. A console dropped with its connection starts again on its next
 * line.
 */
export function RedisTab({ tab }: { tab: Tab }) {
  const { t } = useTranslation();
  const [view, setView] = useState<RedisView>("keys");
  const [shown, setShown] = useState<ReadonlySet<RedisView>>(() => new Set(["keys"]));
  const connId = tab.connId ?? "";
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const usable = useConnectionUsable(tab.connId);
  const overview = useRedisOverview(tab.connId);
  const db = overview.data?.mode === "cluster" ? 0 : (tab.redisDb ?? 0);
  // The overview says whether this is a cluster (database 0 only).
  const ready = overview.data !== undefined || overview.isError;
  const scan = useKeyScan(connId, db);
  const [selected, setSelected] = useState<KeyEntry | null>(null);
  const [creating, setCreating] = useState(false);
  const client = useQueryClient();
  /** The database's key count changed: read the overview again. */
  const countsChanged = () => void client.invalidateQueries({ queryKey: redisKeys.overview(connId) });

  return (
    <div className="flex h-full min-h-0 flex-col">
      <ConnectionClosedBar connId={tab.connId} />
      <Tabs
        value={view}
        onValueChange={(v) => {
          setView(v as RedisView);
          setShown((s) => (s.has(v as RedisView) ? s : new Set([...s, v as RedisView])));
        }}
        className="min-h-0 flex-1 gap-0"
      >
        <TabsList aria-label={t("redis.tab.views", { db: tab.redisDb ?? 0 })} className="m-1">
          {VIEWS.map((v) => (
            <TabsTrigger key={v} value={v}>
              {t(`redis.tab.${v}`)}
            </TabsTrigger>
          ))}
        </TabsList>
        {/* Every control that needs the connection is disabled while it cannot be used. */}
        <fieldset disabled={!usable} className="contents">
          {/* Kept mounted while another sub-tab shows: the pattern, open folders and scroll stay. */}
          <TabsContent value="keys" forceMount className="min-h-0 border-t data-[state=inactive]:hidden">
            {tab.connId ? (
              <div className="flex h-full min-h-0">
                <div className="flex w-80 shrink-0 flex-col border-r">
                  <KeyBrowser
                    scan={scan}
                    overview={overview.data}
                    db={db}
                    ready={ready && usable}
                    selected={selected?.key ?? null}
                    onSelect={setSelected}
                    onNewKey={() => setCreating(true)}
                  />
                </div>
                <div className="min-w-0 flex-1 overflow-auto">
                  {selected && connection ? (
                    <>
                      <KeyHeader
                        key={`${db}:${bytesId(selected.key)}`}
                        connection={connection}
                        db={db}
                        entry={selected}
                        onRenamed={(newKey) => {
                          scan.rename(selected.key, newKey);
                          setSelected({ ...selected, key: newKey });
                        }}
                        onDeleted={() => {
                          scan.remove(selected.key);
                          setSelected(null);
                          countsChanged();
                        }}
                      />
                      <ValueEditor key={`value:${db}:${bytesId(selected.key)}`} connection={connection} db={db} entry={selected} />
                    </>
                  ) : (
                    <p className="p-3 text-sm text-muted-foreground">{t("redis.key.select_hint")}</p>
                  )}
                </div>
              </div>
            ) : null}
            {connection ? (
              <NewKeyDialog
                open={creating}
                onOpenChange={setCreating}
                connection={connection}
                db={db}
                onCreated={(entry) => {
                  scan.add(entry);
                  setSelected(entry);
                  countsChanged();
                }}
              />
            ) : null}
          </TabsContent>
          <TabsContent value="console" forceMount className="min-h-0 border-t data-[state=inactive]:hidden">
            {shown.has("console") && connection && ready ? <Console key={db} connection={connection} db={db} /> : null}
          </TabsContent>
          <TabsContent value="server" forceMount className="min-h-0 border-t data-[state=inactive]:hidden">
            {shown.has("server") && tab.connId && ready ? <ServerPanel connId={tab.connId} overview={overview.data} /> : null}
          </TabsContent>
        </fieldset>
      </Tabs>
    </div>
  );
}
