import { type QueryClient, useQueryClient } from "@tanstack/react-query";
import { useEffect, useMemo, useState } from "react";
import { useSessions } from "@/features/connections/sessionStore";
import { type CompletionMeta, completionQuery } from "@/features/sql-editor/completion";
import type { CompletionTable_Serialize, ObjectRef_Serialize } from "@/ipc/bindings";
import { fold } from "@/lib/fold";
import { databasesQuery } from "./queries";

/** What the explorer filter found in one database of an open connection. */
export interface DatabaseHit {
  db: string;
  /** The database's own name matches. */
  nameMatches: boolean;
  /** Matching schemas (kind `Schema`) and objects, sorted by name. */
  objects: ObjectRef_Serialize[];
}

/** What the explorer filter found in an open connection. */
export interface ConnectionHits {
  databases: DatabaseHit[];
  /** It has more user databases than [`MAX_DATABASES`]: only the first ones' tables were read. */
  capped: boolean;
}

/** Databases whose tables are never read for the filter (their names still match). */
const SYSTEM_DATABASES = new Set(["information_schema", "performance_schema", "mysql", "sys", "template0", "template1"]);
/** At most this many databases of a connection get their tables read for the filter. */
export const MAX_DATABASES = 20;
/** Objects are searched from this many characters on (connections and groups from one). */
export const MIN_OBJECT_NEEDLE = 2;
/** Cache changes are searched again at most this often. */
export const RESCAN_THROTTLE_MS = 150;
/** Query keys whose data the search reads. */
const SEARCHED_KEYS = new Set(["explorer", "completion_schema"]);

/** The databases whose tables the filter reads. */
function userDatabases(databases: string[]): string[] {
  return databases.filter((db) => !SYSTEM_DATABASES.has(db.toLowerCase()));
}

/** Folded names of a cached list, computed once per list (cache data is replaced, never mutated). */
const foldedCache = new WeakMap<readonly unknown[], string[]>();
function foldedNames<T>(list: readonly T[], name: (item: T) => string): string[] {
  let folded = foldedCache.get(list);
  if (!folded) {
    folded = list.map((item) => fold(name(item)));
    foldedCache.set(list, folded);
  }
  return folded;
}
/** The items of `list` whose (folded) name contains `needle`. */
function matching<T>(list: readonly T[], name: (item: T) => string, needle: string): T[] {
  const folded = foldedNames(list, name);
  return list.filter((_, i) => folded[i]?.includes(needle));
}
const ownName = (s: string) => s;
const objectName = (o: { name: string }) => o.name;

/** Tables and views share a name space: one entry per name, whichever source had it first. */
function objectKey(connId: string, o: ObjectRef_Serialize): string {
  const kind = o.kind === "Table" || o.kind === "View" ? "relation" : o.kind;
  return [connId, o.database, o.schema ?? "", o.parent ?? "", kind, o.name, o.signature ?? ""].join("\u0000");
}

/**
 * Matches `needle` (folded, non-empty) against what is cached for the open
 * connections: database lists, schema lists, object lists the tree loaded,
 * and the tables of completion schemas. Never reads anything itself.
 */
