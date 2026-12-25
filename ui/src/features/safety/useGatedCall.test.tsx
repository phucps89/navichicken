import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { ConfirmItem_Serialize, ConnectionView_Serialize, GatedOutcome_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { GatedCallHost } from "./ConfirmDialog";
import { useGatedCall, useGatedDialogs } from "./useGatedCall";

const t = i18n.getFixedT("en");

const cache: ConnectionView_Serialize = {
  config: {
    id: "r1",
    name: "cache-prod",
    kind: "Redis",
    group_id: null,
    environment: "Prod",
    read_only: false,
    endpoint: { Tcp: { host: "cache", port: 6379 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

const prodWrite = (preview: string): ConfirmItem_Serialize => ({
  statement_index: 0,
  sql_preview: preview,
  reason: { kind: "prod_write" },
  type_name: null,
  ddl: null,
});

const flushAll: ConfirmItem_Serialize = {
  statement_index: 0,
  sql_preview: "FLUSHALL",
  reason: { kind: "dangerous", reason: { t: "flush_all", v: { name: "cache-prod" } } },
  type_name: "cache-prod",
  ddl: null,
};

type Outcome = GatedOutcome_Serialize<string>;
const needs = (token: string, items: ConfirmItem_Serialize[]): Outcome => ({ kind: "needs_confirmation", token, items });
const done = (value: string): Outcome => ({ kind: "done", value });

/** A button that runs `run` through the hook; what it resolved to lands in `results`. */
function setup(run: (token: string | null) => Promise<Outcome>) {
  const results: (string | null)[] = [];
  function Harness() {
    const gated = useGatedCall(run, cache);
    return (
      <button type="button" onClick={() => void gated().then((r) => results.push(r))}>
        go
      </button>
    );
  }
  renderWithProviders(
    <>
      <Harness />
      <GatedCallHost />
    </>,
  );
  return { results, go: () => userEvent.click(screen.getByRole("button", { name: "go" })) };
}

const dialog = () => screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
const confirmButton = (d: HTMLElement) => within(d).getByRole("button", { name: t("safety.confirm.confirm") });

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useGatedDialogs.setState({ queue: [] });
});

describe("useGatedCall", () => {
  it("useGatedCall_confirms_then_reruns_with_token", async () => {
    const user = userEvent.setup();
    const run = vi.fn(async (token: string | null): Promise<Outcome> => {
      if (token === null) return needs("tok-1", [prodWrite("SET a 1")]);
      // The payload changed meanwhile: the gate asks again with new items.
      if (token === "tok-1") return needs("tok-2", [prodWrite("SET a 2")]);
      return done(`ran with ${token}`);
    });
    const { results, go } = setup(run);
    await go();

    // The connection, its environment and the operation preview are shown.
    let d = await dialog();
    expect(d).toHaveTextContent("cache-prod");
    expect(within(d).getByText(t("env.prod"))).toBeInTheDocument();
    expect(d).toHaveTextContent("SET a 1");
    expect(d).toHaveTextContent(t("safety.confirm.reason.prod_write"));
    expect(run).toHaveBeenCalledTimes(1);
    expect(run).toHaveBeenLastCalledWith(null);

    await user.click(confirmButton(d));
    expect(run).toHaveBeenCalledTimes(2);
    expect(run).toHaveBeenLastCalledWith("tok-1");

    // Asked again: the dialog shows the new items and waits for another click.
    d = await dialog();
    await waitFor(() => expect(d).toHaveTextContent("SET a 2"));
    expect(d).not.toHaveTextContent("SET a 1");
    await new Promise((r) => setTimeout(r, 30));
    expect(run).toHaveBeenCalledTimes(2);
    expect(results).toEqual([]);

    await user.click(confirmButton(d));
    await waitFor(() => expect(results).toEqual(["ran with tok-2"]));
    expect(run).toHaveBeenCalledTimes(3);
    expect(run).toHaveBeenLastCalledWith("tok-2");
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  });

  it("cancelling resolves null and runs nothing more", async () => {
    const user = userEvent.setup();
    const run = vi.fn(async (token: string | null): Promise<Outcome> => (token ? done("ran") : needs("tok", [prodWrite("DEL k")])));
    const { results, go } = setup(run);
    await go();
    const d = await dialog();
    await user.click(within(d).getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => expect(results).toEqual([null]));
    expect(run).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();

    // Escape cancels too.
    await go();
    await dialog();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(results).toEqual([null, null]));
    expect(run).toHaveBeenCalledTimes(2);
  });

  it("a call that needs no confirmation resolves with its value at once", async () => {
    const run = vi.fn(async () => done("OK"));
    const { results, go } = setup(run);
    await go();
    await waitFor(() => expect(results).toEqual(["OK"]));
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  });

  it("useGatedCall_blocked_shows_error", async () => {
    const user = userEvent.setup();
    const run = vi.fn(async (): Promise<Outcome> => ({ kind: "blocked", code: "safety.read_only_blocked" }));
    const { results, go } = setup(run);
    await go();
    const alert = await screen.findByRole("alertdialog", { name: t("safety.blocked.title") });
    // The code's message, as the error mapping translates it.
    expect(alert).toHaveTextContent(t("errors.safety.read_only_blocked"));
    expect(results).toEqual([null]);
    expect(run).toHaveBeenCalledTimes(1);
    await user.click(within(alert).getByRole("button", { name: t("common.close") }));
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  });

  it("useGatedCall_flushall_prod_asks_to_type_connection_name", async () => {
    const user = userEvent.setup();
    const run = vi.fn(async (token: string | null): Promise<Outcome> => (token === "flush" ? done("OK") : needs("flush", [flushAll])));
    const { results, go } = setup(run);
    await go();
    const d = await dialog();
    expect(d).toHaveTextContent(t("safety.confirm.reason.flush_all", { name: "cache-prod" }));
    const confirm = confirmButton(d);
    const input = within(d).getByRole("textbox", { name: t("safety.confirm.type_name", { name: "cache-prod" }) });
    expect(confirm).toBeDisabled();

    // Exactly the connection name: case-sensitive, nothing trimmed.
    for (const wrong of ["Cache-prod", "cache-prod ", " cache-prod", "cache"]) {
      await user.clear(input);
      await user.type(input, wrong);
      expect(confirm, wrong).toBeDisabled();
    }
    // Enter never confirms.
    await user.clear(input);
    await user.type(input, "cache-prod{Enter}");
    expect(confirm).toBeEnabled();
    expect(run).toHaveBeenCalledTimes(1);

    await user.click(confirm);
    await waitFor(() => expect(results).toEqual(["OK"]));
    expect(run).toHaveBeenLastCalledWith("flush");
  });
});
