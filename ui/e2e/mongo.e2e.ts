/**
 * MongoDB (spec §15 Phase 2): create a connection, insert documents in a
 * collection tab, run an aggregate in a query tab, edit a document and run
 * the find again to see the change.
 *
 * The collection `MONGO_COLLECTION` must exist (see env.ts). Each run writes
 * documents with its own ids and `run` value, so runs never see each other's.
 */
import { browser } from "@wdio/globals";
import { MONGO, MONGO_COLLECTION } from "./env.ts";
import {
  activePanel,
  button,
  chooseMenuItem,
  createConnection,
  createPassphraseProfile,
  lit,
  objectNode,
  openConnection,
  openContextMenu,
  t,
  topDialog,
  typeCode,
  waitForCell,
  waitForDialogs,
  waitForText,
} from "./helpers.ts";

const run = String(Date.now());
const ID_A = `e2e-${run}-a`;
const ID_B = `e2e-${run}-b`;
const DEV = "Mongo dev";
/** The database of the connection URI (`mongodb://host/<db>`). */
const DATABASE = decodeURIComponent(new URL(MONGO.uri).pathname.slice(1)) || "nc_e2e";

/** The CodeMirror editor labelled `label` under `scope`. */
function editor(label: string, scope = activePanel()) {
  return scope.$(`.cm-content[aria-label="${label}"]`);
}

/** A toggle button (view or mode switch) in the group labelled `group` of the tab in front. */
function toggle(group: string, text: string) {
  return activePanel().$(`.//*[@role='group'][@aria-label=${lit(group)}]//button[normalize-space()=${lit(text)}]`);
}

/** Types `text` in the open document dialog, reviews the operation and saves it. */
async function saveDocumentDialog(title: string, text: string): Promise<void> {
  const dialog = await topDialog();
  await waitForText(title, dialog);
  await typeCode(editor(t("mongo.doc.editor"), dialog), text);
  await button(t("mongo.write.review"), dialog).click();
  await dialog.$(`pre[aria-label="${t("mongo.write.preview")}"]`).waitForDisplayed();
  await button(t("mongo.write.save"), dialog).click();
  await waitForDialogs(0);
}

describe("mongo collection tab, query tab and document edit", () => {
  it("creates a profile locked with a master password", async () => {
    await createPassphraseProfile("E2E mongo", "e2e master password 5");
  });

  it("opens the collection of a new MongoDB connection", async () => {
    await createConnection({ name: DEV, db: MONGO });
    await openConnection(DEV);
    // A database node expands on click; its collections are read then.
    await objectNode(DEV, DATABASE).click();
    await openContextMenu(objectNode(DEV, MONGO_COLLECTION));
    await chooseMenuItem(t("explorer.menu.open_data"));
    await button(t("mongo.doc.insert"), activePanel()).waitForEnabled();
  });

  it("inserts documents in the collection tab", async () => {
    await button(t("mongo.doc.insert"), activePanel()).click();
    await saveDocumentDialog(
      t("mongo.doc.insert_title"),
      `[{_id: "${ID_A}", run: "${run}", qty: 2}, {_id: "${ID_B}", run: "${run}", qty: 3}]`,
    );
    await waitForText(t("mongo.write.inserted", { count: 2 }), activePanel());
  });

  it("runs an aggregate in a query tab", async () => {
    await openContextMenu(objectNode(DEV, MONGO_COLLECTION));
    await chooseMenuItem(t("explorer.menu.new_query"));
    await toggle(t("mongo.editor.mode"), t("mongo.editor.aggregate")).click();
    await typeCode(
      editor(t("mongo.editor.pipeline")),
      `[{$match: {run: "${run}"}}, {$group: {_id: "$run", total: {$sum: "$qty"}, docs: {$sum: 1}}}]`,
    );
    await button(t("mongo.query.run"), activePanel()).click();
    await waitForCell("total", 0, "5");
    await waitForCell("docs", 0, "2");
  });

  it("finds a document and edits it", async () => {
    await toggle(t("mongo.editor.mode"), t("mongo.editor.find")).click();
    await typeCode(editor(t("mongo.query.filter")), `{_id: "${ID_A}"}`);
    await button(t("mongo.query.run"), activePanel()).click();
    await waitForCell("qty", 0, "2");
    // Select it in the JSON view (a click on the document's row).
    await toggle(t("mongo.result.view"), t("mongo.result.json")).click();
    const doc = activePanel().$(`.//li[@role='treeitem'][@aria-label=${lit(t("mongo.json.document", { n: 1 }))}]`);
    await doc.$("./div/span").click();
    await browser.waitUntil(async () => (await doc.getAttribute("aria-selected")) === "true", {
      timeoutMsg: "the document was not selected",
    });
    const edit = button(t("mongo.doc.edit"), activePanel());
    await edit.waitForEnabled();
    await edit.click();
    await saveDocumentDialog(t("mongo.doc.edit_title"), `{_id: "${ID_A}", run: "${run}", qty: 7}`);
    await waitForText(t("mongo.write.saved"), activePanel());
  });

  it("sees the change when the find runs again", async () => {
    await toggle(t("mongo.result.view"), t("mongo.result.table")).click();
    await button(t("mongo.query.run"), activePanel()).click();
    await waitForCell("qty", 0, "7");
  });
});
