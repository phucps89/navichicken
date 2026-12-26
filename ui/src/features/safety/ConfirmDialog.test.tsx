import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { ConfirmItem_Serialize, DangerReason } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ConfirmDialog, confirmReasonText } from "./ConfirmDialog";

const t = i18n.getFixedT("en");

const prod = { name: "shop-prod", environment: "Prod" as const };

const dropOrders: ConfirmItem_Serialize = {
  statement_index: 1,
  sql_preview: "DROP TABLE Orders",
  reason: { kind: "dangerous", reason: { t: "drop_table", v: { name: "Orders" } } },
  type_name: "Orders",
  ddl: null,
};

const update: ConfirmItem_Serialize = {
  statement_index: 0,
  sql_preview: "UPDATE users SET name = 'An' WHERE id = 1",
  reason: { kind: "prod_write" },
  type_name: null,
  ddl: null,
};

function show(items: ConfirmItem_Serialize[]) {
  const onConfirm = vi.fn();
  const onCancel = vi.fn();
  renderWithProviders(<ConfirmDialog connection={prod} items={items} onConfirm={onConfirm} onCancel={onCancel} />);
  const dialog = screen.getByRole("alertdialog", { name: t("safety.confirm.title") });
  return { dialog, onConfirm, onCancel };
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

describe("ConfirmDialog", () => {
  it("confirm_dialog_requires_exact_type_name", async () => {
    const user = userEvent.setup();
    const { dialog, onConfirm } = show([update, dropOrders]);
    const confirm = within(dialog).getByRole("button", { name: t("safety.confirm.confirm") });
    const input = within(dialog).getByRole("textbox", { name: t("safety.confirm.type_name", { name: "Orders" }) });
    expect(confirm).toBeDisabled();

    // Case-sensitive, and nothing around the name.
    await user.type(input, "orders");
    expect(confirm).toBeDisabled();
    expect(input).toHaveAttribute("aria-invalid", "true");
    await user.clear(input);
    await user.type(input, "Orders ");
    expect(confirm).toBeDisabled();
    await user.clear(input);
    await user.type(input, "Orders");
    expect(confirm).toBeEnabled();
    expect(input).toHaveAttribute("aria-invalid", "false");

    await user.click(confirm);
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("requires every name when several statements ask for one", async () => {
    const user = userEvent.setup();
    const dropDb: ConfirmItem_Serialize = {
      statement_index: 2,
      sql_preview: "DROP DATABASE shop",
      reason: { kind: "dangerous", reason: { t: "drop_database", v: { name: "shop" } } },
      type_name: "shop",
      ddl: null,
    };
    const { dialog, onConfirm } = show([dropOrders, dropDb]);
    const confirm = within(dialog).getByRole("button", { name: t("safety.confirm.confirm") });
    await user.type(within(dialog).getByRole("textbox", { name: t("safety.confirm.type_name", { name: "Orders" }) }), "Orders");
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByRole("textbox", { name: t("safety.confirm.type_name", { name: "shop" }) }), "shop");
    expect(confirm).toBeEnabled();
    await user.click(confirm);
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("confirm_dialog_default_focus_is_cancel_and_enter_does_not_confirm", async () => {
    const user = userEvent.setup();
    const { dialog, onConfirm, onCancel } = show([update]);
    const cancel = within(dialog).getByRole("button", { name: t("common.cancel") });
    const confirm = within(dialog).getByRole("button", { name: t("safety.confirm.confirm") });
    expect(cancel).toHaveFocus();
    // Nothing to type: the confirm button is enabled, yet Enter on it does nothing.
    expect(confirm).toBeEnabled();
    confirm.focus();
    await user.keyboard("{Enter}");
    expect(onConfirm).not.toHaveBeenCalled();
    expect(onCancel).not.toHaveBeenCalled();
    // Space (or a click) is a deliberate press.
    await user.keyboard(" ");
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("enter in the name field does not confirm; escape cancels", async () => {
    const user = userEvent.setup();
    const { dialog, onConfirm, onCancel } = show([dropOrders]);
    await user.type(within(dialog).getByRole("textbox"), "Orders{Enter}");
    expect(onConfirm).not.toHaveBeenCalled();
    await user.keyboard("{Escape}");
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("shows the connection, its environment and each statement with its translated reason", () => {
    const { dialog } = show([update, dropOrders]);
    expect(dialog).toHaveAccessibleDescription(
      t("safety.confirm.description", { count: 2, connection: "shop-prod" }),
    );
    expect(within(dialog).getByText(t("env.prod"))).toHaveClass("bg-red-600");
    expect(within(dialog).getByText("shop-prod")).toBeInTheDocument();
    const items = within(dialog).getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent(
      t("safety.confirm.item", { n: 1, reason: t("safety.confirm.reason.prod_write") }),
    );
    expect(within(items[0]!).getByText(update.sql_preview).tagName).toBe("PRE");
    expect(items[1]).toHaveTextContent(
      t("safety.confirm.item", { n: 2, reason: t("safety.confirm.reason.drop_table", { name: "Orders" }) }),
    );
  });

  it("translates every reason with the object it touches, in both languages", () => {
    const dangers: DangerReason[] = [
      { t: "drop_database", v: { name: "shop" } },
      { t: "drop_table", v: { name: "shop" } },
      { t: "drop_other", v: { kind: "materialized view", name: "shop" } },
      { t: "truncate", v: { name: "shop" } },
      { t: "delete_without_where", v: { table: "shop" } },
      { t: "update_without_where", v: { table: "shop" } },
    ];
    for (const lang of ["en", "vi"]) {
      const tl = i18n.getFixedT(lang);
      const texts = dangers.map((reason) => confirmReasonText(tl, { kind: "dangerous", reason }));
      for (const text of texts) {
        expect(text).toContain("shop");
        expect(text).not.toContain("safety.");
      }
      expect(new Set(texts).size).toBe(dangers.length);
      expect(texts[2]).toContain("MATERIALIZED VIEW");
      expect(confirmReasonText(tl, { kind: "prod_write" })).not.toContain("safety.");
    }
  });

  it("confirmReasonText_covers_data_loss", () => {
    const reason: DangerReason = { t: "data_loss", v: { object: "shop.orders" } };
    for (const lang of ["en", "vi"]) {
      const text = confirmReasonText(i18n.getFixedT(lang), { kind: "dangerous", reason });
      expect(text).toContain("shop.orders");
      expect(text).not.toContain("safety.");
    }
    // Shown in red, and never asks for a typed name.
    const { dialog } = show([
      {
        statement_index: 0,
        sql_preview: "ALTER TABLE orders DROP COLUMN note",
        reason: { kind: "dangerous", reason },
        type_name: null,
        ddl: null,
      },
    ]);
    const item = within(dialog).getByText(confirmReasonText(t, { kind: "dangerous", reason }), { exact: false });
    expect(item).toHaveClass("text-red-600");
    expect(within(dialog).queryByRole("textbox")).toBeNull();
    expect(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") })).toBeEnabled();
  });

  it("confirmReasonText_covers_flush_and_delete_reasons", () => {
    const dangers: DangerReason[] = [
      { t: "flush_db", v: { db: 3 } },
      { t: "flush_all", v: { name: "prod-redis" } },
      { t: "delete_keys", v: { count: 2 } },
      { t: "delete_documents", v: { collection: "orders", count: 5 } },
    ];
    for (const lang of ["en", "vi"]) {
      const tl = i18n.getFixedT(lang);
      const [flushDb, flushAll, keys, docs] = dangers.map((reason) => confirmReasonText(tl, { kind: "dangerous", reason }));
      for (const text of [flushDb, flushAll, keys, docs]) expect(text).not.toContain("safety.");
      expect(flushDb).toContain("3");
      expect(flushDb).toContain("FLUSHDB");
      expect(flushAll).toContain("prod-redis");
      expect(flushAll).toContain("FLUSHALL");
      expect(keys).toContain("2");
      expect(docs).toContain("5");
      expect(docs).toContain("orders");
    }
    // English picks the singular for one item.
    expect(confirmReasonText(t, { kind: "dangerous", reason: { t: "delete_keys", v: { count: 1 } } })).toBe(
      "deletes 1 key",
    );
  });

  it("ConfirmDialog_data_loss_banner_in_dev", () => {
    const dev = { name: "shop-dev", environment: "Dev" as const };
    const dropColumn: ConfirmItem_Serialize = {
      statement_index: 0,
      sql_preview: "ALTER TABLE users DROP COLUMN old",
      reason: { kind: "dangerous", reason: { t: "data_loss", v: { object: "shop.users" } } },
      type_name: null,
      ddl: { impact: "rewrite", data_loss: true, explain_key: "mysql_drop_column_rewrite", params: { column: "old" } },
    };
    renderWithProviders(<ConfirmDialog connection={dev} items={[dropColumn]} onConfirm={vi.fn()} onCancel={vi.fn()} />);
    const dialog = screen.getByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(dialog).getByRole("alert")).toHaveTextContent(t("safety.confirm.data_loss_banner"));
    expect(within(dialog).getByText(t("ddl.impact.rewrite"))).toBeInTheDocument();
    expect(within(dialog).getByText(t("ddl.data_loss"))).toBeInTheDocument();
    expect(within(dialog).getByText(t("ddl.explain.mysql_drop_column_rewrite", { column: "old" }))).toBeInTheDocument();
  });

  it("shows no DDL labels or banner for other statements", () => {
    const { dialog } = show([update, dropOrders]);
    expect(within(dialog).queryByRole("alert")).toBeNull();
    expect(within(dialog).queryByText(t("ddl.data_loss"))).toBeNull();
  });
});
