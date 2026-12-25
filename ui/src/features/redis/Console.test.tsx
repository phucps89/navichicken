import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import { useHistory } from "@/features/history/queries";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, ConsoleReply_Serialize, GatedOutcome_Serialize, HistoryEntry_Serialize, KvReply } from "@/ipc/bindings";
import { errorText } from "@/ipc/client";
import { renderWithProviders } from "@/test/render";
import { Console } from "./Console";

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

function historyEntry(sql: string, language: "sql" | "redis"): HistoryEntry_Serialize {
  return { id: null, connection_id: "r1", database: "0", sql, executed_at: "2026-12-01T00:00:00Z", duration_ms: 1, ok: true, rows: null, language };
}

type Run = { sessionId: string; line: string; confirmToken: string | null };
let runs: Run[];
let opens: { connId: string; db: number }[];
let closes: string[];
let stops: string[];
let history: Record<string, HistoryEntry_Serialize[]>;
/** What `redis_console_run` answers (may stay pending until a stop). */
let answer: (run: Run) => GatedOutcome_Serialize<ConsoleReply_Serialize> | Promise<GatedOutcome_Serialize<ConsoleReply_Serialize>>;
let onStop: () => void;

function done(reply: KvReply, extra: Partial<ConsoleReply_Serialize> = {}): GatedOutcome_Serialize<ConsoleReply_Serialize> {
  return { kind: "done", value: { reply, db: 0, in_multi: false, elapsed_ms: 3, warnings: [], ...extra } };
}

const bulk = (v: string): KvReply => ({ t: "bulk", v: { bytes: { t: "utf8", v }, len: new TextEncoder().encode(v).length } });

