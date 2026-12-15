import { mockIPC } from "@tauri-apps/api/mocks";
import { useSessions } from "@/features/connections/sessionStore";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, DocPage_Serialize, DocResultView_Serialize, DocRow_Serialize, DocTarget, IpcValue } from "@/ipc/bindings";

/** Shared fixtures of the Mongo collection tab tests. */
export const t = i18n.getFixedT("en");

export const target: DocTarget = { database: "shop", collection: "orders" };

export function mongoConnection(environment: "Dev" | "Prod" = "Dev"): ConnectionView_Serialize {
  return {
    config: {
      id: "m1",
      name: "docs",
      kind: "Mongo",
      group_id: null,
      environment,
      read_only: false,
      endpoint: { Tcp: { host: "docs", port: 27017 } },
      auth: { username: null, method: "Password" },
      default_database: null,
      tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
      ssh: null,
      timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
      options: {},
    },
    secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
  };
}

export const OID1 = '{"$oid":"65a1b2c3d4e5f60718293a01"}';
export const OID2 = '{"$oid":"65a1b2c3d4e5f60718293a02"}';
export const OID3 = '{"$oid":"65a1b2c3d4e5f60718293a03"}';

const missing: IpcValue = { t: "other", v: { type_name: "missing", text: "" } };
const oid = (hex: string): IpcValue => ({ t: "other", v: { type_name: "objectId", text: hex } });

export const COLUMNS = ["_id", "name", "qty", "tags", "meta", "a.b", "$k", "big"];

/** Small, inline. */
export const DOC1 = `{"_id":${OID1},"name":"Ana","qty":{"$numberInt":"5"},"tags":["a","b"],"meta":{"x":null},"a.b":{"$numberInt":"1"},"$k":"v"}`;
/** `name` is null; most fields missing. */
export const DOC2 = `{"_id":${OID2},"name":null,"big":{"$numberLong":"9007199254740993"}}`;
/** Too large to come inline (`ejson: null`): its text is loaded with `mongo_document_text`. */
export const DOC3_TEXT = ['{', '  _id: ObjectId("65a1b2c3d4e5f60718293a03"),', '  name: "Big",', '  "a.b": "x"', "}"].join("\n");

export function rows(): DocRow_Serialize[] {
  return [
    {
      id: OID1,
      cells: [oid("65a1b2c3d4e5f60718293a01"), { t: "text", v: "Ana" }, { t: "int", v: 5 }, { t: "json", v: '["a","b"]' }, { t: "json", v: '{"x":null}' }, { t: "int", v: 1 }, { t: "text", v: "v" }, missing],
      ejson: DOC1,
      len: DOC1.length,
    },
    {
      id: OID2,
      cells: [oid("65a1b2c3d4e5f60718293a02"), { t: "null" }, missing, missing, missing, missing, missing, { t: "big_int", v: "9007199254740993" }],
      ejson: DOC2,
      len: DOC2.length,
    },
    {
      id: OID3,
      cells: [oid("65a1b2c3d4e5f60718293a03"), { t: "text", v: "Big" }, missing, missing, missing, { t: "text", v: "x" }, missing, missing],
      ejson: null,
      len: 200_000,
    },
  ];
}

export function page(overrides: Partial<DocPage_Serialize> = {}): DocPage_Serialize {
  return { columns: COLUMNS, rows: rows(), has_more: false, ...overrides };
}

export function resultView(resultId: string, overrides: Partial<DocResultView_Serialize> = {}): DocResultView_Serialize {
  const p = overrides.page ?? page();
  return { result_id: resultId, page: p, total_buffered: p.rows.length, truncated: false, elapsed_ms: 3, read_only_reason: null, ...overrides };
}

export type Calls = {
  finds: { req: Record<string, unknown>; opId: string; origin: string }[];
  released: string[];
  texts: { resultId: string; index: number }[];
  checks: { text: string; what: string }[];
  writes: { op: Record<string, unknown>; confirmToken: string | null }[];
  /** The collection of each `mongo_write`, in the order of `writes`. */
  writeTargets: unknown[];
  cancels: string[];
  counts: { filter: string }[];
  exports: { resultId: string; format: string; path: string }[];
  saves: unknown[];
  aggregates: { req: Record<string, unknown>; opId: string; confirmToken: string | null }[];
  explains: { target: Record<string, unknown>; verbosity: string }[];
  fetches: { resultId: string; offset: number; limit: number }[];
  indexLists: Record<string, unknown>[];
};

