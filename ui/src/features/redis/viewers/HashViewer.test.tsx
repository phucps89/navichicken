import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { KvItem, ValueRequest_Serialize } from "@/ipc/bindings";
import { HashViewer } from "./HashViewer";
import { connection, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeEach(() => i18n.changeLanguage("en"));

const it8 = (v: string, len?: number): KvItem => ({ bytes: utf8(v), len: len ?? new TextEncoder().encode(v).length });
/** b"\xff\xfe": not UTF-8. */
const binField = latin1("\xff\xfe");
const newlineField = utf8("a\nb");

function hashes() {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t === "hash_field") return { t: "field", v: { value: it8("abcd") } };
    if (req.t !== "hash") throw new Error(`unexpected ${req.t}`);
    if (req.v.pattern) return { t: "hash", v: { entries: [[it8("f1"), it8("v1")]], cursor: null } };
    if (req.v.cursor === null) {
      return {
        t: "hash",
        v: {
          entries: [
            [it8("f1"), it8("v1")],
            [{ bytes: binField, len: 2 }, it8("x")],
            [{ bytes: newlineField, len: 3 }, it8("multi")],
          ],
          cursor: "7",
        },
      };
    }
    // A later HSCAN page may repeat a field: it is shown once.
    return { t: "hash", v: { entries: [[it8("f1"), it8("v1")], [it8("big"), it8("ab", 4)]], cursor: null } };
  });
}

const table = () => screen.getByRole("table", { name: t("redis.value.hash.table") });
const button = (key: string, name: string) => screen.getByRole("button", { name: t(key, { name }) });

describe("HashViewer", () => {
  it("HashViewer_pages_and_edits_field", async () => {
    const calls = hashes();
    const user = userEvent.setup();
    renderViewer(<HashViewer connection={connection} db={1} redisKey={redisKey} />);
    // Fields show by the bytes rule: non-UTF-8 and newline-holding fields are escaped in quotes.
    expect(await within(table()).findByText('"\\xff\\xfe"')).toBeInTheDocument();
    expect(within(table()).getByText('"a\\nb"')).toBeInTheDocument();
    expect(calls.reads[0]!.req).toEqual({ t: "hash", v: { cursor: null, count: 100, pattern: null } });

    await user.click(screen.getByRole("button", { name: t("redis.value.load_more") }));
    expect(await within(table()).findByText("big")).toBeInTheDocument();
    expect(calls.reads[1]!.req).toEqual({ t: "hash", v: { cursor: "7", count: 100, pattern: null } });
    expect(within(table()).getAllByText("f1")).toHaveLength(1);
    expect(screen.queryByRole("button", { name: t("redis.value.load_more") })).toBeNull();

    // Editing the non-UTF-8 field's value sends the field's own bytes.
    await user.click(button("redis.value.edit_item", '"\\xff\\xfe"'));
    let dialog = await screen.findByRole("dialog", { name: t("redis.value.hash.edit_title", { name: '"\\xff\\xfe"' }) });
    const value = within(dialog).getByRole("textbox", { name: t("redis.value.value") });
    expect(value).toHaveValue("x");
    expect(within(dialog).getByRole("button", { name: t("redis.value.save") })).toBeDisabled();
    await user.type(value, "y");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]).toMatchObject({ db: 1, op: { t: "hash_set", v: { key: redisKey, field: binField, value: utf8("xy") } } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Deleting the field holding a newline sends it exactly.
    await user.click(button("redis.value.delete_item", '"a\\nb"'));
    await waitFor(() => expect(calls.applies).toHaveLength(2));
    expect(calls.applies[1]!.op).toEqual({ t: "hash_del", v: { key: redisKey, fields: [newlineField] } });

    // A truncated value is read-only until loaded in full (HashField with the field's bytes).
    // (The edits read every loaded page again.)
    expect(await within(table()).findByText("big")).toBeInTheDocument();
    expect(button("redis.value.edit_item", "big")).toBeDisabled();
    await user.click(button("redis.value.load_full_item", "big"));
    await waitFor(() => expect(button("redis.value.edit_item", "big")).toBeEnabled());
    expect(calls.reads.at(-1)!.req).toEqual({ t: "hash_field", v: { field: utf8("big"), full: true } });
    expect(within(table()).getByText("abcd")).toBeInTheDocument();

    // Adding a field.
    await user.click(screen.getByRole("button", { name: t("redis.value.hash.add") }));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.hash.add_title") });
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.hash.field") }), "new");
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.value") }), "nv");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(3));
    expect(calls.applies[2]!.op).toEqual({ t: "hash_set", v: { key: redisKey, field: utf8("new"), value: utf8("nv") } });

    // The filter scans again from the start with the pattern.
    await user.type(screen.getByRole("textbox", { name: t("redis.value.hash.filter") }), "f*");
    await user.click(screen.getByRole("button", { name: t("redis.value.filter") }));
    await waitFor(() => expect(calls.reads.at(-1)!.req).toEqual({ t: "hash", v: { cursor: null, count: 100, pattern: utf8("f*") } }));
    await waitFor(() => expect(within(table()).queryByText("big")).toBeNull());
  });

  it("a field cut to a preview cannot be edited or deleted", async () => {
    mockRedis(() => ({ t: "hash", v: { entries: [[it8("long-fi", 100_000), it8("v")]], cursor: null } }));
    renderViewer(<HashViewer connection={connection} db={1} redisKey={redisKey} />);
    await within(table()).findByText("v");
    expect(button("redis.value.edit_item", "long-fi")).toBeDisabled();
    expect(button("redis.value.delete_item", "long-fi")).toBeDisabled();
  });

  it("a hash value loaded in full is editable up to 4 MiB of editor text", async () => {
    const MiB = 1024 * 1024;
    mockRedis((req: ValueRequest_Serialize) => {
      if (req.t === "hash_field") {
        const big = req.v.field.t === "utf8" && req.v.field.v === "big";
        return { t: "field", v: { value: it8(big ? "b".repeat(4 * MiB + 1) : "c".repeat(100_000)) } };
      }
      return {
        t: "hash",
        v: {
          entries: [
            [it8("big"), it8("b".repeat(10), 4 * MiB + 1)],
            [it8("ok"), it8("c".repeat(10), 100_000)],
          ],
          cursor: null,
        },
      };
    });
    const user = userEvent.setup();
    renderViewer(<HashViewer connection={connection} db={1} redisKey={redisKey} />);
    await user.click(await screen.findByRole("button", { name: t("redis.value.load_full_item", { name: "big" }) }));
    expect(await within(table()).findByText(t("redis.value.too_long"))).toBeInTheDocument();
    expect(button("redis.value.edit_item", "big")).toBeDisabled();
    await user.click(button("redis.value.load_full_item", "ok"));
    await waitFor(() => expect(button("redis.value.edit_item", "ok")).toBeEnabled());
    expect(within(table()).getAllByText(t("redis.value.too_long"))).toHaveLength(1);
  });
});
