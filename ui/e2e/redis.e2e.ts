/**
 * Redis (spec §15 Phase 2, §10): create a connection, open db0, create a
 * hash key, edit one of its fields and check the change with `HGET` in the
 * console; on a read-only Prod connection, a console `SET` is blocked before
 * anything reaches the server.
 *
 * CI runs this spec on Linux only (no Redis service on the Windows runners:
 * `NC_E2E_SKIP=redis` there); Windows is covered by docs/acceptance/phase-2.md.
 */
import { browser } from "@wdio/globals";
import { Key } from "webdriverio";
import { REDIS } from "./env.ts";
import {
  activePanel,
  button,
  chooseMenuItem,
  control,
  createConnection,
  createPassphraseProfile,
  iconButton,
  lit,
  objectNode,
  openConnection,
  openContextMenu,
  t,
  topAlertDialog,
  topDialog,
  tPrefix,
  typeInto,
  waitForDialogs,
  waitForText,
} from "./helpers.ts";

// New keys per run: nothing to clean up, reruns never collide.
const run = Date.now();
const HASH_KEY = `nc:e2e:${run}:hash`;
const BLOCKED_KEY = `nc:e2e:${run}:blocked`;
const DEV = "Redis dev";
const PROD = "Redis prod";

/** Opens db0 of an open connection (its tree node's "Open") and waits for its key browser. */
async function openDb0(connection: string): Promise<void> {
  await openContextMenu(objectNode(connection, tPrefix("explorer.redis.db", "keys", { db: 0 }), true));
  await chooseMenuItem(t("explorer.menu.open"));
  await button(t("redis.keys.new_key"), activePanel()).waitForDisplayed();
}

/** Shows the console sub-tab of the Redis tab in front and waits for its input. */
async function showConsole() {
  const panel = activePanel();
  await panel.$(`.//*[@role='tab'][normalize-space()=${lit(t("redis.tab.console"))}]`).click();
  const input = panel.$(`input[aria-label="${t("redis.console.input")}"]`);
  await input.waitForDisplayed();
  return input;
}

/** Runs one console line (Enter runs it). */
async function runLine(line: string): Promise<void> {
  const input = await showConsole();
  await typeInto(input, line);
  await browser.keys(Key.Enter);
}

/** Waits for a reply line in the console output: a reply tree row read as `text`. */
async function waitForReply(text: string): Promise<void> {
  await activePanel()
    .$(`[role="log"][aria-label="${t("redis.console.output")}"]`)
    .$(`.//*[@role='treeitem'][@aria-label=${lit(text)}]`)
    .waitForDisplayed({ timeoutMsg: `no console reply "${text}"` });
}

describe("redis browser, console and production safety", () => {
  it("creates a profile locked with a master password", async () => {
    await createPassphraseProfile("E2E redis", "e2e master password 4");
  });

  it("opens db0 of a new Redis connection", async () => {
    await createConnection({ name: DEV, db: REDIS });
    await openConnection(DEV);
    await openDb0(DEV);
  });

  it("creates a hash key", async () => {
    await button(t("redis.keys.new_key"), activePanel()).click();
    const dialog = await topDialog();
    await waitForText(t("redis.new_key.title"), dialog);
    await typeInto(await control(t("redis.new_key.name"), dialog), HASH_KEY);
    await (await control(t("redis.new_key.type"), dialog)).selectByAttribute("value", "hash");
    const cell = (column: string) =>
      dialog.$(`input[aria-label="${t("redis.new_key.cell", { column: t(`redis.new_key.col.${column}`), row: 1 })}"]`);
    await typeInto(cell("field"), "name");
    await typeInto(cell("value"), "alpha");
    await button(t("redis.new_key.create"), dialog).click();
    await waitForDialogs(0);
    // The new key is selected: its fields are shown.
    const fields = activePanel().$(`table[aria-label="${t("redis.value.hash.table")}"]`);
    await waitForText("alpha", fields);
  });

  it("edits a field of the hash", async () => {
    await iconButton(t("redis.value.edit_item", { name: "name" })).click();
    const dialog = await topDialog();
    await waitForText(t("redis.value.hash.edit_title", { name: "name" }), dialog);
    await typeInto(await control(t("redis.value.value"), dialog), "gamma");
    const save = button(t("redis.value.save"), dialog);
    await save.waitForEnabled();
    await save.click();
    await waitForDialogs(0);
    await waitForText("gamma", activePanel().$(`table[aria-label="${t("redis.value.hash.table")}"]`));
  });

  it("reads the edited field with HGET in the console", async () => {
    await runLine(`HGET ${HASH_KEY} name`);
    await waitForReply("gamma");
  });

  it("blocks SET in the console of a read-only Prod connection", async () => {
    await createConnection({ name: PROD, db: REDIS, environment: "Prod", readOnly: true });
    await openConnection(PROD);
    await openDb0(PROD);
    await runLine(`SET ${BLOCKED_KEY} v`);
    const blocked = await topAlertDialog();
    await waitForText(t("safety.blocked.title"), blocked);
    await waitForText(t("errors.safety.read_only_blocked"), blocked);
    await button(t("common.close"), blocked).click();
    await blocked.waitForExist({ reverse: true });
    await waitForText(t("redis.console.not_run"), activePanel());
    // Reads still run there, and the key was never written.
    await runLine(`EXISTS ${BLOCKED_KEY}`);
    await waitForReply(t("redis.reply.int", { v: 0 }));
  });
});
