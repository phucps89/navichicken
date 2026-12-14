import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { KvItem, ValueRequest_Serialize } from "@/ipc/bindings";
import { StreamViewer } from "./StreamViewer";
import { connection, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeEach(() => i18n.changeLanguage("en"));

const it8 = (v: string): KvItem => ({ bytes: utf8(v), len: new TextEncoder().encode(v).length });

function streams() {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t !== "stream") throw new Error(`unexpected ${req.t}`);
    const groups = [{ name: "workers", consumers: 2, pending: 1, last_delivered_id: "1-0" }];
    if (req.v.from === null) {
      return {
        t: "stream",
        v: {
          entries: [
            { id: "2-0", fields: [[it8("temp"), it8("21")]] },
            { id: "1-0", fields: [[{ bytes: latin1("\xff"), len: 1 }, it8("x")]] },
          ],
          next: "0-5",
          total: 3,
          groups,
        },
      };
    }
    return { t: "stream", v: { entries: [{ id: "0-5", fields: [[it8("old"), it8("y")]] }], next: null, total: 3, groups } };
  });
}

const entries = () => screen.getByRole("table", { name: t("redis.value.stream.table") });
const cell = (dialog: HTMLElement, column: string, row: number) =>
  within(dialog).getByRole("textbox", { name: t("redis.value.stream.cell", { column, row }) });

describe("StreamViewer", () => {
  it("StreamViewer_adds_and_deletes_entries", async () => {
    const calls = streams();
    const user = userEvent.setup();
    renderViewer(<StreamViewer connection={connection} db={0} redisKey={redisKey} />);
    // Newest first, pages of 50; fields shown by the bytes rule.
    expect(await within(entries()).findByText("2-0")).toBeInTheDocument();
    expect(within(entries()).getByText('"\\xff"')).toBeInTheDocument();
    expect(calls.reads[0]!.req).toEqual({ t: "stream", v: { from: null, count: 50, rev: true } });
    // Consumer groups, read-only.
    const groups = screen.getByRole("table", { name: t("redis.value.stream.groups") });
    expect(within(groups).getByText("workers")).toBeInTheDocument();
    expect(within(groups).queryByRole("button")).toBeNull();

    await user.click(screen.getByRole("button", { name: t("redis.value.stream.older") }));
    expect(await within(entries()).findByText("0-5")).toBeInTheDocument();
    expect(calls.reads[1]!.req).toEqual({ t: "stream", v: { from: "0-5", count: 50, rev: true } });

    // Add with a server-picked id (`*`).
    await user.click(screen.getByRole("button", { name: t("redis.value.stream.add") }));
    let dialog = await screen.findByRole("dialog", { name: t("redis.value.stream.add_title") });
    expect(within(dialog).getByRole("textbox", { name: t("redis.value.stream.id") })).toHaveValue("*");
    await user.type(cell(dialog, t("redis.value.stream.field"), 1), "a");
    await user.type(cell(dialog, t("redis.value.value"), 1), "b");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.stream.add_row") }));
    await user.type(cell(dialog, t("redis.value.stream.field"), 2), "c");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toEqual({
      t: "stream_add",
      v: { key: redisKey, id: null, fields: [[utf8("a"), utf8("b")], [utf8("c"), utf8("")]] },
    });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Add with an explicit id; a malformed id is refused before anything is sent.
    await user.click(screen.getByRole("button", { name: t("redis.value.stream.add") }));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.stream.add_title") });
    const id = within(dialog).getByRole("textbox", { name: t("redis.value.stream.id") });
    await user.clear(id);
    await user.type(id, "five");
    await user.type(cell(dialog, t("redis.value.stream.field"), 1), "k");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent(t("redis.value.stream.id_invalid"));
    expect(calls.applies).toHaveLength(1);
    await user.clear(id);
    await user.type(id, "5-1");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(2));
    expect(calls.applies[1]!.op).toEqual({ t: "stream_add", v: { key: redisKey, id: "5-1", fields: [[utf8("k"), utf8("")]] } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Delete the selected entries.
    const deleteSelected = () => screen.getByRole("button", { name: t("redis.value.stream.delete_selected") });
    expect(deleteSelected()).toBeDisabled();
    await user.click(screen.getByRole("checkbox", { name: t("redis.value.stream.select", { id: "2-0" }) }));
    await user.click(screen.getByRole("checkbox", { name: t("redis.value.stream.select", { id: "0-5" }) }));
    await user.click(deleteSelected());
    await waitFor(() => expect(calls.applies).toHaveLength(3));
    expect(calls.applies[2]!.op).toEqual({ t: "stream_del", v: { key: redisKey, ids: ["2-0", "0-5"] } });
  });
});
