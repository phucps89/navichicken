/**
 * Shared steps of the E2E specs. Elements are found the way a user finds
 * them: by their visible English text (from src/i18n/en.json, so the specs
 * follow copy changes), their label or their ARIA role. Every wait is on a
 * condition, never a fixed delay.
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { $, $$, browser } from "@wdio/globals";
import { type ChainablePromiseElement, Key } from "webdriverio";
import { ACTIVE_TAB_PANEL_XPATH } from "../src/test/e2eSelectors.ts";
import { buttonXpath, designerCellXpath, lit, pageWide, textXpath } from "../src/test/e2eXpath.ts";
import type { TestDb } from "./env.ts";

type Element = ChainablePromiseElement;
type Vars = Record<string, string | number>;

const uiDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const EN: Record<string, unknown> = JSON.parse(fs.readFileSync(path.join(uiDir, "src", "i18n", "en.json"), "utf8"));

function lookup(key: string): string | undefined {
  const value = key.split(".").reduce<unknown>((node, part) => (node as Record<string, unknown> | undefined)?.[part], EN);
  return typeof value === "string" ? value : undefined;
}

/** The English UI text of `key` (i18next interpolation and `_one`/`_other` plurals). */
export function t(key: string, vars: Vars = {}): string {
  const plural = typeof vars.count === "number" ? lookup(`${key}_${vars.count === 1 ? "one" : "other"}`) : undefined;
  const text = plural ?? lookup(key);
  if (text === undefined) throw new Error(`no English text for ${key}`);
  return text.replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(vars[name] ?? ""));
}

/** The text of `key` up to the `{{cut}}` placeholder (for messages with timings). */
export function tPrefix(key: string, cut: string, vars: Vars = {}): string {
  const marker = "\u0000";
  return t(key, { ...vars, [cut]: marker }).split(marker)[0]!;
}

export { lit };

const MOD = process.platform === "darwin" ? Key.Command : Key.Ctrl;

/** A button whose visible text is exactly `text`, under `scope` (default: the page). */
export function button(text: string, scope?: Element): Element {
  const xpath = buttonXpath(text);
  return scope ? scope.$(xpath) : $(pageWide(xpath));
}

const DIALOG = '[role="dialog"]';

async function openDialogs(): Promise<number> {
  return (await $$(DIALOG)).length;
}

/**
 * The dialog in front, once one is shown (Radix renders dialogs in opening
 * order, so the front one is the last).
 */
export async function topDialog(): Promise<Element> {
  const front = $(`(//*[@role='dialog'])[last()]`);
  await front.waitForDisplayed();
  return front;
}

/** Waits until exactly `count` dialogs are open. */
export async function waitForDialogs(count: number): Promise<void> {
  await browser.waitUntil(async () => (await openDialogs()) === count, {
    timeoutMsg: `expected ${count} open dialog(s)`,
  });
}

/** Closes the dialog in front with Escape. */
export async function closeTopDialog(): Promise<void> {
  const before = await openDialogs();
  await browser.keys(Key.Escape);
  await waitForDialogs(before - 1);
}

/** The form control a `<label for>` with exactly `text` points at. */
export async function control(text: string, scope: Element): Promise<Element> {
  const label = scope.$(`.//label[normalize-space()=${lit(text)}]`);
  await label.waitForDisplayed();
  const id = await label.getAttribute("for");
  if (!id) throw new Error(`label "${text}" has no for attribute`);
  return scope.$(`[id="${id}"]`);
}

/** The radio button or checkbox inside a `<label>` with exactly `text`. */
export function choice(text: string, scope: Element): Element {
  return scope.$(`.//label[normalize-space()=${lit(text)}]//input`);
}

/** Replaces the value of a text input the way a user does: select all, type. */
export async function typeInto(input: Element, value: string): Promise<void> {
  await input.waitForEnabled();
  await input.click();
  await browser.keys([MOD, "a"]);
  await browser.keys(Key.Backspace);
  await input.addValue(value);
}

