import { EditorView } from "@codemirror/view";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { IpcBytes, KvItem, ValueRequest_Serialize } from "@/ipc/bindings";
import { StringViewer } from "./StringViewer";
import { connection, giveElementsHeight, latin1, mockRedis, redisKey, renderViewer, t, utf8 } from "./testing";

beforeAll(giveElementsHeight);
beforeEach(() => i18n.changeLanguage("en"));

/** Answers `String { full }` with `preview` (or `full` when asked for the whole value). */
function strings(preview: KvItem, full?: KvItem | (() => never)) {
  return mockRedis((req: ValueRequest_Serialize) => {
    if (req.t !== "string") throw new Error(`unexpected ${req.t}`);
    if (!req.v.full) return { t: "string", v: { value: preview } };
    if (typeof full === "function") return full();
    return { t: "string", v: { value: full ?? preview } };
  });
}

const item = (bytes: IpcBytes, len?: number): KvItem => ({ bytes, len: len ?? (bytes.t === "utf8" ? new TextEncoder().encode(bytes.v).length : atob(bytes.v).length) });

const valueBox = () => screen.getByRole("textbox", { name: t("redis.value.value") });
const save = () => screen.getByRole("button", { name: t("redis.value.save") });
const tab = (name: "text" | "json" | "hex") => screen.getByRole("tab", { name: t(`redis.value.view.${name}`) });
const jsonEditor = () => EditorView.findFromDOM(document.querySelector(".cm-content") as HTMLElement)!;

function setup() {
  renderViewer(<StringViewer connection={connection} db={2} redisKey={redisKey} />);
}