export function searchCache(client: QueryClient, open: ReadonlySet<string>, needle: string): Map<string, ConnectionHits> {
  const byConn = new Map<string, Map<string, DatabaseHit>>();
  const capped = new Set<string>();
  const seen = new Set<string>();
  const hitFor = (connId: string, db: string) => {
    const dbs = byConn.get(connId) ?? new Map<string, DatabaseHit>();
    byConn.set(connId, dbs);
    const hit = dbs.get(db) ?? { db, nameMatches: false, objects: [] };
    dbs.set(db, hit);
    return hit;
  };
  const addObject = (connId: string, obj: ObjectRef_Serialize) => {
    const key = objectKey(connId, obj);
    if (seen.has(key)) return;
    seen.add(key);
    hitFor(connId, obj.database).objects.push(obj);
  };

  const cache = client.getQueryCache();
  for (const q of cache.findAll({ queryKey: ["explorer"] })) {
    const [, connId, level, db] = q.queryKey as [string, string, string, string | undefined];
    const data = q.state.data;
    if (!open.has(connId) || !Array.isArray(data)) continue;
    if (level === "databases") {
      const names = data as string[];
      if (userDatabases(names).length > MAX_DATABASES) capped.add(connId);
      for (const name of matching(names, ownName, needle)) hitFor(connId, name).nameMatches = true;
    } else if (level === "schemas" && db !== undefined) {
      for (const schema of matching(data as string[], ownName, needle)) {
        addObject(connId, { kind: "Schema", database: db, schema, name: schema, parent: null, signature: null });
      }
    } else if (level === "objects") {
      for (const obj of matching(data as ObjectRef_Serialize[], objectName, needle)) addObject(connId, obj);
    }
  }
  for (const q of cache.findAll({ queryKey: ["completion_schema"] })) {
    const meta = q.meta as CompletionMeta | undefined;
    const data = q.state.data;
    if (!meta || !open.has(meta.connId) || !Array.isArray(data)) continue;
    for (const t of matching(data as CompletionTable_Serialize[], objectName, needle)) {
      addObject(meta.connId, { kind: "Table", database: meta.db, schema: t.schema, name: t.name, parent: null, signature: null });
    }
  }

  const out = new Map<string, ConnectionHits>();
  for (const [connId, dbs] of byConn) {
    const databases = [...dbs.values()].sort((a, b) => a.db.localeCompare(b.db));
    for (const h of databases) h.objects.sort((a, b) => a.name.localeCompare(b.name));
    out.set(connId, { databases, capped: capped.has(connId) });
  }
  return out;
}

/** Reads (or takes from the cache) a connection's databases and their completion schemas. */
async function loadForSearch(client: QueryClient, connId: string): Promise<void> {
  const databases = await client.fetchQuery(databasesQuery(connId));
  const user = userDatabases(databases).slice(0, MAX_DATABASES);
  await Promise.all(user.map((db) => client.prefetchQuery(completionQuery(connId, db))));
}

/**
 * The explorer filter's matches in open connections, by connection id
 * (`needle` folded; objects are searched from [`MIN_OBJECT_NEEDLE`]
 * characters). While it is set, each open connection's databases and their
 * completion schemas are read once (then taken from the cache: no reads per
 * keystroke), so tables are found without expanding the tree. Finished
 * reads are searched again at most every [`RESCAN_THROTTLE_MS`].
 */
export function useExplorerSearch(needle: string): Map<string, ConnectionHits> {
  const client = useQueryClient();
  const open = useSessions((s) => s.open);
  const active = needle.length >= MIN_OBJECT_NEEDLE;
  const openIds = Object.keys(open).sort().join("\u0000");
  // Bumped when a query finishes, so new cache data is searched.
  const [cacheVersion, setCacheVersion] = useState(0);

  useEffect(() => {
    if (!active) return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const unsubscribe = client.getQueryCache().subscribe((event) => {
      if (event.type !== "updated" || event.action.type !== "success") return;
      if (!SEARCHED_KEYS.has(String(event.query.queryKey[0])) || timer !== null) return;
      timer = setTimeout(() => {
        timer = null;
        setCacheVersion((v) => v + 1);
      }, RESCAN_THROTTLE_MS);
    });
    return () => {
      unsubscribe();
      if (timer !== null) clearTimeout(timer);
    };
  }, [client, active]);

  useEffect(() => {
    if (!active) return;
    for (const connId of openIds.split("\u0000").filter(Boolean)) {
      // A failure (connection lost, no rights) just leaves those objects out.
      loadForSearch(client, connId).catch(() => undefined);
    }
  }, [client, active, openIds]);

  return useMemo(
    () => (active ? searchCache(client, new Set(Object.keys(open)), needle) : new Map<string, ConnectionHits>()),
    // cacheVersion: the cache changed (it is read, not passed).
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [client, open, needle, active, cacheVersion],
  );
}
