import { describe, expect, it } from "vitest";
import type { IpcBytes, KeyEntry, KeyType } from "@/ipc/bindings";
import { buildKeyTree, type KeyNode, visibleRows } from "./keyTree";

const str: KeyType = { t: "string" };
const k = (v: string, key_type: KeyType = str): KeyEntry => ({ key: { t: "utf8", v }, key_type });
const bin = (bytes: number[]): KeyEntry => ({ key: { t: "base64", v: btoa(String.fromCharCode(...bytes)) }, key_type: str });

/** `name/ (count)` for folders, `name` for keys, children indented by two spaces. */
function outline(folder: KeyNode, depth = 0): string[] {
  if (folder.kind === "key") return [];
  return folder.children.flatMap((c) =>
    c.kind === "key" ? [`${"  ".repeat(depth)}${c.name}`] : [`${"  ".repeat(depth)}${c.name}/ (${c.count})`, ...outline(c, depth + 1)],
  );
}

describe("keyTree", () => {
  it("keyTree_groups_by_separator_with_counts", () => {
    const root = buildKeyTree(
      [k("user:2:name"), k("user:1:name"), k("user:1:email"), k("session"), k("user:1"), k("cart:9"), k("a::b")],
      ":",
    );
    expect(root.count).toBe(7);
    expect(outline(root)).toEqual([
      "a/ (1)",
      "  / (1)",
      "    b",
      "cart/ (1)",
      "  9",
      "user/ (4)",
      "  1/ (2)",
      "    email",
      "    name",
      "  2/ (1)",
      "    name",
      "  1",
      "session",
    ]);

    // Only expanded folders show their children; depth counts from the top level.
    const user = root.children.find((c) => c.name === "user")!;
    const one = user.kind === "folder" ? user.children.find((c) => c.kind === "folder" && c.name === "1")! : null;
    expect(visibleRows(root, new Set()).map((r) => [r.node.name, r.depth, r.expanded])).toEqual([
      ["a", 0, false],
      ["cart", 0, false],
      ["user", 0, false],
      ["session", 0, false],
    ]);
    const rows = visibleRows(root, new Set([user.id, one!.id]));
    expect(rows.map((r) => `${r.depth}:${r.node.name}`)).toEqual(["0:a", "0:cart", "0:user", "1:1", "2:email", "2:name", "1:2", "1:1", "0:session"]);
    // The leaf "1" and the folder "1" have different ids; every row id is unique.
    expect(new Set(rows.map((r) => r.id)).size).toBe(rows.length);
    const leaf = rows.find((r) => r.node.kind === "key" && r.node.name === "email")!;
    expect(leaf.node.kind === "key" && leaf.node.entry.key).toEqual({ t: "utf8", v: "user:1:email" });
  });

  it("keyTree_custom_separator", () => {
    expect(outline(buildKeyTree([k("app/cfg/a"), k("app/cfg/b"), k("app:x")], "/"))).toEqual(["app/ (2)", "  cfg/ (2)", "    a", "    b", "app:x"]);
    expect(outline(buildKeyTree([k("a::b::c"), k("a::d"), k("a:e")], "::"))).toEqual(["a/ (2)", "  b/ (1)", "    c", "  d", "a:e"]);
    // No separator: a flat list.
    expect(outline(buildKeyTree([k("b:1"), k("a:2")], ""))).toEqual(["a:2", "b:1"]);
  });

  it("keyTree_keeps_non_utf8_keys_as_leaves", () => {
    const binary = bin([0xff, 0xfe, 0x3a, 0x00, 0x6b]); // b"\xff\xfe:\x00k"
    const root = buildKeyTree([k("x:1"), binary, k("\\xff:y")], ":");
    expect(outline(root)).toEqual(["\\xff/ (1)", "  y", "x/ (1)", "  1", '"\\xff\\xfe:\\x00k"']);
    const leaf = root.children.find((c) => c.kind === "key")!;
    // The leaf carries the scan's own bytes, not bytes rebuilt from its name.
    expect(leaf.kind === "key" && leaf.entry).toBe(binary);
    expect(root.count).toBe(3);
  });

  it("counts a key once even if it is listed twice", () => {
    const key: IpcBytes = { t: "utf8", v: "a:1" };
    const root = buildKeyTree([{ key, key_type: str }, { key: { t: "base64", v: btoa("a:1") }, key_type: str }], ":");
    expect(root.count).toBe(1);
    expect(outline(root)).toEqual(["a/ (1)", "  1"]);
  });

  it("shows segments with control characters escaped", () => {
    const root = buildKeyTree([k("a\u202E:x\ny"), k("a b"), k("a\nb")], ":");
    expect(outline(root)).toEqual(['"a\\xe2\\x80\\xae"/ (1)', '  "x\\ny"', '"a\\nb"', "a b"]);
  });
});
