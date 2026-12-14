import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ValueRequest_Serialize } from "@/ipc/bindings";
import { ZSetViewer } from "./ZSetViewer";
import { connection, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeEach(() => i18n.changeLanguage("en"));

/** b"\xfem": not UTF-8. */
const binMember = latin1("\xfem");

function zsets() {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t !== "zset") throw new Error(`unexpected ${req.t}`);
    const items = [
      { member: { bytes: utf8("m1"), len: 2 }, score: "1.5" },
      { member: { bytes: binMember, len: 2 }, score: "inf" },
      { member: { bytes: utf8("big"), len: 3 }, score: "12345678901234567890" },
    ];
    return { t: "zset", v: { start: req.v.start, items: req.v.rev ? [...items].reverse() : items, total: 3 } };
  });
}

const table = () => screen.getByRole("table", { name: t("redis.value.zset.table") });
const button = (key: string, name: string) => screen.getByRole("button", { name: t(key, { name }) });

describe("ZSetViewer", () => {
  it("ZSetViewer_edits_score_as_string", async () => {
    const calls = zsets();
    const user = userEvent.setup();
    renderViewer(<ZSetViewer connection={connection} db={0} redisKey={redisKey} />);
    // Scores are Redis's own text, never parsed into a JS number.
    expect(await within(table()).findByText("12345678901234567890")).toBeInTheDocument();
    expect(within(table()).getByText("inf")).toBeInTheDocument();
    expect(calls.reads[0]!.req).toEqual({ t: "zset", v: { start: 0, count: 100, rev: false } });

    await user.click(button("redis.value.zset.edit_score", "m1"));
    let dialog = await screen.findByRole("dialog", { name: t("redis.value.zset.edit_score", { name: "m1" }) });
    const score = within(dialog).getByRole("textbox", { name: t("redis.value.zset.score") });
    expect(score).toHaveValue("1.5");
    const saveIn = (d: HTMLElement) => within(d).getByRole("button", { name: t("redis.value.save") });
    expect(saveIn(dialog)).toBeDisabled();
    await user.clear(score);
    await user.type(score, "abc");
    expect(within(dialog).getByText(t("redis.value.zset.score_invalid"))).toBeInTheDocument();
    expect(saveIn(dialog)).toBeDisabled();
    await user.clear(score);
    await user.type(score, "0.1000000000000000055511151231257827");
    await user.click(saveIn(dialog));
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toEqual({ t: "zadd", v: { key: redisKey, member: utf8("m1"), score: "0.1000000000000000055511151231257827" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // -inf and exponents are accepted as typed.
    await user.click(button("redis.value.zset.edit_score", '"\\xfem"'));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.zset.edit_score", { name: '"\\xfem"' }) });
    await user.clear(within(dialog).getByRole("textbox", { name: t("redis.value.zset.score") }));
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.zset.score") }), "-inf");
    await user.click(saveIn(dialog));
    await waitFor(() => expect(calls.applies).toHaveLength(2));
    expect(calls.applies[1]!.op).toEqual({ t: "zadd", v: { key: redisKey, member: binMember, score: "-inf" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Renaming keeps the score exactly as Redis returned it.
    await user.click(button("redis.value.zset.rename", '"\\xfem"'));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.zset.rename", { name: '"\\xfem"' }) });
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.zset.member") }), "2");
    await user.click(saveIn(dialog));
    await waitFor(() => expect(calls.applies).toHaveLength(3));
    expect(calls.applies[2]!.op).toEqual({ t: "zreplace", v: { key: redisKey, old: binMember, new: latin1("\xfem2"), score: "inf" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // Add, remove, and descending order.
    await user.click(screen.getByRole("button", { name: t("redis.value.zset.add") }));
    dialog = await screen.findByRole("dialog", { name: t("redis.value.zset.add_title") });
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.zset.member") }), "n");
    await user.type(within(dialog).getByRole("textbox", { name: t("redis.value.zset.score") }), "+inf");
    await user.click(saveIn(dialog));
    await waitFor(() => expect(calls.applies).toHaveLength(4));
    expect(calls.applies[3]!.op).toEqual({ t: "zadd", v: { key: redisKey, member: utf8("n"), score: "+inf" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    await user.click(button("redis.value.delete_item", "big"));
    await waitFor(() => expect(calls.applies).toHaveLength(5));
    expect(calls.applies[4]!.op).toEqual({ t: "zrem", v: { key: redisKey, members: [utf8("big")] } });

    await user.selectOptions(screen.getByRole("combobox", { name: t("redis.value.zset.order") }), "desc");
    await waitFor(() => expect(calls.reads.at(-1)!.req).toEqual({ t: "zset", v: { start: 0, count: 100, rev: true } }));
  });
});
