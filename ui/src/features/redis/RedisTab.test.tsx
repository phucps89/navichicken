import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { Tab } from "@/app/tabsStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, IpcBytes, KeyEntry, KvOp_Serialize, KvOverview, ScanRequest_Serialize, ValuePage_Serialize, ValueRequest_Serialize } from "@/ipc/bindings";
import { useSessions } from "@/features/connections/sessionStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { renderWithProviders } from "@/test/render";
import { RedisTab } from "./RedisTab";

const t = i18n.getFixedT("en");

const cache: ConnectionView_Serialize = {
  config: {
    id: "r1",
    name: "cache",
    kind: "Redis",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "cache", port: 6379 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

/** b"\xff" alone: not UTF-8, shown as "\xff" in quotes. */
const binaryKey: IpcBytes = { t: "base64", v: "/w==" };
/** The 4 characters `\xff`, shown as they are. */
const lookalikeKey: IpcBytes = { t: "utf8", v: "\\xff" };
const keys: KeyEntry[] = [
  { key: binaryKey, key_type: { t: "string" } },
  { key: lookalikeKey, key_type: { t: "hash" } },
  { key: { t: "utf8", v: "user:1" }, key_type: { t: "list" } },
];

let overview: KvOverview;
let scans: ScanRequest_Serialize[];
let infoCalls: { db: number; key: IpcBytes }[];
let ops: { db: number; op: KvOp_Serialize }[];
let reads: { db: number; key: IpcBytes; req: ValueRequest_Serialize }[];
let consoles: { opened: { connId: string; db: number }[]; closed: string[] };
let serverReads: string[];

/** A small value of each key's type. */
function valuePage(req: ValueRequest_Serialize): ValuePage_Serialize {
  switch (req.t) {
    case "string":
      return { t: "string", v: { value: { bytes: { t: "utf8", v: "hello" }, len: 5 } } };
    case "hash":
      return { t: "hash", v: { entries: [[{ bytes: { t: "utf8", v: "name" }, len: 4 }, { bytes: { t: "utf8", v: "ann" }, len: 3 }]], cursor: null } };
    case "list":
      return { t: "list", v: { start: 0, items: [{ bytes: { t: "utf8", v: "first" }, len: 5 }], total: 1 } };
    default:
      throw { code: "test.unexpected_read", params: {}, detail: req.t };
  }
}

beforeAll(() => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600);
});

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useGatedDialogs.setState({ queue: [] });
  useSessions.getState().reset();
  useSessions.getState().opened({ conn_id: "r1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] });
  overview = { mode: "standalone", nodes: [{ id: "n1", addr: "cache:6379", primary: true }], databases: [{ index: 0, keys: 3 }], separator: ":" };
  scans = [];
  infoCalls = [];
  ops = [];
  reads = [];
  consoles = { opened: [], closed: [] };
  serverReads = [];
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_connections":
        return [cache];
      case "redis_overview":
        return overview;
      case "redis_scan":
        scans.push(a.req as ScanRequest_Serialize);
        return { keys, cursor: null };
      case "redis_key_info": {
        infoCalls.push({ db: a.db as number, key: a.key as IpcBytes });
        const entry = keys.find((k) => JSON.stringify(k.key) === JSON.stringify(a.key));
        return { key: a.key, key_type: entry?.key_type ?? { t: "string" }, ttl_ms: null, length: 1, encoding: "raw", memory_bytes: 64 };
      }
      case "redis_read_value":
        reads.push({ db: a.db as number, key: a.key as IpcBytes, req: a.req as ValueRequest_Serialize });
        return valuePage(a.req as ValueRequest_Serialize);
      case "redis_apply":
        ops.push({ db: a.db as number, op: a.op as KvOp_Serialize });
        return { kind: "done", value: { t: "int", v: 1 } };
      case "search_history":
        return [];
      case "redis_open_console":
        consoles.opened.push({ connId: a.connId as string, db: a.db as number });
        return `console${consoles.opened.length}`;
      case "redis_close_console":
        consoles.closed.push(a.sessionId as string);
        return null;
      case "redis_server_info":
      case "redis_client_list":
      case "redis_slowlog":
        serverReads.push(cmd);
        return [];
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

function setup(redisDb = 0) {
  const tab: Tab = { id: "t1", kind: "redis", title: `db${redisDb}`, connId: "r1", redisDb };
  return renderWithProviders(
    <>
      <RedisTab tab={tab} />
      <GatedCallHost />
    </>,
  );
}

const tree = () => screen.getByRole("tree", { name: t("redis.keys.tree") });
const row = (name: string) => within(tree()).getByRole("treeitem", { name });

describe("RedisTab keys view", () => {
  it("selects, deletes, renames and creates keys by their bytes", async () => {
    const user = userEvent.setup();
    setup();
    // Scanning waits for the overview (it says whether this is a cluster, which fixes the database).
    expect(screen.getByRole("button", { name: t("redis.keys.scan") })).toBeDisabled();
    expect(await screen.findByText(t("redis.keys.total", { total: 3 }))).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("redis.keys.scan") }));
    expect(await within(tree()).findByRole("treeitem", { name: '"\\xff"' })).toBeInTheDocument();
    expect(screen.getByText(t("redis.key.select_hint"))).toBeInTheDocument();

    // The non-UTF-8 key and its UTF-8 look-alike each reach key_info with their own bytes.
    await user.click(row('"\\xff"'));
    expect(await screen.findByRole("heading", { name: '"\\xff"' })).toBeInTheDocument();
    await waitFor(() => expect(infoCalls).toEqual([{ db: 0, key: binaryKey }]));
    expect(row('"\\xff"')).toHaveAttribute("aria-selected", "true");
    await user.click(row("\\xff"));
    expect(await screen.findByRole("heading", { name: "\\xff" })).toBeInTheDocument();
    await waitFor(() => expect(infoCalls.at(-1)).toEqual({ db: 0, key: lookalikeKey }));

    // Deleting the look-alike deletes those bytes and drops only it from the list.
    await user.click(screen.getByRole("button", { name: t("redis.key.delete") }));
    await waitFor(() => expect(ops).toHaveLength(1));
    expect(ops[0]).toEqual({ db: 0, op: { t: "delete", v: { keys: [lookalikeKey] } } });
    await waitFor(() => expect(within(tree()).queryByRole("treeitem", { name: "\\xff" })).toBeNull());
    expect(row('"\\xff"')).toBeInTheDocument();
    expect(screen.getByText(t("redis.key.select_hint"))).toBeInTheDocument();
    expect(screen.getByText(t("redis.keys.loaded_of", { loaded: 2, total: 3 }))).toBeInTheDocument();

    // Renaming the binary key: the list shows the new name, still selected.
    await user.click(row('"\\xff"'));
    await user.click(await screen.findByRole("button", { name: t("redis.key.rename") }));
    const dialog = await screen.findByRole("dialog", { name: t("redis.key.rename_title") });
    const name = within(dialog).getByRole("textbox", { name: t("redis.key.rename_to") });
    await user.clear(name);
    await user.type(name, "\\xffz");
    await user.click(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") }));
    await waitFor(() => expect(ops).toHaveLength(2));
    const renamed: IpcBytes = { t: "base64", v: btoa("\xffz") };
    expect(ops[1]!.op).toEqual({ t: "rename", v: { key: binaryKey, new_key: renamed } });
    expect(await within(tree()).findByRole("treeitem", { name: '"\\xffz"' })).toHaveAttribute("aria-selected", "true");
    expect(within(tree()).queryByRole("treeitem", { name: '"\\xff"' })).toBeNull();
    await waitFor(() => expect(infoCalls.at(-1)).toEqual({ db: 0, key: renamed }));

    // A new key joins the list and is selected; no scan is sent for it.
    await user.click(screen.getByRole("button", { name: t("redis.keys.new_key") }));
    const create = await screen.findByRole("dialog", { name: t("redis.new_key.title") });
    await user.type(within(create).getByRole("textbox", { name: t("redis.new_key.name") }), "fresh");
    await user.type(within(create).getByRole("textbox", { name: t("redis.new_key.value") }), "v");
    await user.click(within(create).getByRole("button", { name: t("redis.new_key.create") }));
    expect(await within(tree()).findByRole("treeitem", { name: "fresh" })).toHaveAttribute("aria-selected", "true");
    expect(ops[2]!.op).toMatchObject({ t: "create", v: { key: { t: "utf8", v: "fresh" } } });
    expect(scans).toHaveLength(1);

    // Another sub-tab and back: the list and selection are still there, nothing is scanned again.
    await user.click(screen.getByRole("tab", { name: t("redis.tab.console") }));
    await user.click(screen.getByRole("tab", { name: t("redis.tab.keys") }));
    expect(row("fresh")).toHaveAttribute("aria-selected", "true");
    expect(scans).toHaveLength(1);
  });

  it("RedisTab_selecting_key_shows_its_viewer", async () => {
    const user = userEvent.setup();
    setup();
    await screen.findByText(t("redis.keys.total", { total: 3 }));
    await user.click(screen.getByRole("button", { name: t("redis.keys.scan") }));

    // A string: its value in the string viewer, read by the key's own bytes.
    await user.click(await within(tree()).findByRole("treeitem", { name: '"\\xff"' }));
    const value = await screen.findByRole("region", { name: t("redis.value.section") });
    expect(await within(value).findByRole("textbox", { name: t("redis.value.value") })).toHaveValue("hello");
    expect(reads[0]).toEqual({ db: 0, key: binaryKey, req: { t: "string", v: { full: false } } });

    // A hash, then a list: each gets its own viewer.
    await user.click(row("\\xff"));
    expect(await screen.findByRole("table", { name: t("redis.value.hash.table") })).toHaveTextContent("ann");
    expect(screen.queryByRole("textbox", { name: t("redis.value.value") })).toBeNull();
    expect(reads.at(-1)).toMatchObject({ key: lookalikeKey, req: { t: "hash" } });
    await user.click(row(t("redis.keys.folder", { name: "user", keys: 1 })));
    await user.click(await within(tree()).findByRole("treeitem", { name: "1" }));
    expect(await screen.findByRole("table", { name: t("redis.value.list.table") })).toHaveTextContent("first");
    expect(screen.queryByRole("table", { name: t("redis.value.hash.table") })).toBeNull();
  });

  it("a cluster always uses database 0 and shows the overview's total", async () => {
    overview = {
      mode: "cluster",
      nodes: [
        { id: "a", addr: "n1:7000", primary: true },
        { id: "b", addr: "n2:7001", primary: true },
      ],
      databases: [{ index: 0, keys: 99 }],
      separator: ":",
    };
    const user = userEvent.setup();
    setup(4);
    // Wait for the overview, so the database is known before scanning.
    expect(await screen.findByText(t("redis.keys.total", { total: 99 }))).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("redis.keys.scan") }));
    await waitFor(() => expect(scans).toHaveLength(1));
    expect(scans[0]!.db).toBe(0);
    expect(await screen.findByText(t("redis.keys.loaded_of", { loaded: 3, total: 99 }))).toBeInTheDocument();
    await user.click(row("\\xff"));
    await waitFor(() => expect(infoCalls).toEqual([{ db: 0, key: lookalikeKey }]));
  });
});

