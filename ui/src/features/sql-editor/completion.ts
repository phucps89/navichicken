import type { SQLNamespace } from "@codemirror/lang-sql";
import { useQuery } from "@tanstack/react-query";
import { commands, type CompletionTable_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** How long a database's completion schema is used before it is read again. */
export const COMPLETION_TTL_MS = 5 * 60 * 1000;

/** Cache key of a database's completion schema: `connId:db`. */
export function completionKey(connId: string, db: string) {
  return ["completion_schema", `${connId}:${db}`] as const;
}

/** Which connection and database a cached completion schema belongs to (quick open reads it). */
export interface CompletionMeta extends Record<string, unknown> {
  connId: string;
  db: string;
}

/**
 * The namespace `@codemirror/lang-sql` completes from: `table → columns`, and
 * for schemas `schema → table → columns`. Tables in a schema are also
 * offered unqualified (Postgres lists the tables on the search path); a
 * schema keeps its name when a table has the same one.
 */
export function buildSchemaMap(tables: CompletionTable_Serialize[]): Record<string, SQLNamespace> {
  const map: Record<string, SQLNamespace> = {};
  const schemas = new Set<string>();
  for (const t of tables) {
    if (t.schema === null) continue;
    schemas.add(t.schema);
    const inner = (map[t.schema] ??= {}) as Record<string, SQLNamespace>;
    inner[t.name] = t.columns;
  }
  for (const t of tables) {
    if (schemas.has(t.name) || t.name in map) continue;
    map[t.name] = t.columns;
  }
  return map;
}

/**
 * The tables and columns of `db` for autocompletion, cached per
 * `connId:db` for [`COMPLETION_TTL_MS`]. `enabled` is false while the
 * connection is not open.
 */
export function useCompletionSchema(connId: string | null, db: string | null, enabled: boolean) {
  return useQuery({
    queryKey: completionKey(connId ?? "", db ?? ""),
    queryFn: () => call(commands.completionSchema(connId!, db!, null)),
    enabled: enabled && connId !== null && !!db,
    staleTime: COMPLETION_TTL_MS,
    meta: { connId: connId ?? "", db: db ?? "" } satisfies CompletionMeta,
  });
}
