import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, RefreshCw } from "lucide-react";
import { useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { formatNumber } from "@/i18n/format";
import { commands, type ClientEntry, type InfoSection, type KvOverview, type SlowlogEntry_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { displayText } from "./bytes";
import { redisKeys } from "./queries";
import { Failure } from "./viewers/shared";

/** `SLOWLOG GET` entries read. */
export const SLOWLOG_COUNT = 128;

/**
 * The server panel of a Redis tab: `INFO` by section (collapsible, with a
 * filter), `CLIENT LIST` and the slow log (last [`SLOWLOG_COUNT`]), read
 * again by Refresh. On a cluster a node picker chooses the node (the first
 * primary at first); standalone reads the default node.
 */
export function ServerPanel({ connId, overview }: { connId: string; overview: KvOverview | undefined }) {
  const { t } = useTranslation();
  const nodes = overview?.mode === "cluster" ? overview.nodes : [];
  const [picked, setPicked] = useState<string | null>(null);
  // A picked node that left the cluster falls back to the first primary.
  const node = nodes.length > 0 ? (nodes.find((n) => n.id === picked) ?? nodes.find((n) => n.primary) ?? nodes[0]!).id : null;

  const info = useQuery({
    queryKey: redisKeys.serverInfo(connId, node),
    queryFn: () => call(commands.redisServerInfo(connId, node)),
  });
  const clients = useQuery({
    queryKey: redisKeys.clientList(connId, node),
    queryFn: () => call(commands.redisClientList(connId, node)),
  });
  const slowlog = useQuery({
    queryKey: redisKeys.slowlog(connId, node, SLOWLOG_COUNT),
    queryFn: () => call(commands.redisSlowlog(connId, node, SLOWLOG_COUNT)),
  });
  const refresh = () => void Promise.all([info.refetch(), clients.refetch(), slowlog.refetch()]);
  const fetching = info.isFetching || clients.isFetching || slowlog.isFetching;
  const id = useId();

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center gap-2 border-b px-2 py-1">
        {nodes.length > 0 ? (
          <NativeSelect className="h-7 w-64 text-xs" aria-label={t("redis.server.node")} value={node ?? ""} onChange={(e) => setPicked(e.target.value)}>
            {nodes.map((n) => (
              <option key={n.id} value={n.id}>
                {t(n.primary ? "redis.server.node_primary" : "redis.server.node_replica", { addr: n.addr })}
              </option>
            ))}
          </NativeSelect>
        ) : null}
        <span className="flex-1" />
        <Button size="xs" variant="outline" onClick={refresh} disabled={fetching}>
          <RefreshCw />
          {t("redis.server.refresh")}
        </Button>
      </div>
      <div className="min-h-0 flex-1 space-y-4 overflow-auto p-2 text-xs">
        <InfoView query={info} />
        <section aria-labelledby={`${id}-clients`}>
          <h3 id={`${id}-clients`} className="mb-1 text-sm font-semibold">
            {t("redis.server.clients")}
          </h3>
          {clients.error ? <Failure error={clients.error} /> : null}
          {clients.data ? <ClientTable clients={clients.data} /> : clients.isPending ? <Loading /> : null}
        </section>
        <section aria-labelledby={`${id}-slowlog`}>
          <h3 id={`${id}-slowlog`} className="mb-1 text-sm font-semibold">
            {t("redis.server.slowlog")}
          </h3>
          <p className="mb-1 text-muted-foreground">{t("redis.server.slowlog_hint", { count: SLOWLOG_COUNT })}</p>
          {slowlog.error ? <Failure error={slowlog.error} /> : null}
          {slowlog.data ? <SlowlogTable entries={slowlog.data} /> : slowlog.isPending ? <Loading /> : null}
        </section>
      </div>
    </div>
  );
}

function Loading() {
  const { t } = useTranslation();
  return <p className="text-muted-foreground">{t("redis.server.loading")}</p>;
}

/** `INFO` sections, filtered by field name or value (case-insensitive); sections left empty are hidden. */
function InfoView({ query }: { query: { data?: InfoSection[]; error: unknown; isPending: boolean } }) {
  const { t } = useTranslation();
  const [filter, setFilter] = useState("");
  const sections = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const all = query.data ?? [];
    if (!q) return all;
    return all
      .map((s) => ({ ...s, entries: s.entries.filter(([k, v]) => k.toLowerCase().includes(q) || v.toLowerCase().includes(q)) }))
      .filter((s) => s.entries.length > 0);
  }, [query.data, filter]);

  return (
    <section aria-label={t("redis.server.info")}>
      <Input
        type="search"
        className="mb-2 h-7 max-w-xs text-xs"
        aria-label={t("redis.server.filter")}
        placeholder={t("redis.server.filter")}
        value={filter}
        onChange={(e) => setFilter(e.target.value)}
      />
      {query.error ? <Failure error={query.error} /> : null}
      {query.isPending && !query.error ? <Loading /> : null}
      {query.data && sections.length === 0 ? <p className="text-muted-foreground">{t("redis.server.no_match")}</p> : null}
      {sections.map((s) => (
        <InfoSectionView key={s.name} section={s} />
      ))}
    </section>
  );
}

