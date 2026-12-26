import { mockIPC } from "@tauri-apps/api/mocks";
import { EditorView } from "@codemirror/view";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { tabsWithUnsavedWork } from "@/app/tabGuards";
import { TabsHost } from "@/app/TabsHost";
import { useSessions } from "@/features/connections/sessionStore";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { flushTabs, restoreTabs } from "@/features/sql-editor/autosave";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, ObjectEdit_Serialize, ObjectRef_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ObjectEditorTab } from "./ObjectEditorTab";
import { type ObjectEditState, parseObjectEdit, serializeObjectEdit } from "./objectEditState";

const t = i18n.getFixedT("en");

const connection: ConnectionView_Serialize = {
  config: {
    id: "c1",
    name: "shop",
    kind: "MySql",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: "shop",
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

const proc: ObjectRef_Serialize = { kind: "Procedure", database: "shop", schema: null, name: "p", parent: null, signature: null };
const editing: ObjectEditState = {
  mode: "edit",
  edit: { original: proc, kind: "Procedure", database: "shop", schema: null, text: "CREATE PROCEDURE p() SELECT 2", original_fingerprint: "f1" },
};
const creating: ObjectEditState = {
  mode: "new",
  edit: { ...editing.edit, original: null, original_fingerprint: null },
};

const preview = {
  statements: [{ sql: "DROP PROCEDURE p", impact: "instant", data_loss: false, explain_key: "mysql_routine_recreate", params: { name: "p" } }],
  recreates: true,
  probe: "p__nc_probe_1a2b3c4d",
  definer_check: "app@%",
  identity: proc,
};

const report = (over: Record<string, unknown> = {}) => ({
  kind: "done",
  value: { executed: 1, total: 1, failure: null, warnings: [], applied: [], ...over },
});
const failure = (code: string, params: Record<string, string>) => ({
  statement_index: 1,
  error: { code, params, detail: "server says no" },
  retry_with_lock: false,
  original_ddl: "CREATE PROCEDURE p() SELECT 1",
});

let calls: { cmd: string; args: Record<string, unknown> }[];
let outcomes: unknown[];
let previewError: unknown;
let sourceError: unknown;
let sourceText: string;

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  outcomes = [];
  previewError = null;
  sourceError = null;
  sourceText = "CREATE PROCEDURE p() SELECT 3";
  useGatedDialogs.setState({ queue: [] });
  useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_connections":
        return [connection];
      case "list_profiles":
        return { active: "p1", profiles: [], os_keychain_available: true };
      case "preview_object_ddl":
        if (previewError) throw previewError;
        return preview;
      case "apply_object_ddl":
        return outcomes.shift() ?? report();
      case "object_edit_source":
        if (sourceError) throw sourceError;
        return { text: sourceText, fingerprint: "f2" };
    }
    return null;
  });
});

function Host() {
  const tab = useTabs((s) => s.tabs[0]);
  return (
    <>
      {tab ? <ObjectEditorTab tab={tab} active /> : null}
      <GatedCallHost />
    </>
  );
}

async function open(state: ObjectEditState, extra = {}) {
  useTabs.setState({ tabs: [{ id: "t1", kind: "object_edit", title: "o", connId: "c1", objectEdit: state, ...extra }], activeId: "t1" });
  renderWithProviders(<Host />);
  await screen.findByText(t("env.dev"));
  return userEvent.setup();
}

const tab = () => useTabs.getState().tabs[0]!;
const sent = (cmd: string) => calls.filter((c) => c.cmd === cmd);
const applyButton = () => screen.getByRole("button", { name: t("object_editor.apply") });
const editor = () => EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)!;

async function apply(user: ReturnType<typeof userEvent.setup>) {
  await user.click(applyButton());
  const dialog = await screen.findByRole("dialog", { name: t("object_editor.preview_title") });
  await user.click(within(dialog).getByRole("button", { name: t("object_editor.apply") }));
}