describe("StringViewer", () => {
  it("StringViewer_switches_text_json_hex_and_disables_edit_when_truncated", async () => {
    const json = '{"a":12345678901234567890,"b":[1,{}]}';
    const calls = strings(item(utf8(json)));
    const user = userEvent.setup();
    setup();
    expect(await screen.findByDisplayValue(json)).toBe(valueBox());
    expect(save()).toBeDisabled();

    // JSON: pretty-printed for reading, every literal kept as written (no number rounding).
    await user.click(tab("json"));
    expect(jsonEditor().state.doc.toString()).toBe('{\n  "a": 12345678901234567890,\n  "b": [\n    1,\n    {}\n  ]\n}');
    expect(screen.getByText(t("redis.value.json_hint"))).toBeInTheDocument();
    expect(save()).toBeDisabled();

    // Hex: offsets, bytes and ASCII; read-only.
    await user.click(tab("hex"));
    const hex = screen.getByRole("table", { name: t("redis.value.hex.table") });
    expect(within(hex).getByText("00000000")).toBeInTheDocument();
    expect(within(hex).getByText('{"a":12345678901')).toBeInTheDocument();
    expect(save()).toBeDisabled();

    // Back to text: the value is untouched, nothing to save.
    await user.click(tab("text"));
    expect(valueBox()).toHaveValue(json);
    expect(save()).toBeDisabled();

    // An edit in JSON mode saves exactly the editor's text, never a re-serialised form.
    await user.click(tab("json"));
    const view = jsonEditor();
    act(() => view.dispatch({ changes: { from: view.state.doc.length, insert: "\n" }, userEvent: "input.type" }));
    const edited = view.state.doc.toString();
    await user.click(save());
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]).toMatchObject({ db: 2, op: { t: "set_string", v: { key: redisKey, value: utf8(edited), keep_ttl: true } } });
  });

  it("a text preview is read-only until the full value is loaded", async () => {
    const calls = strings(item(utf8("x".repeat(10)), 100_000), item(utf8("x".repeat(100_000))));
    const user = userEvent.setup();
    setup();
    expect(await screen.findByText(t("redis.value.preview", { shown: 10, total: 100_000 }))).toBeInTheDocument();
    expect(valueBox()).toHaveAttribute("readonly");
    expect(save()).toBeDisabled();
    await user.type(valueBox(), "y");
    expect(valueBox()).toHaveValue("x".repeat(10));

    await user.click(screen.getByRole("button", { name: t("redis.value.load_full_value") }));
    await waitFor(() => expect(valueBox()).toHaveValue("x".repeat(100_000)));
    expect(calls.reads.map((r) => r.req)).toEqual([
      { t: "string", v: { full: false } },
      { t: "string", v: { full: true } },
    ]);
    expect(valueBox()).not.toHaveAttribute("readonly");
    expect(screen.queryByText(t("redis.value.preview", { shown: 10, total: 100_000 }))).toBeNull();
  });

  it("a full load over 64 MiB shows run.cell_too_large and keeps the preview read-only", async () => {
    strings(item(utf8("abc"), 70_000_000), () => {
      throw { code: "run.cell_too_large", params: { len: "70000000" }, detail: null };
    });
    const user = userEvent.setup();
    setup();
    await user.click(await screen.findByRole("button", { name: t("redis.value.load_full_value") }));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.run.cell_too_large", { len: "70000000" }));
    expect(valueBox()).toHaveAttribute("readonly");
    expect(save()).toBeDisabled();
  });

  it("StringViewer_binary_preview_over_1k_needs_load_full", async () => {
    const prefix = String.fromCharCode(...Array.from({ length: 1024 }, (_, i) => (i % 2 ? 0xff : 0x41)));
    const whole = prefix + "\xfe".repeat(976);
    const calls = strings(item(latin1(prefix), 2000), item(latin1(whole)));
    const user = userEvent.setup();
    setup();
    expect(await screen.findByText(t("redis.value.preview", { shown: 1024, total: 2000 }))).toBeInTheDocument();
    // Not UTF-8: shown escaped, read-only.
    expect(valueBox()).toHaveValue("A\\xff".repeat(512));
    expect(valueBox()).toHaveAttribute("readonly");
    expect(save()).toBeDisabled();

    await user.click(screen.getByRole("button", { name: t("redis.value.load_full_value") }));
    await waitFor(() => expect(valueBox()).not.toHaveAttribute("readonly"));
    expect(calls.reads.at(-1)!.req).toEqual({ t: "string", v: { full: true } });
    expect(screen.getByRole("combobox", { name: t("redis.value.mode_of", { field: t("redis.value.value") }) })).toHaveValue("escaped");

    // An edit keeps every other byte.
    await user.type(valueBox(), "\\x00");
    await user.click(save());
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toEqual({ t: "set_string", v: { key: redisKey, value: latin1(whole + "\x00"), keep_ttl: true } });
  });

  it('a value with "\\r\\n" opens escaped and keeps its bytes when text is appended', async () => {
    const calls = strings(item(utf8("line1\r\nline2")));
    const user = userEvent.setup();
    setup();
    expect(await screen.findByDisplayValue("line1\\r\\nline2")).toBe(valueBox());
    await user.type(valueBox(), "!");
    await user.click(save());
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toMatchObject({ t: "set_string", v: { value: utf8("line1\r\nline2!") } });
  });

  it("multi-line text edits as text; switching the input mode alone changes nothing", async () => {
    strings(item(utf8('"quoted"\n\tindented')));
    const user = userEvent.setup();
    setup();
    // (Display-value queries collapse whitespace: compare the value itself.)
    await waitFor(() => expect(valueBox()).toHaveValue('"quoted"\n\tindented'));
    const mode = screen.getByRole("combobox", { name: t("redis.value.mode_of", { field: t("redis.value.value") }) });
    await user.selectOptions(mode, "escaped");
    expect(valueBox()).toHaveValue('\\"quoted\\"\\n\\tindented');
    expect(save()).toBeDisabled();
    await user.selectOptions(mode, "text");
    expect(valueBox()).toHaveValue('"quoted"\n\tindented');
    expect(save()).toBeDisabled();
  });

  it("invalid JSON is shown as it is and can be saved as text", async () => {
    const calls = strings(item(utf8("{not json")));
    const user = userEvent.setup();
    setup();
    await screen.findByDisplayValue("{not json");
    await user.click(tab("json"));
    expect(screen.getByText(t("redis.value.json_invalid"))).toBeInTheDocument();
    const view = jsonEditor();
    expect(view.state.doc.toString()).toBe("{not json");
    act(() => view.dispatch({ changes: { from: view.state.doc.length, insert: "}" } }));
    await user.click(save());
    await waitFor(() => expect(calls.applies).toHaveLength(1));
    expect(calls.applies[0]!.op).toMatchObject({ t: "set_string", v: { value: utf8("{not json}") } });
  });
});