/** Waits until an element under `scope` has exactly this text (whitespace normalized). */
export async function waitForText(text: string, scope?: Element): Promise<Element> {
  const xpath = textXpath(text);
  const element = scope ? scope.$(xpath) : $(pageWide(xpath));
  await element.waitForDisplayed({ timeoutMsg: `"${text}" did not appear` });
  return element;
}

/** Opens a Radix context menu on `element` (the same `contextmenu` event a right click fires). */
export async function openContextMenu(element: Element): Promise<void> {
  await element.waitForDisplayed();
  const target = await element;
  await browser.execute((el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    el.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        cancelable: true,
        button: 2,
        clientX: r.left + r.width / 2,
        clientY: r.top + r.height / 2,
      }),
    );
  }, target);
}

/** Clicks the menu item with exactly `text` in the open (context or dropdown) menu. */
export async function chooseMenuItem(text: string): Promise<void> {
  const item = $(`//*[@role='menuitem' or @role='menuitemcheckbox'][normalize-space()=${lit(text)}]`);
  await item.waitForDisplayed();
  await item.click();
  await item.waitForExist({ reverse: true });
}

/** An icon-only button, by its accessible name (`aria-label`). */
export function iconButton(label: string): Element {
  return $(`button[aria-label="${label}"]`);
}

/** The toolbar's profile button ("Profile: <name>"). */
export function profileButton(name: string | null): Element {
  return button(t("toolbar.profile", { name: name ?? t("toolbar.no_profile") }));
}

/** Makes the next file dialog of the app return `filePath` (E2E builds only). */
export async function queueDialogPath(filePath: string): Promise<void> {
  await browser.execute((p: string) => {
    window.__NC_E2E_DIALOG_PATH__ = p;
  }, filePath);
}

/**
 * Creates a profile locked with a master password (the vault that works
 * without a Secret Service: Linux CI runners have none) and waits until it
 * is open.
 */
export async function createPassphraseProfile(name: string, passphrase: string): Promise<void> {
  await profileButton(null).waitForDisplayed();
  await button(t("profile.menu.create")).click();
  const dialog = await topDialog();
  await waitForText(t("profile.create.title"), dialog);
  await typeInto(await control(t("profile.create.name"), dialog), name);
  await choice(t("profile.create.protection_passphrase"), dialog).click();
  await typeInto(await control(t("profile.create.passphrase"), dialog), passphrase);
  await typeInto(await control(t("profile.create.passphrase_confirm"), dialog), passphrase);
  await button(t("profile.create.submit"), dialog).click();
  await waitForDialogs(0);
  await profileButton(name).waitForDisplayed();
}

export interface NewConnection {
  name: string;
  db: TestDb;
  environment?: "Dev" | "Staging" | "Prod" | "Other";
  readOnly?: boolean;
}

/** Adds a connection through the form (URI "Fill in", which also stores the password). */
export async function createConnection(c: NewConnection): Promise<void> {
  await button(t("toolbar.new_connection")).click();
  const dialog = await topDialog();
  await waitForText(t("connections.form.title_new"), dialog);
  await typeInto(await control(t("connections.form.name"), dialog), c.name);
  await (await control(t("connections.form.environment"), dialog)).selectByAttribute("value", c.environment ?? "Dev");
  if (c.readOnly) {
    const readOnly = await control(t("connections.form.read_only"), dialog);
    if (!(await readOnly.isSelected())) await readOnly.click();
  }
  await typeInto(await control(t("connections.form.uri"), dialog), c.db.uri);
  await button(t("connections.form.uri_apply"), dialog).click();
  // Filled in: the host comes from the URI and the URI field is emptied.
  const host = await control(t("connections.form.host"), dialog);
  await browser.waitUntil(async () => (await host.getValue()) === new URL(c.db.uri).hostname, {
    timeoutMsg: "the URI did not fill in the form",
  });
  await button(t("connections.form.save"), dialog).click();
  await waitForDialogs(0);
  await connectionItem(c.name).waitForDisplayed();
}

/** The connection's row in the tree. */
export function connectionItem(name: string): Element {
  return $(`//*[@role='treeitem'][.//span[normalize-space()=${lit(name)}]]`);
}

