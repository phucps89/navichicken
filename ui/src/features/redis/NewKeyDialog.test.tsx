import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, GatedOutcome_Serialize, KvOp_Serialize, KvReply, NewKeyValue } from "@/ipc/bindings";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { renderWithProviders } from "@/test/render";
import { NewKeyDialog } from "./NewKeyDialog";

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

type Apply = { connId: string; db: number; op: KvOp_Serialize; confirmToken: string | null };
let applies: Apply[];
let answer: (a: Apply) => GatedOutcome_Serialize<KvReply>;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useGatedDialogs.setState({ queue: [] });
  applies = [];
  answer = () => ({ kind: "done", value: { t: "simple", v: "OK" } });
  mockIPC((cmd, args) => {
    if (cmd !== "redis_apply") throw { code: "test.unknown_command", params: {}, detail: cmd };
    applies.push(args as Apply);
    return answer(args as Apply);
  });
});

function setup() {
  const onCreated = vi.fn();
  const onOpenChange = vi.fn();
  const view = renderWithProviders(
    <>
      <NewKeyDialog open connection={cache} db={1} onOpenChange={onOpenChange} onCreated={onCreated} />
      <GatedCallHost />
    </>,
  );
  return { onCreated, onOpenChange, view, dialog: () => screen.getByRole("dialog", { name: t("redis.new_key.title") }) };
}

const cell = (d: HTMLElement, column: string, row: number) =>
  within(d).getByRole("textbox", { name: t("redis.new_key.cell", { column: t(`redis.new_key.col.${column}`), row }) });

async function fillRows(user: UserEvent, d: HTMLElement, columns: string[], rows: string[][]) {
  for (const [r, row] of rows.entries()) {
    if (r > 0) await user.click(within(d).getByRole("button", { name: t("redis.new_key.add_row") }));
    for (const [c, column] of columns.entries()) if (row[c]) await user.type(cell(d, column, r + 1), row[c]);
  }
}

const u = (v: string) => ({ t: "utf8", v }) as const;

