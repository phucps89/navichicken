import { mockIPC } from "@tauri-apps/api/mocks";
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { KeyEntry, KvOverview, ScanPage_Serialize, ScanRequest_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { KeyBrowser, useKeyScan } from "./KeyBrowser";

const t = i18n.getFixedT("en");

const k = (v: string, type: KeyEntry["key_type"]["t"] = "string"): KeyEntry => ({ key: { t: "utf8", v }, key_type: { t: type } as KeyEntry["key_type"] });
const binary: KeyEntry = { key: { t: "base64", v: btoa("\xff\xfe:\x00k") }, key_type: { t: "string" } };

const overview: KvOverview = {
  mode: "standalone",
  nodes: [{ id: "n1", addr: "cache:6379", primary: true }],
  databases: [
    { index: 0, keys: 1500 },
    { index: 2, keys: 7 },
  ],
  separator: ":",
};

let scans: ScanRequest_Serialize[];
let pages: ScanPage_Serialize[];
/** When set, a scan waits for it before answering. */
let gate: Promise<void> | null;

beforeAll(() => {
  // jsdom lays nothing out: give the key list a height so the virtual list renders rows.
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600);
});

beforeEach(async () => {
  await i18n.changeLanguage("en");
  scans = [];
  pages = [];
  gate = null;
  mockIPC(async (cmd, args) => {
    switch (cmd) {
      case "redis_scan": {
        const { connId, req } = args as { connId: string; req: ScanRequest_Serialize };
        expect(connId).toBe("r1");
        scans.push(req);
        if (gate) await gate;
        return pages.shift() ?? { keys: [], cursor: null };
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

function setup(db = 0, onSelect: (e: KeyEntry) => void = () => {}) {
  function Harness() {
    const scan = useKeyScan("r1", db);
    return <KeyBrowser scan={scan} overview={overview} db={db} selected={null} onSelect={onSelect} onNewKey={() => {}} />;
  }
  return renderWithProviders(<Harness />);
}

const scanButton = () => screen.getByRole("button", { name: t("redis.keys.scan") });
const loadMore = () => screen.queryByRole("button", { name: t("redis.keys.load_more") });
const tree = () => screen.getByRole("tree", { name: t("redis.keys.tree") });

describe("KeyBrowser", () => {
  it("KeyBrowser_never_requests_without_user_action", async () => {
    const user = userEvent.setup();
    setup(2);
    expect(screen.getByText(t("redis.keys.not_scanned"))).toBeInTheDocument();
    // Typing a pattern and picking a type filter send nothing.
    const pattern = screen.getByRole("textbox", { name: t("redis.keys.pattern") });
    expect(pattern).toHaveValue("*");
    await user.clear(pattern);
    await user.type(pattern, "user:*");
    await user.selectOptions(screen.getByRole("combobox", { name: t("redis.keys.type_filter") }), "hash");
    await act(() => new Promise((r) => setTimeout(r, 50)));
    expect(scans).toEqual([]);

    // One click: one scan, a fresh one, with what was typed.
    pages = [{ keys: [k("user:1", "hash")], cursor: "42" }];
    await user.click(scanButton());
    await waitFor(() => expect(scans).toHaveLength(1));
    expect(scans[0]).toEqual({ db: 2, cursor: null, pattern: { t: "utf8", v: "user:*" }, key_type: { t: "hash" }, limit: 1000 });
    expect(await within(tree()).findByRole("treeitem", { name: "user (1)" })).toBeInTheDocument();

    // Enter in the pattern starts a fresh scan (no cursor), again exactly one.
    pages = [{ keys: [k("user:2", "hash")], cursor: "9" }];
    await user.clear(pattern);
    await user.type(pattern, "u*{Enter}");
    await waitFor(() => expect(scans).toHaveLength(2));
    expect(scans[1]).toMatchObject({ cursor: null, pattern: { t: "utf8", v: "u*" } });

    // While a page is loading, more clicks send nothing more: one page per click.
    let open!: () => void;
    gate = new Promise((r) => (open = r));
    await user.click(loadMore()!);
    await waitFor(() => expect(scans).toHaveLength(3));
    expect(loadMore()).toBeDisabled();
    expect(scanButton()).toBeDisabled();
    await user.click(loadMore()!);
    await user.click(scanButton());
    await user.type(pattern, "{Enter}");
    open();
    await waitFor(() => expect(loadMore()).toBeNull());
    expect(scans).toHaveLength(3);
    expect(scans[2]).toMatchObject({ cursor: "9", pattern: { t: "utf8", v: "u*" } });

    // An empty pattern scans without MATCH.
    await user.clear(pattern);
    await user.click(scanButton());
    await waitFor(() => expect(scans).toHaveLength(4));
    expect(scans[3]).toMatchObject({ cursor: null, pattern: null });
  });

  it("KeyBrowser_load_more_continues_cursor_and_dedupes", async () => {
    const user = userEvent.setup();
    const onSelect = vi.fn();
    setup(0, onSelect);
    pages = [
      { keys: [k("a:1"), k("a:2"), binary], cursor: "17" },
      // SCAN may return a key again: a:2 and the binary key repeat, and a:1 comes back spelled as base64.
      // Each counts once (compared by bytes).
      { keys: [k("a:2"), k("a:3", "list"), binary, { key: { t: "base64", v: btoa("a:1") }, key_type: { t: "string" } }], cursor: null },
    ];
    await user.selectOptions(screen.getByRole("combobox", { name: t("redis.keys.type_filter") }), "string");
    await user.click(scanButton());
    expect(await screen.findByText(t("redis.keys.loaded_of", { loaded: 3, total: 1500 }))).toBeInTheDocument();

    // Changing the filters without submitting does not change what "Load more" continues.
    await user.selectOptions(screen.getByRole("combobox", { name: t("redis.keys.type_filter") }), "");
    await user.type(screen.getByRole("textbox", { name: t("redis.keys.pattern") }), "zzz");
    await user.click(loadMore()!);
    expect(await screen.findByText(t("redis.keys.loaded_of", { loaded: 4, total: 1500 }))).toBeInTheDocument();
    expect(scans).toHaveLength(2);
    expect(scans[1]).toEqual({ db: 0, cursor: "17", pattern: { t: "utf8", v: "*" }, key_type: { t: "string" }, limit: 1000 });
    // The scan is finished: no more "Load more".
    expect(loadMore()).toBeNull();
    expect(screen.getByText(t("redis.keys.all_loaded"))).toBeInTheDocument();

    // The tree: folder a with 3 keys, the binary key unsplit at the top level.
    const folder = within(tree()).getByRole("treeitem", { name: "a (3)" });
    expect(folder).toHaveAttribute("aria-expanded", "false");
    await user.click(folder);
    expect(folder).toHaveAttribute("aria-expanded", "true");
    expect(within(tree()).getAllByRole("treeitem").map((r) => r.getAttribute("aria-label"))).toEqual([
      "a (3)",
      "1",
      "2",
      "3",
      '"\\xff\\xfe:\\x00k"',
    ]);

    // Selecting hands back the scan's own entry (its bytes), never one rebuilt from the text.
    await user.click(within(tree()).getByRole("treeitem", { name: '"\\xff\\xfe:\\x00k"' }));
    expect(onSelect).toHaveBeenLastCalledWith(binary);
    expect(onSelect.mock.lastCall![0]).toBe(binary);

    // Keyboard: Left collapses the folder, Right opens it again.
    folder.focus();
    await user.keyboard("{ArrowLeft}");
    expect(folder).toHaveAttribute("aria-expanded", "false");
    await user.keyboard("{ArrowRight}");
    expect(folder).toHaveAttribute("aria-expanded", "true");
    await user.keyboard("{ArrowDown}{Enter}");
    expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ key: { t: "utf8", v: "a:1" } }));
  });

  it("keys that only differ by control characters look different", async () => {
    const user = userEvent.setup();
    setup();
    pages = [{ keys: [k("a\nb"), k("a b"), k('"\\xff"'), { key: { t: "base64", v: "/w==" }, key_type: { t: "string" } }], cursor: null }];
    await user.click(scanButton());
    await within(tree()).findByRole("treeitem", { name: "a b" });
    const labels = within(tree()).getAllByRole("treeitem").map((r) => r.getAttribute("aria-label"));
    expect(labels).toEqual(['"\\"\\\\xff\\""', '"\\xff"', '"a\\nb"', "a b"]);
    expect(within(tree()).getByRole("treeitem", { name: '"a\\nb"' })).toHaveAttribute("title", '"a\\nb"');
  });

  it("shows a failed scan and keeps what was loaded", async () => {
    const user = userEvent.setup();
    setup();
    pages = [{ keys: [k("x")], cursor: "5" }];
    await user.click(scanButton());
    expect(await within(tree()).findByRole("treeitem", { name: "x" })).toBeInTheDocument();
    mockIPC(() => {
      throw { code: "redis.noperm", params: {}, detail: null };
    });
    await user.click(loadMore()!);
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.redis.noperm"));
    expect(within(tree()).getByRole("treeitem", { name: "x" })).toBeInTheDocument();
  });
});