/** Opens a connection from its context menu and waits for the green "Connected" dot. */
export async function openConnection(name: string): Promise<void> {
  await openContextMenu(connectionItem(name));
  await chooseMenuItem(t("tree.menu.open"));
  await connectionItem(name)
    .$(`.//*[@role='img'][@aria-label=${lit(t("tree.connected"))}]`)
    .waitForDisplayed({ timeoutMsg: `"${name}" did not connect` });
}

/** Opens a new query tab on an open connection (context menu) and waits for its editor. */
export async function newQueryTab(connection: string): Promise<void> {
  await openContextMenu(connectionItem(connection));
  await chooseMenuItem(t("explorer.menu.new_query"));
  await activePanel().$(".cm-content").waitForDisplayed();
}

/** The visible workspace tab. */
export function activePanel(): Element {
  return $(ACTIVE_TAB_PANEL_XPATH);
}

/**
 * Replaces the editor text by typing it and runs it: the statement at the
 * cursor, or the whole script. Never presses Enter (it would accept an
 * autocompletion), so `sql` is one line.
 */
export async function runSql(sql: string, mode: "statement" | "all" = "statement"): Promise<void> {
  const panel = activePanel();
  await typeCode(panel.$(".cm-content"), sql);
  const run = button(t(mode === "all" ? "editor.run_all" : "editor.run"), panel);
  await run.waitForEnabled();
  await run.click();
}

/** The text of a CodeMirror editor (its `.cm-content`), lines joined with `\n`. */
async function codeText(editor: Element): Promise<string> {
  const content = await editor;
  return browser.execute(
    (el: HTMLElement) => Array.from(el.querySelectorAll(".cm-line"), (line) => line.textContent ?? "").join("\n"),
    content,
  );
}

/**
 * Replaces the text of a CodeMirror editor (its `.cm-content`) by typing it
 * key by key: the editor closes brackets and quotes as they open and types
 * over the closing ones, so the text ends up as written. Never presses
 * Enter (it would accept an autocompletion), so `text` is one line.
 *
 * One key per WebDriver command: sent as one long key sequence, the keys
 * reach the page faster than CodeMirror reads its DOM changes and some
 * (spaces, a repeated letter, a closing bracket) are lost. The editor must
 * then hold exactly `text`.
 */
export async function typeCode(editor: Element, text: string): Promise<void> {
  await editor.waitForDisplayed();
  await editor.click();
  await browser.keys([MOD, "a"]);
  await browser.keys(Key.Backspace);
  for (const key of text) await browser.keys(key);
  let typed = "";
  await browser
    .waitUntil(async () => (typed = await codeText(editor)) === text, { timeout: 5_000 })
    .catch(() => {
      throw new Error(`the editor holds ${JSON.stringify(typed)} instead of ${JSON.stringify(text)}`);
    });
}

/**
 * A node of an open connection's object tree (Redis databases, Mongo
 * databases and collections) whose label is exactly `label`, or starts with
 * it when `prefix` is set (a label that carries a changing count).
 */
export function objectNode(connection: string, label: string, prefix = false): Element {
  const match = prefix ? `starts-with(normalize-space(), ${lit(label)})` : `normalize-space()=${lit(label)}`;
  return $(
    `//*[@role='group'][@aria-label=${lit(t("explorer.objects_of", { name: connection }))}]` +
      `//*[@role='treeitem'][./span[${match}]]`,
  );
}

/** The control of `field` (the column header text) in row `row` (from 0) of the designer in the active tab. */
export function designerInput(row: number, field: string): Element {
  return activePanel().$(designerCellXpath(row, field));
}

/** Opens the designer of a table shown in the tree ("Design table") and waits for its column grid. */
export async function openDesigner(connection: string, table: string): Promise<void> {
  await openContextMenu(objectNode(connection, table));
  await chooseMenuItem(t("explorer.menu.design_table"));
  // The heading names the table with its database or schema.
  await activePanel().$(`.//h2[contains(., ${lit(`.${table}`)})]`).waitForDisplayed();
  await designerInput(0, t("table_design.col.name")).waitForDisplayed({ timeoutMsg: `the designer of ${table} did not open` });
}

