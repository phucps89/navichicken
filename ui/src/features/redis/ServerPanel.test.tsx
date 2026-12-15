import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { ClientEntry, InfoSection, KvOverview, SlowlogEntry_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { ServerPanel } from "./ServerPanel";

const t = i18n.getFixedT("en");

type Call = { cmd: string; node: string | null; count?: number };
let calls: Call[];

const sections = (node: string | null): InfoSection[] => [
  {
    name: "Server",
    entries: [
      ["redis_version", "7.2.4"],
      ["tcp_port", node === "b" ? "7001" : "6379"],
    ],
  },
  { name: "Clients", entries: [["connected_clients", "2"]] },
];

const clients: ClientEntry[] = [
  {
    fields: [
      ["id", "7"],
      ["addr", "10.0.0.1:5000"],
      ["name", "worker‮"],
      ["cmd", "get"],
    ],
  },
  {
    fields: [
      ["id", "8"],
      ["addr", "10.0.0.2:5001"],
      ["name", ""],
      ["cmd", "client|list"],
    ],
  },
];

const slowlog: SlowlogEntry_Serialize[] = [{ id: 12, timestamp: 1_700_000_000, duration_us: 15_000, args: ["KEYS", "a\nb"], client: "10.0.0.1:5000", client_name: "worker" }];

const standalone: KvOverview = { mode: "standalone", nodes: [{ id: "n1", addr: "cache:6379", primary: true }], databases: [{ index: 0, keys: 3 }], separator: ":" };
const cluster: KvOverview = {
  mode: "cluster",
  nodes: [
    { id: "a", addr: "n1:7000", primary: true },
    { id: "b", addr: "n2:7001", primary: false },
  ],
  databases: [{ index: 0, keys: 9 }],
  separator: ":",
};

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    const node = (a.node as string | null) ?? null;
    switch (cmd) {
      case "redis_server_info":
        calls.push({ cmd, node });
        return sections(node);
      case "redis_client_list":
        calls.push({ cmd, node });
        return clients;
      case "redis_slowlog":
        calls.push({ cmd, node, count: a.count as number });
        return slowlog;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("ServerPanel", () => {
  it("ServerPanel_renders_info_sections_clients_slowlog", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ServerPanel connId="r1" overview={standalone} />);

    // INFO: one collapsible section each.
    const info = await screen.findByRole("region", { name: t("redis.server.info") });
    const server = await within(info).findByRole("button", { name: "Server" });
    expect(server).toHaveAttribute("aria-expanded", "true");
    expect(within(info).getByText("redis_version")).toBeInTheDocument();
    expect(within(info).getByText("7.2.4")).toBeInTheDocument();
    await user.click(server);
    expect(server).toHaveAttribute("aria-expanded", "false");
    expect(within(info).queryByText("redis_version")).toBeNull();
    await user.click(server);

    // The filter keeps matching fields (name or value) and drops empty sections.
    await user.type(within(info).getByRole("searchbox", { name: t("redis.server.filter") }), "PORT");
    expect(within(info).getByText("tcp_port")).toBeInTheDocument();
    expect(within(info).queryByText("redis_version")).toBeNull();
    expect(within(info).queryByRole("button", { name: "Clients" })).toBeNull();
    await user.clear(within(info).getByRole("searchbox", { name: t("redis.server.filter") }));
    await user.type(within(info).getByRole("searchbox", { name: t("redis.server.filter") }), "nothing-matches");
    expect(within(info).getByText(t("redis.server.no_match"))).toBeInTheDocument();

    // Clients: a column per field; text with hidden characters is shown escaped.
    const table = screen.getByRole("table", { name: t("redis.server.clients") });
    expect(within(table).getByRole("columnheader", { name: "addr" })).toBeInTheDocument();
    expect(within(table).getAllByRole("row")).toHaveLength(3);
    expect(within(table).getByText('"worker\\xe2\\x80\\xae"')).toBeInTheDocument();
    expect(within(table).getByText("client|list")).toBeInTheDocument();

    // Slowlog: the last 128 entries.
    const slow = screen.getByRole("table", { name: t("redis.server.slowlog") });
    expect(within(slow).getByText("KEYS \"a\\nb\"")).toBeInTheDocument();
    expect(within(slow).getByText(t("redis.server.duration_us", { us: "15,000" }))).toBeInTheDocument();
    expect(calls.filter((c) => c.cmd === "redis_slowlog")).toEqual([{ cmd: "redis_slowlog", node: null, count: 128 }]);
    expect(calls.every((c) => c.node === null)).toBe(true);

    // Refresh reads all three again.
    await user.click(screen.getByRole("button", { name: t("redis.server.refresh") }));
    await waitFor(() => expect(calls).toHaveLength(6));
    expect(new Set(calls.slice(3).map((c) => c.cmd))).toEqual(new Set(["redis_server_info", "redis_client_list", "redis_slowlog"]));
  });

  it("ServerPanel_cluster_node_picker", async () => {
    const user = userEvent.setup();
    renderWithProviders(<ServerPanel connId="r1" overview={cluster} />);
    const picker = screen.getByRole("combobox", { name: t("redis.server.node") });
    // The first primary is picked at first.
    expect(picker).toHaveValue("a");
    expect(within(picker).getAllByRole("option").map((o) => o.textContent)).toEqual([
      t("redis.server.node_primary", { addr: "n1:7000" }),
      t("redis.server.node_replica", { addr: "n2:7001" }),
    ]);
    await screen.findByText("6379");
    expect(calls.every((c) => c.node === "a")).toBe(true);

    await user.selectOptions(picker, "b");
    expect(await screen.findByText("7001")).toBeInTheDocument();
    for (const cmd of ["redis_server_info", "redis_client_list", "redis_slowlog"]) {
      expect(calls.some((c) => c.cmd === cmd && c.node === "b")).toBe(true);
    }
  });

  it("standalone has no node picker", async () => {
    renderWithProviders(<ServerPanel connId="r1" overview={standalone} />);
    await screen.findByText("6379");
    expect(screen.queryByRole("combobox", { name: t("redis.server.node") })).toBeNull();
  });
});
