import type { ConnectionView_Serialize, Group_Serialize } from "@/ipc/bindings";
import { fold, foldedIncludes } from "@/lib/fold";

export type TreeNode =
  | { kind: "group"; id: string; name: string; group: Group_Serialize; children: TreeNode[] }
  | { kind: "connection"; id: string; name: string; connection: ConnectionView_Serialize };

const byOrder = (a: Group_Serialize, b: Group_Serialize) => a.sort - b.sort || a.name.localeCompare(b.name);
const byName = (a: ConnectionView_Serialize, b: ConnectionView_Serialize) =>
  a.config.name.localeCompare(b.config.name);

function host(c: ConnectionView_Serialize): string {
  const e = c.config.endpoint;
  return e.Tcp?.host ?? e.Uri?.uri ?? e.UnixSocket?.path ?? "";
}

function matches(c: ConnectionView_Serialize, needle: string): boolean {
  return foldedIncludes(c.config.name, needle) || foldedIncludes(host(c), needle);
}

/**
 * Groups (nested) then connections, each level sorted. With a filter, only
 * connections whose name or host contains it (ignoring case and diacritics),
 * or that `hasMatchingObjects`, are kept, with the groups leading to them; a
 * group whose own name matches keeps everything inside it. Connections of a
 * group that no longer exists are shown at the root.
 */
export function buildTree(
  groups: Group_Serialize[],
  connections: ConnectionView_Serialize[],
  filter: string,
  hasMatchingObjects: (connId: string) => boolean = () => false,
): TreeNode[] {
  const needle = fold(filter.trim());
  const known = new Set(groups.map((g) => g.id));
  const parentOf = (g: Group_Serialize) => (g.parent_id && known.has(g.parent_id) ? g.parent_id : null);
  const groupOf = (c: ConnectionView_Serialize) =>
    c.config.group_id && known.has(c.config.group_id) ? c.config.group_id : null;

  const level = (parent: string | null, keepAll: boolean): TreeNode[] => {
    const subgroups: TreeNode[] = groups
      .filter((g) => parentOf(g) === parent)
      .sort(byOrder)
      .flatMap((g) => {
        const all = keepAll || (needle !== "" && foldedIncludes(g.name, needle));
        const children = level(g.id, all);
        if (needle && !all && children.length === 0) return [];
        return [{ kind: "group" as const, id: g.id, name: g.name, group: g, children }];
      });
    const conns: TreeNode[] = connections
      .filter((c) => groupOf(c) === parent && (keepAll || !needle || matches(c, needle) || hasMatchingObjects(c.config.id)))
      .sort(byName)
      .map((c) => ({ kind: "connection" as const, id: c.config.id, name: c.config.name, connection: c }));
    return [...subgroups, ...conns];
  };
  return level(null, false);
}

/** Every group with its full `A / B / C` path, in tree order (for pickers). */
export function groupPaths(groups: Group_Serialize[]): { id: string; path: string }[] {
  const out: { id: string; path: string }[] = [];
  const walk = (nodes: TreeNode[], prefix: string) => {
    for (const n of nodes) {
      if (n.kind !== "group") continue;
      const path = prefix ? `${prefix} / ${n.name}` : n.name;
      out.push({ id: n.id, path });
      walk(n.children, path);
    }
  };
  walk(buildTree(groups, [], ""), "");
  return out;
}