/** The alert dialog in front (confirmations and "Not run" notices are alert dialogs). */
export async function topAlertDialog(): Promise<Element> {
  const front = $(`(//*[@role='alertdialog'])[last()]`);
  await front.waitForDisplayed();
  return front;
}

/** Waits for a line of the Messages tab that contains `text`. */
export async function waitForMessage(text: string): Promise<void> {
  await activePanel()
    .$(`.//li[contains(normalize-space(), ${lit(text)})]`)
    .waitForDisplayed({ timeoutMsg: `no message containing "${text}"` });
}

/**
 * A cell of the result grid in the active tab, by column name and row (from
 * 0). Glide Data Grid draws on a canvas but keeps an accessible table of the
 * visible cells; that table is what is read here.
 */
async function gridCell(column: string, row: number): Promise<Element> {
  const grid = activePanel().$('[role="region"] table[role="grid"]');
  const header = grid.$(`.//th[@role='columnheader'][normalize-space()=${lit(column)}]`);
  const index = await header.getAttribute("aria-colindex");
  return grid.$(`tbody tr[aria-rowindex="${row + 2}"] td[aria-colindex="${index}"]`);
}

async function cellText(column: string, row: number): Promise<string | null> {
  try {
    const cell = await gridCell(column, row);
    return String(await cell.getProperty("textContent"));
  } catch {
    return null;
  }
}

/** Waits until the grid shows `expected` in that cell. */
export async function waitForCell(column: string, row: number, expected: string): Promise<void> {
  await browser.waitUntil(async () => (await cellText(column, row)) === expected, {
    timeoutMsg: `cell ${column}[${row}] is not "${expected}"`,
  });
}

/**
 * Edits a cell in place: focusing it selects it, clicking it is Enter (the
 * grid's own accessible-table behaviour), which opens the overlay editor in
 * `#portal`; the new text is typed and committed with Enter. Enter acts on
 * the grid's selection as last rendered, so the click waits until the cell
 * shows as selected.
 *
 * The grid is focused first: focusing a grid that has no selection selects
 * its first cell, and that focus handler also runs (with no selection yet)
 * when a cell's focus bubbles up, overriding the cell's own selection.
 */
export async function editCell(column: string, row: number, value: string): Promise<void> {
  const grid = activePanel().$('[role="region"] canvas[data-testid="data-grid-canvas"]');
  await browser.execute((el: HTMLElement) => el.focus(), await grid);
  await grid.$('td[aria-selected="true"]').waitForExist({ timeoutMsg: "focusing the grid selected no cell" });
  await browser.execute((el: HTMLElement) => el.focus(), await gridCell(column, row));
  await browser.waitUntil(async () => (await (await gridCell(column, row)).getAttribute("aria-selected")) === "true", {
    timeoutMsg: `cell ${column}[${row}] is not selected`,
  });
  await browser.execute((el: HTMLElement) => el.click(), await gridCell(column, row));
  const editor = $("#portal textarea");
  await editor.waitForDisplayed({ timeoutMsg: "the cell editor did not open" });
  await browser.keys([MOD, "a"]);
  // One key per command, as in typeCode.
  for (const key of value) await browser.keys(key);
  await browser.keys(Key.Enter);
  await editor.waitForExist({ reverse: true });
}

/** Paths of every file under `dir`. */
function filesUnder(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name);
    return entry.isDirectory() ? filesUnder(full) : [full];
  });
}

/** The files under `dir` (logs included) that contain one of `secrets` in clear (UTF-8 or UTF-16). */
export function filesContaining(dir: string, secrets: string[]): string[] {
  const needles = secrets.flatMap((s) => [Buffer.from(s, "utf8"), Buffer.from(s, "utf16le")]);
  return filesUnder(dir).filter((file) => {
    const bytes = fs.readFileSync(file);
    return needles.some((needle) => bytes.includes(needle));
  });
}