describe("RedisTab console and server views", () => {
  it("opens the console when first shown, keeps it across sub-tabs and closes it with the tab", async () => {
    overview = { ...overview, databases: [{ index: 2, keys: 3 }] };
    const user = userEvent.setup();
    const { unmount } = setup(2);
    await screen.findByText(t("redis.keys.total", { total: 3 }));
    // Nothing is opened or read before the sub-tab is shown.
    expect(consoles.opened).toEqual([]);
    expect(serverReads).toEqual([]);

    await user.click(screen.getByRole("tab", { name: t("redis.tab.console") }));
    await waitFor(() => expect(consoles.opened).toEqual([{ connId: "r1", db: 2 }]));
    expect(screen.getByRole("textbox", { name: t("redis.console.input") })).toHaveAccessibleDescription(t("redis.console.prompt", { db: 2 }));

    await user.click(screen.getByRole("tab", { name: t("redis.tab.server") }));
    await waitFor(() => expect(new Set(serverReads)).toEqual(new Set(["redis_server_info", "redis_client_list", "redis_slowlog"])));
    await user.click(screen.getByRole("tab", { name: t("redis.tab.keys") }));
    await user.click(screen.getByRole("tab", { name: t("redis.tab.console") }));
    expect(consoles.opened).toHaveLength(1);
    expect(consoles.closed).toEqual([]);

    unmount();
    expect(consoles.closed).toEqual(["console1"]);
  });
});
