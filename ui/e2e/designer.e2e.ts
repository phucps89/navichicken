/**
 * Table designer (Phase 3a design §9), on MySQL and on PostgreSQL: create a
 * table with a foreign key, check the key on the server, then rename a column
 * of the table holding a row: one rename statement, and the row is kept.
 */
import { browser } from "@wdio/globals";
import { Key } from "webdriverio";
import { MYSQL, POSTGRES, type TestDb } from "./env.ts";
import {
  activePanel,
  button,
  choice,
  chooseMenuItem,
  createConnection,
  createPassphraseProfile,
  designerInput,
  iconButton,
  lit,
  newQueryTab,
  objectNode,
  openConnection,
  openContextMenu,
  openDesigner,
  runSql,
  t,
  tPrefix,
  typeInto,
  waitForCell,
  waitForMessage,
  waitForText,
} from "./helpers.ts";

describe("table designer", () => {
  it("creates a profile locked with a master password", async () => {
    await createPassphraseProfile("E2E designer", "e2e master password 5");
  });

  for (const db of [MYSQL, POSTGRES]) {
    designerSuite(db);
  }
});

/** Types a column name, which is committed on Enter. */
async function nameColumn(row: number, name: string): Promise<void> {
  await typeInto(designerInput(row, t("table_design.col.name")), name);
  await browser.keys(Key.Enter);
}

/** Shows the DDL preview and waits until its statements satisfy `ready`. */
async function preview(ready: (statements: string[]) => boolean): Promise<void> {
  await button(t("table_design.preview_apply"), activePanel()).click();
  const list = `.//ol[@aria-label=${lit(t("table_design.statements"))}]/li/pre`;
  let seen: string[] = [];
  await browser
    .waitUntil(async () => {
      seen = await browser.execute(
        (panel: HTMLElement, xpath: string) => {
          const found = document.evaluate(xpath, panel, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
          return Array.from({ length: found.snapshotLength }, (_, i) => found.snapshotItem(i)?.textContent ?? "");
        },
        await activePanel(),
        list,
      );
      return ready(seen);
    })
    .catch(() => {
      throw new Error(`unexpected DDL preview: ${JSON.stringify(seen)}`);
    });
}

/** Applies the previewed statements (a Dev connection, nothing lost: no confirmation) and waits for none left. */
async function apply(): Promise<void> {
  const run = button(t("table_design.apply"), activePanel());
  await run.waitForEnabled();
  await run.click();
  await waitForText(t("errors.ddl.no_changes"), activePanel());
}

function designerSuite(db: TestDb) {
  // New tables per run: nothing to clean up, reruns never collide.
  const suffix = `${Date.now()}_${db.label.toLowerCase()}`;
  const customers = `customers_${suffix}`;
  const orders = `orders_${suffix}`;
  const fk = `fk_${suffix}`;
  const ix = `ix_${suffix}`;
  const pg = db === POSTGRES;
  const database = new URL(db.uri).pathname.slice(1);
  const name = `${db.label} designer`;

  describe(db.label, () => {
    const tables = () => objectNode(name, t("explorer.kind.Table"), true);

    it("creates the referenced table through the editor", async () => {
      await createConnection({ name, db });
      await openConnection(name);
      await newQueryTab(name);
      await runSql(`CREATE TABLE ${customers} (id INT PRIMARY KEY); INSERT INTO ${customers} (id) VALUES (1)`, "all");
      await waitForMessage(tPrefix("results.done", "ms", { count: 2 }));
    });

    it("designs a new table with an indexed foreign key", async () => {
      await objectNode(name, database).click();
      if (pg) await objectNode(name, "public").click();
      await openContextMenu(tables());
      await chooseMenuItem(t("explorer.menu.new_table"));
      const panel = activePanel();
      await typeInto(choice(t("table_design.table_name"), panel), orders);

      const add = button(t("table_design.add_column"), panel);
      await add.waitForEnabled();
      await add.click();
      await add.click();
      const type = t("table_design.col.type");
      await nameColumn(0, "id");
      await typeInto(designerInput(0, type), pg ? "integer" : "int");
      const nullable = designerInput(0, t("table_design.col.nullable"));
      if (await nullable.isSelected()) await nullable.click();
      await designerInput(0, t("table_design.col.primary_key")).click();
      if (pg) await designerInput(0, t("table_design.col.identity")).selectByAttribute("value", "by_default");
      else await designerInput(0, t("table_design.col.auto_increment")).click();
      await nameColumn(1, "customer_id");
      await typeInto(designerInput(1, type), pg ? "integer" : "int");

      const section = (key: string) => panel.$(`.//*[@role='tab'][normalize-space()=${lit(t(key))}]`).click();
      const field = (column: string, key: string) => `[aria-label="${t("table_design.field_label", { column, field: t(key) })}"]`;
      // MySQL refuses a foreign key without an index on its column; PostgreSQL takes the same path.
      await section("table_design.sub.indexes");
      await button(t("table_design.index.add"), panel).click();
      await typeInto(panel.$(`input${field("#1", "table_design.col.name")}`), ix);
      await panel.$(`select${field(ix, "table_design.add_column")}`).selectByAttribute("value", "customer_id");

      await section("table_design.sub.foreign_keys");
      await button(t("table_design.fk.add"), panel).click();
      await typeInto(panel.$(`input${field("#1", "table_design.col.name")}`), fk);
      await panel.$(`select${field(fk, "table_design.add_column")}`).selectByAttribute("value", "customer_id");
      await panel.$(`select${field(fk, "table_design.fk.ref_table")}`).selectByAttribute("value", customers);
      await panel.$(`select${field(fk, "table_design.fk.add_ref_column")}`).selectByAttribute("value", "id");
    });

    it("previews and applies the CREATE TABLE with its index and foreign key", async () => {
      await preview((all) => ["CREATE TABLE", ix, "FOREIGN KEY"].every((part) => all.some((s) => s.includes(part))));
      await apply();
    });

    it("has the foreign key on the server, and takes a row", async () => {
      await newQueryTab(name);
      await runSql(
        `SELECT COUNT(*) AS fks FROM information_schema.table_constraints ` +
          `WHERE table_name = '${orders}' AND constraint_name = '${fk}' AND constraint_type = 'FOREIGN KEY'`,
      );
      await waitForCell("fks", 0, "1");
      await newQueryTab(name);
      await runSql(`INSERT INTO ${orders} (customer_id) VALUES (1)`);
      await waitForMessage(tPrefix("results.done", "ms", { count: 1 }));
    });

    it("renames a column with one statement and keeps the row", async () => {
      // Closed first, so that the designer reads the table from the server again.
      // The tab strip scrolls sideways once many tabs are open: bring the tab into view first.
      const close = iconButton(t("tabs.close", { title: t("table_design.tab_title", { name: orders }) }));
      await close.scrollIntoView({ block: "nearest", inline: "center" });
      await close.click();
      await tables().click();
      await openDesigner(name, orders);
      await nameColumn(1, "customer");
      await preview((all) => all.length === 1 && /(RENAME|CHANGE) COLUMN/.test(all[0]!));
      await apply();
      await newQueryTab(name);
      await runSql(`SELECT customer FROM ${orders}`);
      await waitForCell("customer", 0, "1");
    });
  });
}