export interface MockOptions {
  connection?: ConnectionView_Serialize;
  /** Answers each `mongo_find` (n counts from 0). Default: result `r<n+1>` with the three documents. */
  find?: (n: number, req: Record<string, unknown>) => unknown;
  documentText?: (index: number) => unknown;
  check?: (text: string, what: string) => unknown;
  write?: (n: number, op: Record<string, unknown>, token: string | null) => unknown;
  count?: () => unknown;
  save?: () => unknown;
  /** Answers each `mongo_aggregate` (n counts from 0). Default: done, result `a<n+1>`, reshaped. */
  aggregate?: (n: number, req: Record<string, unknown>, token: string | null) => unknown;
  explain?: () => unknown;
  /** Answers `mongo_fetch_docs`. Default: the three documents, nothing after. */
  fetchDocs?: (offset: number) => unknown;
  indexes?: () => unknown;
  databases?: () => unknown;
  collections?: (db: string) => unknown;
}

/** Mocks the commands of the collection tab (connection `m1` open); returns the calls as they arrive. */
export function mockMongo(opts: MockOptions = {}): Calls {
  useGatedDialogs.setState({ queue: [] });
  useSessions.getState().reset();
  useSessions.getState().opened({ conn_id: "m1", server: { product: "MongoDB", version: "7.0" }, via_tunnel: false, warnings: [] });
  const calls: Calls = {
    finds: [],
    released: [],
    texts: [],
    checks: [],
    writes: [],
    writeTargets: [],
    cancels: [],
    counts: [],
    exports: [],
    saves: [],
    aggregates: [],
    explains: [],
    fetches: [],
    indexLists: [],
  };
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [opts.connection ?? mongoConnection()];
      case "mongo_find": {
        const n = calls.finds.length;
        calls.finds.push({ req: a.req as Record<string, unknown>, opId: a.opId as string, origin: a.origin as string });
        return opts.find ? opts.find(n, a.req as Record<string, unknown>) : resultView(`r${n + 1}`);
      }
      case "release_result":
        calls.released.push(a.resultId as string);
        return null;
      case "mongo_document_text":
        calls.texts.push({ resultId: a.resultId as string, index: a.index as number });
        return opts.documentText ? opts.documentText(a.index as number) : DOC3_TEXT;
      case "mongo_check_json":
        calls.checks.push({ text: a.text as string, what: a.what as string });
        return opts.check ? opts.check(a.text as string, a.what as string) : null;
      case "mongo_write": {
        const n = calls.writes.length;
        calls.writes.push({ op: a.op as Record<string, unknown>, confirmToken: (a.confirmToken as string | null) ?? null });
        calls.writeTargets.push(a.target);
        return opts.write
          ? opts.write(n, a.op as Record<string, unknown>, (a.confirmToken as string | null) ?? null)
          : { kind: "done", value: { result: { t: "updated", v: { matched: 1, modified: 1 } }, warnings: [] } };
      }
      case "mongo_cancel":
        calls.cancels.push(a.opId as string);
        return null;
      case "mongo_count":
        calls.counts.push({ filter: a.filter as string });
        return opts.count ? opts.count() : 42;
      case "mongo_export":
        calls.exports.push({ resultId: a.resultId as string, format: a.format as string, path: a.path as string });
        return { rows: 3, warnings: [] };
      case "mongo_aggregate": {
        const n = calls.aggregates.length;
        const token = (a.confirmToken as string | null) ?? null;
        calls.aggregates.push({ req: a.req as Record<string, unknown>, opId: a.opId as string, confirmToken: token });
        return opts.aggregate
          ? opts.aggregate(n, a.req as Record<string, unknown>, token)
          : { kind: "done", value: resultView(`a${n + 1}`, { read_only_reason: "mongo.result_reshaped" }) };
      }
      case "mongo_explain":
        calls.explains.push({ target: a.target as Record<string, unknown>, verbosity: a.verbosity as string });
        return opts.explain ? opts.explain() : '{"queryPlanner": {"winningPlan": {"stage": "COLLSCAN"}}}';
      case "mongo_fetch_docs":
        calls.fetches.push({ resultId: a.resultId as string, offset: a.offset as number, limit: a.limit as number });
        return opts.fetchDocs ? opts.fetchDocs(a.offset as number) : page();
      case "mongo_list_indexes":
        calls.indexLists.push(a.target as Record<string, unknown>);
        return opts.indexes ? opts.indexes() : [];
      case "mongo_list_databases":
        return opts.databases ? opts.databases() : ["shop"];
      case "mongo_list_collections":
        return opts.collections ? opts.collections(a.db as string) : [{ name: "orders", kind: "collection" }];
      case "plugin:dialog|save":
        calls.saves.push(a);
        return opts.save ? opts.save() : "/home/me/orders.json";
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
  return calls;
}

/** A `{ code, params, detail }` error as a command throws it. */
export const ipcError = (code: string, params: Record<string, string> = {}) => ({ code, params, detail: null });