describe("ObjectEditorTab", () => {
  it("keeps the typed text in the tab", async () => {
    await open(editing);
    expect(editor().state.doc.toString()).toBe(editing.edit.text);
    act(() => editor().dispatch({ changes: { from: 0, insert: "-- x\n" } }));
    expect(tab().objectEdit!.edit.text).toBe(`-- x\n${editing.edit.text}`);
  });

  it("ObjectEditorTab_apply_previews_then_gated_apply", async () => {
    outcomes = [
      { kind: "needs_confirmation", token: "tok", items: [{ statement_index: 0, preview: "DROP PROCEDURE p", reason: { kind: "prod_write" }, type_name: null }] },
      report(),
    ];
    const user = await open(editing);
    await user.click(applyButton());
    const dialog = await screen.findByRole("dialog", { name: t("object_editor.preview_title") });
    expect(within(dialog).getByText("DROP PROCEDURE p")).toBeInTheDocument();
    expect(within(dialog).getByText(t("object_editor.recreates_warning"))).toBeInTheDocument();
    expect(within(dialog).getByText(t("object_editor.probe_note", { object: preview.probe }))).toBeInTheDocument();
    expect(within(dialog).getByText(t("object_editor.definer_check", { definer: "app@%" }))).toBeInTheDocument();
    expect(sent("apply_object_ddl")).toHaveLength(0);
    await user.click(within(dialog).getByRole("button", { name: t("object_editor.apply") }));
    const confirm = await screen.findByRole("alertdialog");
    await user.click(within(confirm).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(tab().objectEdit!.edit.original_fingerprint).toBe("f2"));
    expect(sent("apply_object_ddl").map((c) => c.args.confirmToken)).toEqual([null, "tok"]);
    expect(sent("apply_object_ddl")[1]!.args.edit).toEqual(sent("preview_object_ddl")[0]!.args.edit);
    expect(sent("object_edit_source")[0]!.args.object).toEqual(proc);
    expect(tab().objectEdit!.edit.text).toBe("CREATE PROCEDURE p() SELECT 3");
  });

  it("ObjectEditorTab_recreate_failure_shows_original_ddl", async () => {
    outcomes = [report({ executed: 1, total: 2, failure: failure("ddl.recreate_failed", { object: "shop.p", statement: "2", restored: "false" }) })];
    const user = await open(editing);
    await apply(user);
    const dialog = await screen.findByRole("dialog", { name: t("object_editor.recreate_failed") });
    expect(within(dialog).getByText("CREATE PROCEDURE p() SELECT 1")).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: t("object_editor.copy") })).toBeInTheDocument();
    // The text in the tab is the user's: nothing is reloaded over it.
    expect(sent("object_edit_source")).toHaveLength(0);
    await user.click(within(dialog).getByRole("button", { name: t("object_editor.open_in_editor") }));
    expect(useTabs.getState().tabs[1]).toMatchObject({ kind: "sql", content: "CREATE PROCEDURE p() SELECT 1", database: "shop" });
    // Still reachable after the dialog closed.
    await user.click(screen.getByRole("button", { name: t("object_editor.show_original") }));
    expect(await screen.findByRole("dialog", { name: t("object_editor.recreate_failed") })).toBeInTheDocument();
  });

  it("says a restored original is back without asking to restore it", async () => {
    outcomes = [report({ total: 2, failure: failure("ddl.recreate_failed", { object: "shop.p", statement: "2", restored: "true", reason: "restored" }) })];
    const user = await open(editing);
    await apply(user);
    expect(await screen.findByRole("alert")).toHaveTextContent("is back as it was");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("ObjectEditorTab_new_switches_to_edit_after_create", async () => {
    const user = await open(creating);
    await apply(user);
    await waitFor(() => expect(tab().objectEdit!.mode).toBe("edit"));
    expect(tab().objectEdit!.edit).toMatchObject({ original: proc, original_fingerprint: "f2" } satisfies Partial<ObjectEdit_Serialize>);
    expect(tab().title).toBe(t("object_editor.tab_title", { name: "p" }));
  });

  it("stays a new object when the server does not have it where expected", async () => {
    outcomes = [report({ warnings: [{ code: "ddl.object_not_where_expected", params: { object: "shop.p" }, detail: null }] })];
    const user = await open(creating);
    await apply(user);
    expect(await screen.findByText(/The tab stays a new object/)).toBeInTheDocument();
    expect(tab().objectEdit!.mode).toBe("new");
    expect(sent("object_edit_source")).toHaveLength(0);
  });

  it("reloads an object changed on the server only after asking", async () => {
    previewError = { code: "ddl.object_changed_on_server", params: { object: "shop.p" }, detail: null };
    const user = await open(editing);
    await user.click(applyButton());
    await user.click(await screen.findByRole("button", { name: t("object_editor.reload") }));
    const dialog = await screen.findByRole("dialog", { name: t("object_editor.reload_title") });
    expect(sent("object_edit_source")).toHaveLength(0);
    await user.click(within(dialog).getByRole("button", { name: t("object_editor.reload") }));
    await waitFor(() => expect(tab().objectEdit!.edit.original_fingerprint).toBe("f2"));
    expect(editor().state.doc.toString()).toBe("CREATE PROCEDURE p() SELECT 3");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("applies nothing more until an applied object was read again", async () => {
    sourceError = { code: "db.object_not_found", params: { name: "p" }, detail: null };
    const user = await open(editing);
    await apply(user);
    expect(await screen.findByText(t("object_editor.not_reloaded"))).toBeInTheDocument();
    expect(applyButton()).toBeDisabled();
    sourceError = null;
    await user.click(screen.getByRole("button", { name: t("object_editor.reload") }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: t("object_editor.reload") }));
    await waitFor(() => expect(applyButton()).toBeEnabled());
    expect(tab().objectEdit!.edit.original_fingerprint).toBe("f2");
  });

  const unrestored = () =>
    report({ total: 2, failure: failure("ddl.recreate_failed", { object: "shop.p", statement: "2", restored: "false" }) });
  const original = "CREATE PROCEDURE p() SELECT 1";

  it("keeps the unrestored original across a restart, until it is dismissed", async () => {
    outcomes = [unrestored()];
    const user = await open(editing);
    useTabs.setState({ profileId: "p1" });
    await apply(user);
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: t("common.close") }));
    await flushTabs();
    const stored = sent("save_tabs").at(-1)!.args.tabs as Parameters<typeof restoreTabs>[1];
    act(() => useTabs.getState().restore(null, []));
    act(() => restoreTabs("p1", stored));
    expect(tab().objectEdit!.recovery).toEqual({ ddl: original, object: "shop.p" });
    expect(await screen.findByText(t("object_editor.recovery_banner", { object: "shop.p" }))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("object_editor.copy") })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("object_editor.open_in_editor") }));
    expect(useTabs.getState().tabs.at(-1)).toMatchObject({ kind: "sql", content: original });
    await user.click(screen.getByRole("button", { name: t("object_editor.dismiss") }));
    const dialog = await screen.findByRole("dialog", { name: t("object_editor.dismiss_title") });
    expect(tab().objectEdit!.recovery).not.toBeNull();
    await user.click(within(dialog).getByRole("button", { name: t("object_editor.dismiss_confirm") }));
    expect(tab().objectEdit!.recovery).toBeNull();
    expect(screen.queryByText(t("object_editor.recovery_banner", { object: "shop.p" }))).not.toBeInTheDocument();
  });

  it("asks before closing a tab that holds an unrestored original", async () => {
    const state = { ...editing, recovery: { ddl: original, object: "shop.p" } };
    useTabs.setState({ tabs: [{ id: "t1", kind: "object_edit", title: "o", connId: "c1", objectEdit: state }], activeId: "t1" });
    renderWithProviders(<TabsHost />);
    const user = userEvent.setup();
    expect(tabsWithUnsavedWork([{ ...tab(), objectEdit: { ...state, edit: { ...state.edit, text: "" } } }], {})).toHaveLength(1);
    await user.click(await screen.findByRole("button", { name: t("tabs.close", { title: "o" }) }));
    const dialog = await screen.findByRole("dialog", { name: t("tabs.close_recovery.title") });
    // Asking again (the close shortcut) does not close it either.
    act(() => useTabs.getState().close("t1"));
    expect(useTabs.getState().tabs).toHaveLength(1);
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    expect(useTabs.getState().tabs).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: t("tabs.close", { title: "o" }) }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: t("tabs.close_recovery.confirm") }));
    expect(useTabs.getState().tabs).toHaveLength(0);
  });

  it("reopens the editor with the original when it was closed during the apply, saved at once", async () => {
    let answer!: (outcome: unknown) => void;
    outcomes = [new Promise((resolve) => (answer = resolve))];
    const user = await open(editing);
    useTabs.setState({ profileId: "p1" });
    await apply(user);
    act(() => useTabs.getState().close("t1"));
    await act(async () => answer(unrestored()));
    await waitFor(() => expect(tab()?.objectEdit?.recovery).toEqual({ ddl: original, object: "shop.p" }));
    await flushTabs();
    expect(JSON.stringify(sent("save_tabs").at(-1)!.args.tabs)).toContain("recovery");
    act(() => useTabs.getState().close(tab().id));
    expect(useTabs.getState().tabs).toHaveLength(1);
    expect(useTabs.getState().closing).toBe(tab().id);
  });

  it("shows the original after a restart in the middle of a recreate, until a reload finds it unchanged", async () => {
    outcomes = [new Promise(() => {})];
    const user = await open({ ...editing, loaded: original });
    useTabs.setState({ profileId: "p1" });
    await apply(user);
    await waitFor(() => expect(sent("apply_object_ddl")).toHaveLength(1));
    // Stored before the call was sent; closing asks while it runs.
    const stored = sent("save_tabs").at(-1)!.args.tabs as Parameters<typeof restoreTabs>[1];
    expect(calls.findIndex((c) => c.cmd === "save_tabs")).toBeLessThan(calls.findIndex((c) => c.cmd === "apply_object_ddl"));
    act(() => useTabs.getState().close("t1"));
    expect(useTabs.getState().closing).toBe("t1");
    act(() => useTabs.getState().restore(null, []));
    act(() => restoreTabs("p1", stored));
    expect(tab().objectEdit!.recovery).toEqual({ ddl: original, object: "shop.p" });
    const banner = t("object_editor.recovery_banner", { object: "shop.p" });
    const reload = async () => {
      await user.click(screen.getByRole("button", { name: t("object_editor.reload") }));
      await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: t("object_editor.reload") }));
    };
    expect(await screen.findByText(banner)).toBeInTheDocument();
    await reload();
    await waitFor(() => expect(tab().objectEdit!.edit.original_fingerprint).toBe("f2"));
    expect(screen.getByText(banner)).toBeInTheDocument();
    sourceText = original;
    await reload();
    await waitFor(() => expect(screen.queryByText(banner)).not.toBeInTheDocument());
  });

  it("clears the apply marker when the call returns", async () => {
    outcomes = [{ kind: "blocked", code: "safety.read_only_blocked" }];
    const user = await open({ ...editing, loaded: original });
    await apply(user);
    expect(await screen.findByRole("alertdialog")).toHaveTextContent(t("errors.safety.read_only_blocked"));
    expect(tab().objectEdit!.applying).toBe(false);
    expect(tab().objectEdit!.recovery).toBeUndefined();
  });

  it("rereads the fingerprint after a partly applied edit, keeping the text", async () => {
    outcomes = [report({ executed: 2, total: 3, failure: { ...failure("db.server_error", {}), original_ddl: null } })];
    const user = await open(editing);
    await apply(user);
    await waitFor(() => expect(tab().objectEdit!.edit.original_fingerprint).toBe("f2"));
    expect(tab().objectEdit!.edit.text).toBe(editing.edit.text);
    expect(tab().objectEdit!.loaded).toBe(sourceText);
    expect(screen.getByRole("alert")).toHaveTextContent("server says no");
  });

  it("does not apply over an original that is not restored or dismissed", async () => {
    await open({ ...editing, recovery: { ddl: original, object: "shop.p" } });
    expect(applyButton()).toBeDisabled();
    expect(screen.getByText(t("object_editor.apply_blocked_recovery"))).toBeInTheDocument();
  });

  it("keeps the first original when a second recreate is interrupted", () => {
    const first = { ddl: original, object: "shop.p" };
    const read = (loaded: string) =>
      parseObjectEdit(serializeObjectEdit({ ...editing, recovery: first, loaded, applying: true }))!.recovery!;
    expect(read("CREATE PROCEDURE p() SELECT 9")).toEqual({ ...first, ddl: `${original};\n\nCREATE PROCEDURE p() SELECT 9` });
    expect(read(original)).toEqual(first);
  });

  const trailing = (executed: number) =>
    report({ executed, total: 2, failure: { ...failure("db.server_error", {}), original_ddl: null } });

  it("edits the created object when only a trailing statement failed, keeping the text", async () => {
    outcomes = [trailing(1)];
    const user = await open(creating);
    await apply(user);
    await waitFor(() => expect(tab().objectEdit!.mode).toBe("edit"));
    expect(tab().objectEdit!.edit).toMatchObject({ original: proc, original_fingerprint: "f2", text: creating.edit.text });
    expect(screen.getByRole("alert")).toHaveTextContent("server says no");
    expect(screen.getByText(t("object_editor.partially_applied", { executed: 1, total: 2 }))).toBeInTheDocument();
    expect(applyButton()).toBeEnabled();
  });

  it("stays a new object when the CREATE itself failed", async () => {
    outcomes = [trailing(0)];
    const user = await open(creating);
    await apply(user);
    expect(await screen.findByRole("alert")).toHaveTextContent("server says no");
    expect(tab().objectEdit!.mode).toBe("new");
    expect(sent("object_edit_source")).toHaveLength(0);
  });

  it("shows a dropped object with a Close action and applies nothing", async () => {
    const user = await open(editing, { designStale: "dropped" });
    expect(screen.getByText(t("object_editor.stale_dropped"))).toBeInTheDocument();
    expect(applyButton()).toBeDisabled();
    await user.click(screen.getByRole("button", { name: t("common.close") }));
    expect(useTabs.getState().tabs).toHaveLength(0);
  });
});
