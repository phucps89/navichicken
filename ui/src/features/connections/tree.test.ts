import { describe, expect, it } from "vitest";
import type { ConnectionView_Serialize, Group_Serialize } from "@/ipc/bindings";
import { buildTree, groupPaths } from "./tree";

const group = (id: string, name: string, parent_id: string | null = null, sort = 0): Group_Serialize => ({
  id,
  name,
  parent_id,
  sort,
});

function conn(id: string, name: string, group_id: string | null, host = "h"): ConnectionView_Serialize {
  return {
    config: {
      id,
      name,
      kind: "MySql",
      group_id,
      environment: "Dev",
      read_only: false,
      endpoint: { Tcp: { host, port: 3306 } },
      auth: { username: null, method: "Password" },
      default_database: null,
      tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
      ssh: null,
      timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
      options: {},
    },
    secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
  };
}

const groups = [group("p", "Production"), group("eu", "EU", "p"), group("s", "Staging", null, 1)];
const conns = [conn("1", "orders", "eu"), conn("2", "billing", "p", "billing.rds.amazonaws.com"), conn("3", "local", null)];

describe("buildTree", () => {
  it("nests groups and puts connections under their group, groups first", () => {
    const tree = buildTree(groups, conns, "");
    expect(tree.map((n) => n.name)).toEqual(["Production", "Staging", "local"]);
    const prod = tree[0]!;
    expect(prod.kind === "group" && prod.children.map((n) => n.name)).toEqual(["EU", "billing"]);
  });

  it("filters by connection name or host and keeps the path to matches", () => {
    const tree = buildTree(groups, conns, "ORD");
    expect(tree.map((n) => n.name)).toEqual(["Production"]);
    const prod = tree[0]!;
    expect(prod.kind === "group" && prod.children.map((n) => n.name)).toEqual(["EU"]);
    expect(buildTree(groups, conns, "rds.amazonaws").map((n) => n.name)).toEqual(["Production"]);
  });

  it("a matching group keeps all of its content", () => {
    const tree = buildTree(groups, conns, "eu");
    const prod = tree[0]!;
    const eu = prod.kind === "group" ? prod.children[0]! : null;
    expect(eu?.kind === "group" && eu.children.map((n) => n.name)).toEqual(["orders"]);
  });

  it("connections of a missing group show at the root", () => {
    expect(buildTree([], [conn("9", "orphan", "gone")], "").map((n) => n.name)).toEqual(["orphan"]);
  });
});

describe("groupPaths", () => {
  it("lists every group with its full path, in tree order", () => {
    expect(groupPaths(groups)).toEqual([
      { id: "p", path: "Production" },
      { id: "eu", path: "Production / EU" },
      { id: "s", path: "Staging" },
    ]);
  });
});