beforeEach(async () => {
  // The console runs only on an open connection.
  useSessions.getState().reset();
  useSessions.getState().opened({ conn_id: "r1", server: { product: "Redis", version: "7.2" }, via_tunnel: false, warnings: [] });
  await i18n.changeLanguage("en");
  useGatedDialogs.setState({ queue: [] });
  runs = [];
  opens = [];
  closes = [];
  stops = [];
  history = { redis: [historyEntry("GET from-redis-history", "redis")], sql: [historyEntry("SELECT 1", "sql")] };
  answer = () => done({ t: "simple", v: "OK" });
  onStop = () => undefined;
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "search_history":
        return history[a.language as string] ?? [];
      case "redis_open_console":
        opens.push({ connId: a.connId as string, db: a.db as number });
        return `s${opens.length}`;
      case "redis_close_console":
        closes.push(a.sessionId as string);
        return null;
      case "redis_console_stop":
        stops.push(a.sessionId as string);
        onStop();
        return null;
      case "redis_console_run": {
        const run = { sessionId: a.sessionId as string, line: a.line as string, confirmToken: a.confirmToken as string | null };
        runs.push(run);
        return answer(run);
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

function setup(env: "Dev" | "Prod" = "Dev", db = 0) {
  return renderWithProviders(
    <>
      <Console connection={connection(env)} db={db} />
      <GatedCallHost />
    </>,
  );
}

const input = () => screen.getByRole("textbox", { name: t("redis.console.input") });
const lastTree = () => screen.getAllByRole("tree").at(-1)!;
/** The text of each transcript entry, oldest first (an entry starts with its echoed prompt and line). */
const entryTexts = () => Array.from(screen.getByRole("log").querySelectorAll(":scope > ol > li")).map((li) => li.textContent ?? "");

async function runLine(user: ReturnType<typeof userEvent.setup>, line: string) {
  await user.type(input(), line);
  await user.keyboard("{Enter}");
}

describe("Console", () => {
  it("Console_runs_line_and_renders_reply_tree", async () => {
    answer = () =>
      done({
        t: "array",
        v: [
          bulk("a"),
          { t: "bulk", v: { bytes: { t: "base64", v: btoa("\xff") }, len: 1 } },
          { t: "int", v: 3 },
          { t: "nil" },
          { t: "array", v: [bulk('"quoted')] },
          { t: "map", v: [[bulk("field"), bulk("line\nbreak")]] },
          { t: "omitted", v: { count: 5 } },
        ],
      });
    const user = userEvent.setup();
    const { unmount } = setup();
    // Opened once, in the tab's database, when the console is shown.
    await waitFor(() => expect(opens).toEqual([{ connId: "r1", db: 0 }]));
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 0 }));

    await runLine(user, "LRANGE k 0 -1");
    await waitFor(() => expect(runs).toEqual([{ sessionId: "s1", line: "LRANGE k 0 -1", confirmToken: null }]));
    const tree = await waitFor(lastTree);
    // Bytes follow the display rule: not UTF-8, a leading quote or a hidden character → escaped in quotes.
    for (const name of [
      // 6 elements, then 5 the backend left out.
      t("redis.reply.array", { count: 11 }),
      "1) a",
      '2) "\\xff"',
      `3) ${t("redis.reply.int", { v: 3 })}`,
      `4) ${t("redis.reply.nil")}`,
      `5) ${t("redis.reply.array", { count: 1 })}`,
      '1) "\\"quoted"',
      `6) ${t("redis.reply.map", { count: 1 })}`,
      '1) field => "line\\nbreak"',
      t("redis.reply.omitted", { count: 5 }),
    ]) {
      expect(within(tree).getByRole("treeitem", { name })).toBeInTheDocument();
    }
    // The line is cleared once it ran, and the entry shows the time it took.
    expect(input()).toHaveValue("");
    expect(screen.getByText(t("redis.console.elapsed", { ms: 3 }))).toBeInTheDocument();

    // Collapsing a container hides its children.
    const nested = within(tree).getByRole("treeitem", { name: `5) ${t("redis.reply.array", { count: 1 })}` });
    expect(nested).toHaveAttribute("aria-expanded", "true");
    await user.click(within(nested).getByText(t("redis.reply.array", { count: 1 })));
    expect(nested).toHaveAttribute("aria-expanded", "false");
    expect(within(tree).queryByRole("treeitem", { name: '1) "\\"quoted"' })).toBeNull();

    // Closing the tab closes the console.
    unmount();
    expect(closes).toEqual(["s1"]);
  });

  it("a huge reply starts collapsed and shows its children a page at a time", async () => {
    answer = () => done({ t: "array", v: Array.from({ length: 10_000 }, (_, i) => bulk(`v${i}`)) });
    const user = userEvent.setup();
    setup();
    await runLine(user, "LRANGE big 0 9999");
    const tree = await waitFor(lastTree);
    const root = within(tree).getByRole("treeitem", { name: t("redis.reply.array", { count: 10_000 }) });
    expect(root).toHaveAttribute("aria-expanded", "false");
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(1);

    await user.click(within(root).getByText(t("redis.reply.array", { count: 10_000 })));
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(101);
    expect(within(tree).getByRole("treeitem", { name: "100) v99" })).toBeInTheDocument();
    await user.click(within(tree).getByRole("button", { name: t("redis.reply.show_more", { left: 9_900 }) }));
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(201);
    // Enter on "Show more" shows more (the tree's keys leave it alone).
    within(tree).getByRole("button", { name: t("redis.reply.show_more", { left: 9_800 }) }).focus();
    await user.keyboard("{Enter}");
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(301);

    // Keys: Down to the first child, Left back to the parent, Left again closes it, Right opens it.
    root.focus();
    await user.keyboard("{ArrowDown}");
    expect(within(tree).getByRole("treeitem", { name: "1) v0" })).toHaveFocus();
    await user.keyboard("{ArrowLeft}");
    expect(root).toHaveFocus();
    await user.keyboard("{ArrowLeft}");
    expect(root).toHaveAttribute("aria-expanded", "false");
    await user.keyboard("{ArrowRight}");
    expect(root).toHaveAttribute("aria-expanded", "true");
  });

  it("Console_flushall_on_prod_requires_typing_connection_name", async () => {
    answer = (run) =>
      run.confirmToken === "tok"
        ? done({ t: "simple", v: "OK" })
        : {
            kind: "needs_confirmation",
            token: "tok",
            items: [{ statement_index: 0, sql_preview: "FLUSHALL", reason: { kind: "dangerous", reason: { t: "flush_all", v: { name: "cache" } } }, type_name: "cache", ddl: null }],
          };
    const user = userEvent.setup();
    setup("Prod");
    await runLine(user, "FLUSHALL");
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog).toHaveTextContent(t("safety.confirm.reason.flush_all", { name: "cache" }));
    const confirm = within(dialog).getByRole("button", { name: t("safety.confirm.confirm") });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByRole("textbox"), "cach");
    expect(confirm).toBeDisabled();
    expect(runs).toHaveLength(1);
    await user.type(within(dialog).getByRole("textbox"), "e");
    await user.click(confirm);
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(runs[1]).toEqual({ sessionId: "s1", line: "FLUSHALL", confirmToken: "tok" });
    expect(await within(lastTree()).findByRole("treeitem", { name: "OK" })).toBeInTheDocument();
  });

  it("cancelling the confirmation runs nothing", async () => {
    answer = () => ({
      kind: "needs_confirmation",
      token: "tok",
      items: [{ statement_index: 0, sql_preview: "FLUSHDB", reason: { kind: "dangerous", reason: { t: "flush_db", v: { db: 0 } } }, type_name: null, ddl: null }],
    });
    const user = userEvent.setup();
    setup();
    await runLine(user, "FLUSHDB");
    const dialog = await screen.findByRole("alertdialog");
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    expect(await screen.findByText(t("redis.console.not_run"))).toBeInTheDocument();
    expect(runs).toHaveLength(1);
  });

  it("Console_blocked_shows_read_only_message", async () => {
    answer = () => ({ kind: "blocked", code: "safety.read_only_blocked" });
    const user = userEvent.setup();
    setup();
    await runLine(user, "SET k v");
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog).toHaveTextContent(t("errors.safety.read_only_blocked"));
    expect(screen.getByText(t("redis.console.not_run"))).toBeInTheDocument();
    expect(runs).toHaveLength(1);
  });

  it("Console_stop_in_multi_then_next_run_shows_reopen_warning", async () => {
    // A small backend: MULTI opens a transaction, BLPOP waits until stopped, and
    // the line after a stop reports the transaction lost when one was open.
    let inMulti = false;
    let lostMulti = false;
    answer = (run) => {
      if (run.line === "MULTI") {
        inMulti = true;
        return done({ t: "simple", v: "OK" }, { in_multi: true });
      }
      if (run.line.startsWith("BLPOP")) {
        return new Promise((_, reject) => {
          onStop = () => {
            lostMulti = inMulti;
            inMulti = false;
            reject({ code: "session.connection_lost", params: {}, detail: null });
          };
        });
      }
      const warnings = lostMulti ? [{ code: "session.reopened_transaction_lost", params: {}, detail: null }] : [];
      lostMulti = false;
      return done(bulk("v"), { warnings });
    };
    const warning = errorText(t, { code: "session.reopened_transaction_lost", params: {}, detail: null });
    const user = userEvent.setup();
    setup();

    await runLine(user, "MULTI");
    await waitFor(() => expect(input()).toHaveAccessibleDescription(t("redis.console.prompt_multi", { db: 0 })));
    await runLine(user, "BLPOP q 0");
    // While a line runs: Stop is shown, and Enter runs nothing more.
    const stop = await screen.findByRole("button", { name: t("redis.console.stop") });
    await runLine(user, "PING");
    expect(runs).toHaveLength(2);
    await user.click(stop);
    expect(stops).toEqual(["s1"]);
    expect(await screen.findByText(errorText(t, { code: "session.connection_lost", params: {}, detail: null }))).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t("redis.console.stop") })).toBeNull();
    // The transaction is gone with the connection: the prompt leaves it.
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 0 }));

    await user.clear(input());
    await runLine(user, "GET k");
    await waitFor(() => expect(runs).toHaveLength(3));
    expect(await screen.findByText(warning)).toBeInTheDocument();
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 0 }));
    // The warning is shown above the reply.
    const entry = screen.getByText(warning).closest("li")!;
    const tree = within(entry).getByRole("tree");
    expect(screen.getByText(warning).compareDocumentPosition(tree) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // Stopped outside MULTI: the next reply carries no warning.
    await user.click(screen.getByRole("button", { name: t("redis.console.clear") }));
    await runLine(user, "BLPOP q 0");
    await user.click(await screen.findByRole("button", { name: t("redis.console.stop") }));
    await screen.findByText(errorText(t, { code: "session.connection_lost", params: {}, detail: null }));
    await runLine(user, "GET k");
    await waitFor(() => expect(runs).toHaveLength(5));
    await within(lastTree()).findByRole("treeitem", { name: "v" });
    expect(screen.queryByText(warning)).toBeNull();
    // Nothing was ever run again on its own.
    expect(runs.map((r) => r.line)).toEqual(["MULTI", "BLPOP q 0", "GET k", "BLPOP q 0", "GET k"]);
  });

  it("shows the reply's truncation warning and the prompt follows SELECT", async () => {
    answer = () =>
      done({ t: "array", v: [bulk("a"), { t: "omitted", v: { count: 9 } }] }, { db: 3, warnings: [{ code: "redis.reply_truncated", params: { limit_mb: "64" }, detail: null }] });
    const user = userEvent.setup();
    setup();
    await runLine(user, "SELECT 3");
    expect(await screen.findByText(errorText(t, { code: "redis.reply_truncated", params: { limit_mb: "64" }, detail: null }))).toBeInTheDocument();
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 3 }));
  });

  it("underlines the column of a parse error", async () => {
    answer = () => {
      throw { code: "redis.parse_error", params: { position: "4" }, detail: null };
    };
    const user = userEvent.setup();
    const { container } = setup();
    await runLine(user, 'GET "abc');
    expect(await screen.findByText(errorText(t, { code: "redis.parse_error", params: {}, detail: null }), { exact: false })).toBeInTheDocument();
    expect(screen.getByText(t("redis.console.at_column", { column: 5 }))).toBeInTheDocument();
    expect(container.querySelector("[data-parse-error]")).toHaveTextContent('"');
  });

  it("after the console is gone (disconnect), the error is shown and the next run opens a new one", async () => {
    answer = (run) => (run.sessionId === "s1" ? Promise.reject({ code: "session.not_found", params: { id: "s1" }, detail: null }) : done(bulk("back")));
    const user = userEvent.setup();
    setup();
    await waitFor(() => expect(opens).toHaveLength(1));
    await runLine(user, "GET k");
    expect(await screen.findByText(errorText(t, { code: "session.not_found", params: {}, detail: null }))).toBeInTheDocument();
    expect(screen.getByText(t("redis.console.reopened", { db: 0 }))).toBeInTheDocument();
    // Not re-run on its own.
    expect(runs).toHaveLength(1);
    await runLine(user, "GET k");
    await waitFor(() => expect(runs).toHaveLength(2));
    expect(opens).toHaveLength(2);
    expect(runs[1]!.sessionId).toBe("s2");
    expect(await within(lastTree()).findByRole("treeitem", { name: "back" })).toBeInTheDocument();
  });

  it("console gone after SELECT: the prompt goes back to the tab's database and the next line runs and echoes there", async () => {
    answer = (run) => {
      if (run.sessionId === "s2") return done({ t: "int", v: 1 }, { db: 2 });
      if (run.line === "SELECT 3") return done({ t: "simple", v: "OK" }, { db: 3 });
      return Promise.reject({ code: "session.not_found", params: { id: "s1" }, detail: null });
    };
    const user = userEvent.setup();
    setup("Dev", 2);
    await waitFor(() => expect(opens).toEqual([{ connId: "r1", db: 2 }]));
    await runLine(user, "SELECT 3");
    await waitFor(() => expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 3 })));

    await runLine(user, "DEL k");
    await screen.findByText(errorText(t, { code: "session.not_found", params: {}, detail: null }));
    // The user sees where the next line runs before typing it; nothing ran again.
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 2 }));
    expect(screen.getByText(t("redis.console.reopened", { db: 2 }))).toBeInTheDocument();
    expect(runs).toHaveLength(2);
    // The failed line is echoed with the prompt it was typed under.
    expect(entryTexts().at(-2)).toMatch(/^db3>DEL k/);

    await runLine(user, "DEL k");
    await waitFor(() => expect(runs).toHaveLength(3));
    expect(runs[2]).toEqual({ sessionId: "s2", line: "DEL k", confirmToken: null });
    expect(opens.at(-1)).toEqual({ connId: "r1", db: 2 });
    await within(lastTree()).findByRole("treeitem", { name: t("redis.reply.int", { v: 1 }) });
    expect(entryTexts().at(-1)).toMatch(/^db2>DEL k/);
  });

  it("console gone inside MULTI: the prompt leaves (TX) and the notice says the transaction was lost", async () => {
    answer = (run) => {
      if (run.line === "MULTI") return done({ t: "simple", v: "OK" }, { in_multi: true });
      return Promise.reject({ code: "session.not_found", params: { id: "s1" }, detail: null });
    };
    const user = userEvent.setup();
    setup();
    await runLine(user, "MULTI");
    await waitFor(() => expect(input()).toHaveAccessibleDescription(t("redis.console.prompt_multi", { db: 0 })));
    await runLine(user, "DEL k");
    await screen.findByText(errorText(t, { code: "session.not_found", params: {}, detail: null }));
    expect(input()).toHaveAccessibleDescription(t("redis.console.prompt", { db: 0 }));
    expect(screen.getByText(t("redis.console.reopened_tx_lost", { db: 0 }))).toBeInTheDocument();
    expect(screen.queryByText(t("redis.console.reopened", { db: 0 }))).toBeNull();
    expect(runs).toHaveLength(2);
  });

  it("Enter runs one line; Shift+Enter does nothing; a multi-line paste keeps the first line", async () => {
    const user = userEvent.setup();
    setup();
    await user.type(input(), "PING");
    await user.keyboard("{Shift>}{Enter}{/Shift}");
    expect(input()).toHaveValue("PING");
    expect(runs).toHaveLength(0);
    await user.clear(input());
    await user.click(input());
    await user.paste("SET a 1\nFLUSHALL");
    expect(input()).toHaveValue("SET a 1");
    expect(screen.getByText(t("redis.console.one_line_paste"))).toBeInTheDocument();
    // A blank line runs nothing.
    await user.clear(input());
    await runLine(user, "   ");
    expect(runs).toHaveLength(0);
  });

  it("recalls this session's lines, then the profile's Redis history (never the SQL one)", async () => {
    // A SQL history list is cached first in the same client: it must not be reused.
    function SqlHistory() {
      const h = useHistory("", "sql");
      return <ul aria-label="sql history">{h.data?.map((e) => <li key={e.sql}>{e.sql}</li>)}</ul>;
    }
    const user = userEvent.setup();
    renderWithProviders(
      <>
        <SqlHistory />
        <Console connection={connection()} db={0} />
      </>,
    );
    expect(await screen.findByText("SELECT 1")).toBeInTheDocument();
    await waitFor(() => expect(opens).toHaveLength(1));
    // Wait for the Redis history to load.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    await user.click(input());
    await user.keyboard("{ArrowUp}");
    await waitFor(() => expect(input()).toHaveValue("GET from-redis-history"));
    await user.keyboard("{ArrowDown}");
    expect(input()).toHaveValue("");

    await runLine(user, "PING");
    await waitFor(() => expect(runs).toHaveLength(1));
    await user.keyboard("{ArrowUp}");
    expect(input()).toHaveValue("PING");
    await user.keyboard("{ArrowUp}");
    expect(input()).toHaveValue("GET from-redis-history");
    await user.keyboard("{ArrowUp}");
    expect(input()).toHaveValue("GET from-redis-history");
    expect(screen.getByRole("list", { name: "sql history" })).toHaveTextContent("SELECT 1");
  });
});
