/**
 * Query and edit (spec §9, §9.1, §10), on MySQL and on PostgreSQL: run a
 * SELECT, edit a cell in the result grid and apply it, check the change with
 * a new query; on a read-only Prod connection, DELETE is blocked before
 * anything reaches the server.
 */
import { MYSQL, POSTGRES, type TestDb } from "./env.ts";
import {
  button,
  createConnection,
  createPassphraseProfile,
  editCell,
  newQueryTab,
  activePanel,
  openConnection,
  runSql,
  t,
  topDialog,
  tPrefix,
  waitForCell,
  waitForDialogs,
  waitForMessage,
  waitForText,
} from "./helpers.ts";

describe("query, edit and production safety", () => {
  it("creates a profile locked with a master password", async () => {
    await createPassphraseProfile("E2E query", "e2e master password 3");
  });

  for (const db of [MYSQL, POSTGRES]) {
    querySuite(db);
  }
});

function querySuite(db: TestDb) {
  // A new table per run: nothing to clean up, reruns never collide.
  const table = `e2e_items_${Date.now()}_${db.label.toLowerCase()}`;
  const dev = `${db.label} dev`;
  const prod = `${db.label} prod`;

  describe(db.label, () => {
    it("creates the test table through the editor", async () => {
      await createConnection({ name: dev, db });
      await openConnection(dev);
      await newQueryTab(dev);
      // Typed key by key: the editor closes brackets and quotes as they open
      // and types over the closing ones, so the text ends up as written.
      await runSql(
        `CREATE TABLE ${table} (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL); ` +
          `INSERT INTO ${table} (id, name) VALUES (1, 'alpha'), (2, 'beta')`,
        "all",
      );
      await waitForMessage(tPrefix("results.done", "ms", { count: 2 }));
    });

    it("runs a SELECT", async () => {
      await runSql(`SELECT id, name FROM ${table} ORDER BY id`);
      await waitForCell("name", 0, "alpha");
      await waitForCell("name", 1, "beta");
    });

    it("edits a cell and applies the change", async () => {
      await editCell("name", 0, "gamma");
      const panel = activePanel();
      await button(t("edit.apply_n", { count: 1 }), panel).click();
      const dialog = await topDialog();
      await waitForText(t("edit.apply_title"), dialog);
      const apply = button(t("edit.apply", { count: 1 }), dialog);
      await apply.waitForEnabled();
      await apply.click();
      await waitForDialogs(0);
      await waitForText(t("edit.applied_rerun", { count: 1 }), panel);
    });

    it("sees the change in a new query", async () => {
      await runSql(`SELECT name FROM ${table} WHERE id = 1`);
      await waitForCell("name", 0, "gamma");
    });

    it("blocks DELETE on a read-only Prod connection", async () => {
      await createConnection({ name: prod, db, environment: "Prod", readOnly: true });
      await openConnection(prod);
      await newQueryTab(prod);
      await runSql(`DELETE FROM ${table} WHERE id = 2`);
      await waitForMessage(t("results.blocked", { n: 1, message: t("errors.safety.read_only_blocked") }));
      // Reads still run there, and the row is still on the server.
      await runSql(`SELECT name FROM ${table} WHERE id = 2`);
      await waitForCell("name", 0, "beta");
    });
  });
}