describe("NewKeyDialog", () => {
  it("NewKeyDialog_builds_create_op_per_type", async () => {
    const cases: { type: string; fill: (user: UserEvent, d: HTMLElement) => Promise<void>; value: NewKeyValue }[] = [
      {
        type: "string",
        fill: (user, d) => user.type(within(d).getByRole("textbox", { name: t("redis.new_key.value") }), "hello"),
        value: { t: "string", v: u("hello") },
      },
      {
        type: "hash",
        fill: (user, d) => fillRows(user, d, ["field", "value"], [["f1", "v1"], ["f2", ""]]),
        value: { t: "hash", v: [[u("f1"), u("v1")], [u("f2"), u("")]] },
      },
      { type: "list", fill: (user, d) => fillRows(user, d, ["element"], [["a"], ["b"]]), value: { t: "list", v: [u("a"), u("b")] } },
      { type: "set", fill: (user, d) => fillRows(user, d, ["member"], [["m"]]), value: { t: "set", v: [u("m")] } },
      {
        type: "zset",
        fill: (user, d) => fillRows(user, d, ["member", "score"], [["alice", "1.5"], ["bob", "-inf"]]),
        value: { t: "zset", v: [[u("alice"), "1.5"], [u("bob"), "-inf"]] },
      },
      {
        type: "stream",
        fill: (user, d) => fillRows(user, d, ["field", "value"], [["temp", "21"]]),
        value: { t: "stream", v: [[u("temp"), u("21")]] },
      },
    ];
    for (const c of cases) {
      applies = [];
      const user = userEvent.setup();
      const { onCreated, dialog, view } = setup();
      await user.type(within(dialog()).getByRole("textbox", { name: t("redis.new_key.name") }), `k:${c.type}`);
      await user.selectOptions(within(dialog()).getByRole("combobox", { name: t("redis.new_key.type") }), c.type);
      await c.fill(user, dialog());
      await user.click(within(dialog()).getByRole("button", { name: t("redis.new_key.create") }));
      await waitFor(() => expect(onCreated).toHaveBeenCalled());
      expect(applies).toEqual([
        { connId: "r1", db: 1, op: { t: "create", v: { key: u(`k:${c.type}`), value: c.value, ttl_ms: null } }, confirmToken: null },
      ]);
      expect(onCreated).toHaveBeenCalledWith({ key: u(`k:${c.type}`), key_type: { t: c.type } });
      view.unmount();
    }
  });

  it("takes escaped bytes and a TTL, and refuses what it cannot read", async () => {
    const user = userEvent.setup();
    const { onCreated, dialog } = setup();
    const d = dialog();
    await user.selectOptions(within(d).getByRole("combobox", { name: t("redis.bytes.mode") }), "escaped");
    const name = within(d).getByRole("textbox", { name: t("redis.new_key.name") });
    // A malformed escape shows inline at once.
    await user.type(name, "bad\\");
    expect(within(d).getByText(t("redis.bytes.error.trailing_backslash", { position: 4 }))).toBeInTheDocument();
    await user.clear(name);
    await user.type(name, "\\xff\\x00k\\\\");
    await user.type(within(d).getByRole("textbox", { name: t("redis.new_key.value") }), "\\x01\\q");
    const ttl = within(d).getByRole("textbox", { name: t("redis.new_key.ttl") });
    await user.type(ttl, "0");
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    expect(within(d).getByRole("alert")).toHaveTextContent(t("redis.key.ttl_invalid"));
    await user.clear(ttl);
    await user.type(ttl, "30");
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    expect(within(d).getByRole("alert")).toHaveTextContent(
      t("redis.new_key.value_error", { field: t("redis.new_key.value"), message: t("redis.bytes.error.bad_escape", { position: 5 }) }),
    );
    expect(applies).toEqual([]);
    const value = within(d).getByRole("textbox", { name: t("redis.new_key.value") });
    await user.clear(value);
    await user.type(value, "\\x01");

    // The key exists: the error is shown and the dialog stays open.
    answer = () => {
      throw { code: "redis.key_exists", params: {}, detail: null };
    };
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    expect(await within(d).findByRole("alert")).toHaveTextContent(t("errors.redis.key_exists"));
    const key = { t: "base64", v: btoa("\xff\x00k\\") };
    expect(applies).toEqual([
      { connId: "r1", db: 1, op: { t: "create", v: { key, value: { t: "string", v: u("\u0001") }, ttl_ms: 30_000 } }, confirmToken: null },
    ]);
    expect(onCreated).not.toHaveBeenCalled();
  });

  it("checks the zset scores and needs a key name", async () => {
    const user = userEvent.setup();
    const { dialog } = setup();
    const d = dialog();
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    expect(within(d).getByRole("alert")).toHaveTextContent(t("redis.new_key.key_required"));
    await user.type(within(d).getByRole("textbox", { name: t("redis.new_key.name") }), "z");
    await user.selectOptions(within(d).getByRole("combobox", { name: t("redis.new_key.type") }), "zset");
    await fillRows(user, d, ["member", "score"], [["a", "1"], ["b", "abc"]]);
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    expect(within(d).getByRole("alert")).toHaveTextContent(t("redis.new_key.score_invalid", { row: 2 }));
    // The last row cannot be removed; others can.
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.remove_row", { row: 2 }) }));
    expect(within(d).getByRole("button", { name: t("redis.new_key.remove_row", { row: 1 }) })).toBeDisabled();
    await user.click(within(d).getByRole("button", { name: t("redis.new_key.create") }));
    await waitFor(() => expect(applies).toHaveLength(1));
    expect(applies[0]!.op).toMatchObject({ t: "create", v: { value: { t: "zset", v: [[u("a"), "1"]] } } });
  });
});