function InfoSectionView({ section }: { section: InfoSection }) {
  const { t } = useTranslation();
  const id = useId();
  const [open, setOpen] = useState(true);
  return (
    <div className="mb-1">
      <button type="button" className="flex items-center gap-1 font-semibold" aria-expanded={open} aria-controls={id} onClick={() => setOpen((o) => !o)}>
        {open ? <ChevronDown className="size-4" aria-hidden /> : <ChevronRight className="size-4" aria-hidden />}
        {section.name}
      </button>
      {open ? (
        <table id={id} className="ml-5 font-mono">
          <thead className="sr-only">
            <tr>
              <th>{t("redis.server.field")}</th>
              <th>{t("redis.server.value")}</th>
            </tr>
          </thead>
          <tbody>
            {section.entries.map(([k, v]) => (
              <tr key={k}>
                <td className="pr-4 align-top text-muted-foreground">{k}</td>
                <td className="break-all">{v}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
    </div>
  );
}

/** `CLIENT LIST`: a column per field, in the order the fields first appear. */
function ClientTable({ clients }: { clients: ClientEntry[] }) {
  const { t } = useTranslation();
  const columns = useMemo(() => {
    const seen = new Set<string>();
    for (const c of clients) for (const [k] of c.fields) seen.add(k);
    return [...seen];
  }, [clients]);
  if (clients.length === 0) return <p className="text-muted-foreground">{t("redis.server.clients_empty")}</p>;
  return (
    <div className="overflow-auto">
      <table aria-label={t("redis.server.clients")} className="font-mono whitespace-nowrap">
        <thead>
          <tr>
            {columns.map((c) => (
              <th key={c} className="border-b px-2 text-left font-sans font-medium">
                {c}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {clients.map((c, i) => {
            const fields = new Map(c.fields);
            return (
              <tr key={i} className="border-b">
                {columns.map((col) => (
                  <td key={col} className="px-2">
                    {displayText(fields.get(col) ?? "")}
                  </td>
                ))}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The slow log, newest first: arguments shown by the text display rule. */
function SlowlogTable({ entries }: { entries: SlowlogEntry_Serialize[] }) {
  const { t, i18n } = useTranslation();
  if (entries.length === 0) return <p className="text-muted-foreground">{t("redis.server.slowlog_empty")}</p>;
  return (
    <div className="overflow-auto">
      <table aria-label={t("redis.server.slowlog")} className="whitespace-nowrap">
        <thead>
          <tr>
            {(["id", "time", "duration", "command", "client"] as const).map((c) => (
              <th key={c} className="border-b px-2 text-left font-medium">
                {t(`redis.server.${c}`)}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {entries.map((e) => (
            <tr key={e.id} className="border-b align-top">
              <td className="px-2 font-mono">{e.id}</td>
              <td className="px-2">{new Date(e.timestamp * 1000).toLocaleString(i18n.language)}</td>
              <td className="px-2 text-right">{t("redis.server.duration_us", { us: formatNumber(e.duration_us) })}</td>
              <td className="max-w-xl px-2 font-mono break-all whitespace-pre-wrap">{e.args.map(displayText).join(" ")}</td>
              <td className="px-2 font-mono">
                {[e.client, e.client_name].filter((s): s is string => !!s).map(displayText).join(" ")}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
