import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { i18n } from "@/i18n";
import type { DdlStatement_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { PreviewPanel } from "./PreviewPanel";

const t = i18n.getFixedT("en");

const stmt = (sql: string, over: Partial<DdlStatement_Serialize> = {}): DdlStatement_Serialize => ({
  sql,
  impact: "instant",
  data_loss: false,
  explain_key: "mysql_add_column_instant",
  params: { column: "note" },
  transactional: false,
  requires_lock: false,
  cleanup_on_failure: null,
  no_lock_timeout: false,
  changes: [0],
  ...over,
});

const statements = [
  stmt("ALTER TABLE `users` ADD COLUMN `note` text, ALGORITHM=INSTANT"),
  stmt("ALTER TABLE `users` DROP COLUMN `old`", {
    impact: "rewrite",
    data_loss: true,
    requires_lock: true,
    explain_key: "mysql_drop_column_rewrite",
    params: { column: "old" },
  }),
];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  useTabs.setState({ tabs: [], activeId: null });
});

function show(onApply = vi.fn()) {
  renderWithProviders(<PreviewPanel statements={statements} connId="c1" database="shop" refused={null} canApply onApply={onApply} />);
  return onApply;
}

describe("PreviewPanel", () => {
  it("PreviewPanel_lists_statements_with_badges_and_explanations", async () => {
    const user = userEvent.setup();
    const onApply = show();
    const items = within(screen.getByRole("list", { name: t("table_design.statements") })).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    // In execution order, read-only.
    expect(items[0]).toHaveTextContent("ADD COLUMN `note`");
    expect(items[0]).toHaveTextContent(t("ddl.impact.instant"));
    expect(items[0]).toHaveTextContent(t("ddl.explain.mysql_add_column_instant", { column: "note" }));
    expect(items[0]).not.toHaveTextContent(t("ddl.data_loss"));
    expect(items[1]).toHaveTextContent(t("ddl.impact.rewrite"));
    expect(within(items[1]!).getByText(t("ddl.data_loss"))).toHaveClass("text-white");
    expect(items[1]).toHaveTextContent(t("table_design.needs_lock"));
    expect(items[1]).toHaveTextContent(t("ddl.explain.mysql_drop_column_rewrite", { column: "old" }));
    expect(screen.queryByRole("textbox")).toBeNull();
    await user.click(screen.getByRole("button", { name: t("table_design.apply") }));
    expect(onApply).toHaveBeenCalledTimes(1);
  });

  it("PreviewPanel_open_in_editor_opens_sql_tab", async () => {
    const user = userEvent.setup();
    show();
    await user.click(screen.getByRole("button", { name: t("table_design.open_in_editor") }));
    const tab = useTabs.getState().tabs[0]!;
    expect(tab).toMatchObject({ kind: "sql", connId: "c1", database: "shop" });
    expect(tab.content).toBe("ALTER TABLE `users` ADD COLUMN `note` text, ALGORITHM=INSTANT;\nALTER TABLE `users` DROP COLUMN `old`;");
  });

  it("says when there is nothing to apply", () => {
    renderWithProviders(<PreviewPanel statements={[]} connId="c1" database="shop" refused={null} canApply={false} onApply={vi.fn()} />);
    expect(screen.getByText(t("errors.ddl.no_changes"))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("table_design.apply") })).toBeDisabled();
  });
});
