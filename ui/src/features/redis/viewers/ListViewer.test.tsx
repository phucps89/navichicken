import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { GatedOutcome_Serialize, KvReply, ValueRequest_Serialize } from "@/ipc/bindings";
import { ListViewer } from "./ListViewer";
import { type Apply, connection, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeEach(() => i18n.changeLanguage("en"));

/** b"\xff\x01": not UTF-8. */
const binElement = latin1("\xff\x01");

function lists(apply?: (a: Apply) => GatedOutcome_Serialize<KvReply>) {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t !== "list") throw new Error(`unexpected ${req.t}`);
    const start = req.v.start;
    if (start === 0) {
      return {
        t: "list",
        v: {
          start: 0,
          items: [
            { bytes: utf8("a"), len: 1 },
            { bytes: binElement, len: 2 },
            { bytes: utf8("cut"), len: 80_000 },
          ],
          total: 250,
        },
      };
    }
    return { t: "list", v: { start, items: [{ bytes: utf8(`at ${start}`), len: 3 + String(start).length }], total: 250 } };
  }, apply);
}

const table = () => screen.getByRole("table", { name: t("redis.value.list.table") });

describe("ListViewer", () => {
  it("ListViewer_sends_expected_value_with_index", async () => {
    const calls = lists();
    const user = userEvent.setup();
    renderViewer(<ListViewer connection={connection} db={0} redisKey={redisKey} />);
    expect(await within(table()).findByText('"\\xff\\x01"')).toBeInTheDocument();
    expect(calls.reads[0]!.req).toEqual({ t: "list", v: { start: 0, count: 100 } });

    // Edit element 1: its shown bytes go along as `expected`.
    await user.click(screen.getByRole("button", { name: t("redis.value.list.edit", { index: 1 }) }));
    const dialog = await screen.findByRole("dialog", { name: t("redis.value.list.edit_title", { index: 1 }) });
    const value = within(dialog).getByRole("textbox", { name: t("redis.value.value") });
    expect(value).toHaveValue("\\xff\\x01");
    await user.type(value, "\\x02");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toEqual({ t: "list_set", v: { key: redisKey, index: 1, expected: binElement, value: latin1("\xff\x01\x02") } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Remove sends the index and the shown value.
    await user.click(screen.getByRole("button", { name: t("redis.value.list.remove", { index: 0 }) }));
    await waitFor(() => expect(calls.applies).toHaveLength(2));
    expect(calls.applies[1]!.op).toEqual({ t: "list_remove_at", v: { key: redisKey, index: 0, expected: utf8("a") } });

    // An element cut to a preview cannot be the `expected` of an edit.
    expect(screen.getByRole("button", { name: t("redis.value.list.edit", { index: 2 }) })).toBeDisabled();
    expect(screen.getByRole("button", { name: t("redis.value.list.remove", { index: 2 }) })).toBeDisabled();

    // Windows of 100: next, and jump to an index.
    await user.click(screen.getByRole("button", { name: t("redis.value.next") }));
    expect(await within(table()).findByText("at 100")).toBeInTheDocument();
    expect(calls.reads.at(-1)!.req).toEqual({ t: "list", v: { start: 100, count: 100 } });
    await user.type(screen.getByRole("textbox", { name: t("redis.value.list.jump") }), "200");
    await user.click(screen.getByRole("button", { name: t("redis.value.list.go") }));
    expect(await within(table()).findByText("at 200")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("redis.value.list.edit", { index: 200 }) })).toBeEnabled();

    // Push to the tail.
    await user.click(screen.getByRole("button", { name: t("redis.value.list.push_tail") }));
    const push = await screen.findByRole("dialog", { name: t("redis.value.list.push_tail") });
    await user.type(within(push).getByRole("textbox", { name: t("redis.value.value") }), "z");
    await user.click(within(push).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(3));
    expect(calls.applies[2]!.op).toEqual({ t: "list_push", v: { key: redisKey, values: [utf8("z")], head: false } });
  });

  it("redis.list_changed asks to reload, and never retries by itself", async () => {
    const calls = lists(() => {
      throw { code: "redis.list_changed", params: {}, detail: null };
    });
    const user = userEvent.setup();
    renderViewer(<ListViewer connection={connection} db={0} redisKey={redisKey} />);
    await user.click(await screen.findByRole("button", { name: t("redis.value.list.remove", { index: 0 }) }));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.redis.list_changed"));
    expect(calls.applies).toHaveLength(1);
    const reads = calls.reads.length;
    await user.click(screen.getByRole("button", { name: t("redis.value.reload") }));
    await waitFor(() => expect(calls.reads.length).toBe(reads + 1));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(calls.applies).toHaveLength(1);
  });
});
