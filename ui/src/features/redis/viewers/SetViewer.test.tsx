import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ValueRequest_Serialize } from "@/ipc/bindings";
import { SetViewer } from "./SetViewer";
import { connection, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeEach(() => i18n.changeLanguage("en"));

/** b"\xff\x00m": not UTF-8. */
const binMember = latin1("\xff\x00m");
const newlineMember = utf8("line\nbreak");

function sets() {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t !== "set") throw new Error(`unexpected ${req.t}`);
    return {
      t: "set",
      v: {
        members: [
          { bytes: utf8("plain"), len: 5 },
          { bytes: binMember, len: 3 },
          { bytes: newlineMember, len: 10 },
          { bytes: utf8("cut"), len: 90_000 },
        ],
        cursor: null,
      },
    };
  });
}

const table = () => screen.getByRole("table", { name: t("redis.value.set.table") });
const button = (key: string, name: string) => screen.getByRole("button", { name: t(key, { name }) });
const memberBox = (dialog: HTMLElement) => within(dialog).getByRole("textbox", { name: t("redis.value.set.member") });
const modeOf = (dialog: HTMLElement) => within(dialog).getByRole("combobox", { name: t("redis.value.mode_of", { field: t("redis.value.set.member") }) });

describe("SetViewer", () => {
  it("SetViewer_replaces_member", async () => {
    const calls = sets();
    const user = userEvent.setup();
    renderViewer(<SetViewer connection={connection} db={0} redisKey={redisKey} />);
    expect(await within(table()).findByText('"\\xff\\x00m"')).toBeInTheDocument();
    expect(calls.reads[0]!.req).toEqual({ t: "set", v: { cursor: null, count: 100, pattern: null } });

    // A non-UTF-8 member opens escaped; the replace names the old member by its own bytes.
    await user.click(button("redis.value.edit_item", '"\\xff\\x00m"'));
    let dialog = await screen.findByRole("dialog", { name: t("redis.value.set.edit_title") });
    expect(modeOf(dialog)).toHaveValue("escaped");
    expect(memberBox(dialog)).toHaveValue("\\xff\\x00m");
    expect(within(dialog).getByRole("button", { name: t("redis.value.save") })).toBeDisabled();
    await user.type(memberBox(dialog), "2");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toEqual({ t: "set_replace", v: { key: redisKey, old: binMember, new: latin1("\xff\x00m2") } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // A member holding a newline keeps it (an <input> would strip it in text mode).
    await user.click(button("redis.value.edit_item", '"line\\nbreak"'));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.set.edit_title") });
    expect(memberBox(dialog)).toHaveValue("line\\nbreak");
    await user.type(memberBox(dialog), "!");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(2));
    expect(calls.applies[1]!.op).toEqual({ t: "set_replace", v: { key: redisKey, old: newlineMember, new: utf8("line\nbreak!") } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Delete and add.
    await user.click(button("redis.value.delete_item", "plain"));
    await waitFor(() => expect(calls.applies).toHaveLength(3));
    expect(calls.applies[2]!.op).toEqual({ t: "set_rem", v: { key: redisKey, members: [utf8("plain")] } });
    await user.click(screen.getByRole("button", { name: t("redis.value.set.add") }));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.set.add_title") });
    await user.type(memberBox(dialog), "fresh");
    await user.click(within(dialog).getByRole("button", { name: t("redis.value.save") }));
    await waitFor(() => expect(calls.applies).toHaveLength(4));
    expect(calls.applies[3]!.op).toEqual({ t: "set_add", v: { key: redisKey, members: [utf8("fresh")] } });

    // A member cut to a preview is read-only.
    expect(button("redis.value.edit_item", "cut")).toBeDisabled();
    expect(button("redis.value.delete_item", "cut")).toBeDisabled();
  });
});
