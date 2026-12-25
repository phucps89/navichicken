import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, GatedOutcome_Serialize, IpcBytes, KeyEntry, KeyInfo_Serialize, KvOp_Serialize, KvReply } from "@/ipc/bindings";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { renderWithProviders } from "@/test/render";
import { KeyHeader } from "./KeyHeader";

const t = i18n.getFixedT("en");

function connection(environment: "Dev" | "Prod" = "Dev"): ConnectionView_Serialize {
  return {
    config: {
      id: "r1",
      name: "cache",
      kind: "Redis",
      group_id: null,
      environment,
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
}

/** b"\xff\xfe:\x00k": not UTF-8. */
const binaryKey: IpcBytes = { t: "base64", v: btoa("\xff\xfe:\x00k") };
/** The 4 characters `\xff`: valid UTF-8 that reads like an escape. */
const lookalikeKey: IpcBytes = { t: "utf8", v: "\\xff" };

type Apply = { connId: string; db: number; op: KvOp_Serialize; confirmToken: string | null };
let infoCalls: { connId: string; db: number; key: IpcBytes }[];
let applies: Apply[];
let info: KeyInfo_Serialize | null;
let answer: (a: Apply) => GatedOutcome_Serialize<KvReply>;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useGatedDialogs.setState({ queue: [] });
  infoCalls = [];
  applies = [];
  info = null;
  answer = () => ({ kind: "done", value: { t: "int", v: 1 } });
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "redis_key_info": {
        const a = args as (typeof infoCalls)[number];
        infoCalls.push(a);
        return info && { ...info, key: a.key };
      }
      case "redis_apply": {
        const a = args as Apply;
        applies.push(a);
        return answer(a);
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

function setup(key: IpcBytes, env: "Dev" | "Prod" = "Dev") {
  const entry: KeyEntry = { key, key_type: { t: "hash" } };
  const onRenamed = vi.fn();
  const onDeleted = vi.fn();
  renderWithProviders(
    <>
      <KeyHeader connection={connection(env)} db={3} entry={entry} onRenamed={onRenamed} onDeleted={onDeleted} />
      <GatedCallHost />
    </>,
  );
  return { onRenamed, onDeleted };
}

const button = (name: string) => screen.getByRole("button", { name: t(name) });

describe("KeyHeader", () => {
  it("KeyHeader_ttl_rename_delete_call_apply", async () => {
    const user = userEvent.setup();
    info = { key: binaryKey, key_type: { t: "hash" }, ttl_ms: null, length: 12, encoding: "listpack", memory_bytes: 2048 };
    const { onRenamed, onDeleted } = setup(binaryKey);

    // The header names the key as redis-cli would and shows what key_info read for its exact bytes.
    expect(screen.getByRole("heading", { name: '"\\xff\\xfe:\\x00k"' })).toBeInTheDocument();
    expect(await screen.findByText("listpack")).toBeInTheDocument();
    expect(infoCalls).toEqual([{ connId: "r1", db: 3, key: binaryKey }]);
    expect(screen.getByText(t("redis.type.hash"))).toBeInTheDocument();
    expect(screen.getByText("12")).toBeInTheDocument();
    expect(screen.getByText(t("redis.key.bytes", { count: 2048 }))).toBeInTheDocument();
    expect(screen.getByText(t("redis.key.no_ttl"))).toBeInTheDocument();
    expect(button("redis.key.remove_ttl")).toBeDisabled();

    // Set TTL: seconds become Expire in milliseconds, on the original bytes; the info is read again.
    const ttl = screen.getByRole("textbox", { name: t("redis.key.ttl_input") });
    await user.type(ttl, "1.5");
    await user.click(button("redis.key.set_ttl"));
    expect(screen.getByText(t("redis.key.ttl_invalid"))).toBeInTheDocument();
    expect(applies).toEqual([]);
    info = { ...info, ttl_ms: 59_500 };
    await user.clear(ttl);
    await user.type(ttl, "60");
    await user.click(button("redis.key.set_ttl"));
    await waitFor(() => expect(applies).toHaveLength(1));
    expect(applies[0]).toEqual({ connId: "r1", db: 3, op: { t: "expire", v: { key: binaryKey, ttl_ms: 60_000 } }, confirmToken: null });
    expect(await screen.findByText(t("redis.key.ttl_seconds", { count: 60 }))).toBeInTheDocument();
    expect(infoCalls).toHaveLength(2);

    // Remove TTL: Persist.
    info = { ...info, ttl_ms: null };
    await user.click(button("redis.key.remove_ttl"));
    await waitFor(() => expect(applies).toHaveLength(2));
    expect(applies[1]!.op).toEqual({ t: "persist", v: { key: binaryKey } });
    expect(await screen.findByText(t("redis.key.no_ttl"))).toBeInTheDocument();

    // Rename: the dialog starts with the escaped name; the source is the original bytes.
    await user.click(button("redis.key.rename"));
    let dialog = await screen.findByRole("dialog", { name: t("redis.key.rename_title") });
    const name = within(dialog).getByRole("textbox", { name: t("redis.key.rename_to") });
    expect(name).toHaveValue("\\xff\\xfe:\\x00k");
    expect(within(dialog).getByRole("combobox", { name: t("redis.bytes.mode") })).toHaveValue("escaped");
    // A malformed escape is refused inline; nothing is sent.
    await user.clear(name);
    await user.type(name, "C:\\dir");
    expect(within(dialog).getByText(t("redis.bytes.error.bad_escape", { position: 3 }))).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") })).toBeDisabled();
    // The new name already exists: the error says so and the dialog stays.
    await user.clear(name);
    await user.type(name, "taken\\x00");
    answer = () => {
      throw { code: "redis.key_exists", params: {}, detail: null };
    };
    await user.click(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t("errors.redis.key_exists"));
    expect(applies[2]!.op).toEqual({ t: "rename", v: { key: binaryKey, new_key: { t: "utf8", v: "taken\u0000" } } });
    expect(onRenamed).not.toHaveBeenCalled();
    // Text mode: backslashes are plain characters.
    answer = () => ({ kind: "done", value: { t: "int", v: 1 } });
    await user.selectOptions(within(dialog).getByRole("combobox", { name: t("redis.bytes.mode") }), "text");
    await user.clear(name);
    await user.type(name, "new\\xff");
    await user.click(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") }));
    await waitFor(() => expect(onRenamed).toHaveBeenCalledWith({ t: "utf8", v: "new\\xff" }));
    expect(applies[3]!.op).toEqual({ t: "rename", v: { key: binaryKey, new_key: { t: "utf8", v: "new\\xff" } } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Delete goes through the gate: the confirmation, then the same op with the token.
    answer = (a) =>
      a.confirmToken === null
        ? {
            kind: "needs_confirmation",
            token: "tok-1",
            items: [{ statement_index: 0, sql_preview: 'UNLINK "\\xff\\xfe:\\x00k"', reason: { kind: "dangerous", reason: { t: "delete_keys", v: { count: 1 } } }, type_name: null, ddl: null }],
          }
        : { kind: "done", value: { t: "int", v: 1 } };
    await user.click(button("redis.key.delete"));
    dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(onDeleted).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(onDeleted).toHaveBeenCalledTimes(1));
    expect(applies.slice(4)).toEqual([
      { connId: "r1", db: 3, op: { t: "delete", v: { keys: [binaryKey] } }, confirmToken: null },
      { connId: "r1", db: 3, op: { t: "delete", v: { keys: [binaryKey] } }, confirmToken: "tok-1" },
    ]);
  });

  it("acts on a UTF-8 key that reads like an escape by its own bytes", async () => {
    const user = userEvent.setup();
    info = { key: lookalikeKey, key_type: { t: "string" }, ttl_ms: 5_000, length: 3, encoding: null, memory_bytes: null };
    const { onDeleted, onRenamed } = setup(lookalikeKey);
    expect(screen.getByRole("heading", { name: "\\xff" })).toBeInTheDocument();
    expect(await screen.findByText(t("redis.key.ttl_seconds", { count: 5 }))).toBeInTheDocument();
    expect(infoCalls[0]!.key).toEqual({ t: "utf8", v: "\\xff" });

    await user.click(button("redis.key.remove_ttl"));
    await waitFor(() => expect(applies).toHaveLength(1));
    expect(applies[0]!.op).toEqual({ t: "persist", v: { key: { t: "utf8", v: "\\xff" } } });

    // The rename dialog starts in text mode with the text as is.
    await user.click(button("redis.key.rename"));
    const dialog = await screen.findByRole("dialog", { name: t("redis.key.rename_title") });
    expect(within(dialog).getByRole("textbox", { name: t("redis.key.rename_to") })).toHaveValue("\\xff");
    expect(within(dialog).getByRole("combobox", { name: t("redis.bytes.mode") })).toHaveValue("text");
    // Same name: nothing to send.
    await user.click(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(applies).toHaveLength(1);
    expect(onRenamed).not.toHaveBeenCalled();

    await user.click(button("redis.key.delete"));
    await waitFor(() => expect(onDeleted).toHaveBeenCalled());
    expect(applies[1]!.op).toEqual({ t: "delete", v: { keys: [{ t: "utf8", v: "\\xff" }] } });
  });

  it("a read-only connection blocks the delete and says why", async () => {
    const user = userEvent.setup();
    info = { key: lookalikeKey, key_type: { t: "string" }, ttl_ms: null, length: 3, encoding: null, memory_bytes: null };
    answer = () => ({ kind: "blocked", code: "safety.read_only_blocked" });
    const { onDeleted } = setup(lookalikeKey, "Prod");
    await screen.findByText(t("redis.key.no_ttl"));
    await user.click(button("redis.key.delete"));
    const dialog = await screen.findByRole("alertdialog", { name: t("safety.blocked.title") });
    expect(dialog).toHaveTextContent(t("errors.safety.read_only_blocked"));
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("renames a key containing a newline in escaped mode without losing it", async () => {
    const user = userEvent.setup();
    const key: IpcBytes = { t: "utf8", v: "line1\nline2" };
    info = { key, key_type: { t: "string" }, ttl_ms: null, length: 1, encoding: null, memory_bytes: null };
    const { onRenamed } = setup(key);
    expect(screen.getByRole("heading", { name: '"line1\\nline2"' })).toBeInTheDocument();
    await screen.findByText(t("redis.key.no_ttl"));
    await user.click(button("redis.key.rename"));
    const dialog = await screen.findByRole("dialog", { name: t("redis.key.rename_title") });
    const name = within(dialog).getByRole("textbox", { name: t("redis.key.rename_to") });
    expect(within(dialog).getByRole("combobox", { name: t("redis.bytes.mode") })).toHaveValue("escaped");
    expect(name).toHaveValue("line1\\nline2");
    // Append a suffix only: the newline is still there.
    await user.type(name, "-v2");
    await user.click(within(dialog).getByRole("button", { name: t("redis.key.rename_submit") }));
    await waitFor(() => expect(onRenamed).toHaveBeenCalledWith({ t: "utf8", v: "line1\nline2-v2" }));
    expect(applies.at(-1)!.op).toEqual({ t: "rename", v: { key, new_key: { t: "utf8", v: "line1\nline2-v2" } } });
  });

  it("says when the key no longer exists", async () => {
    info = null;
    setup(lookalikeKey);
    expect(await screen.findByText(t("redis.key.gone"))).toBeInTheDocument();
    expect(button("redis.key.refresh")).toBeEnabled();
    expect(button("redis.key.delete")).toBeDisabled();
  });
});
