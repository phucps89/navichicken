import type { KeyEntry } from "@/ipc/bindings";
import { bytesId, bytesToDisplay, displayText } from "./bytes";

/** A folder: keys sharing a prefix up to a separator. `count` is the number of keys anywhere below it. */
export interface FolderNode {
  kind: "folder";
  /** Unique in the tree; what the expanded set holds. */
  id: string;
  name: string;
  count: number;
  /** Folders first, then keys, each sorted by name. */
  children: KeyNode[];
}

/** A key. `entry` is the scan's own entry: act on `entry.key`, never on bytes rebuilt from `name`. */
export interface KeyLeaf {
  kind: "key";
  id: string;
  /** The last segment of a UTF-8 key, as [`displayText`] shows it; a non-UTF-8 key's full display text. */
  name: string;
  entry: KeyEntry;
}

export type KeyNode = FolderNode | KeyLeaf;

/** One row of the visible tree. `depth` is 0 for the top level. */
export interface TreeRow {
  id: string;
  depth: number;
  node: KeyNode;
  /** For a folder: whether its children follow. */
  expanded: boolean;
}

interface FolderBuild {
  id: string;
  name: string;
  folders: Map<string, FolderBuild>;
  keys: KeyLeaf[];
}

const byName = (a: KeyNode, b: KeyNode) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);

function finish(f: FolderBuild): FolderNode {
  const folders = [...f.folders.values()].map(finish).sort(byName);
  const keys = f.keys.sort(byName);
  const count = folders.reduce((n, c) => n + c.count, keys.length);
  return { kind: "folder", id: f.id, name: f.name, count, children: [...folders, ...keys] };
}

/**
 * The key tree: UTF-8 keys split on `sep` into folders (an empty `sep`
 * gives a flat list). Keys that are not UTF-8 are never split: they stay
 * whole leaves at the top level, named as [`bytesToDisplay`] shows them.
 * Segment names are shown as [`displayText`] shows them (escaped in quotes
 * when they hold control characters). A key listed twice (same bytes)
 * counts once. The root is not shown.
 */
export function buildKeyTree(keys: KeyEntry[], sep: string): FolderNode {
  const root: FolderBuild = { id: "", name: "", folders: new Map(), keys: [] };
  const seen = new Set<string>();
  for (const entry of keys) {
    const id = bytesId(entry.key);
    if (seen.has(id)) continue;
    seen.add(id);
    const leafId = `k:${id}`;
    if (entry.key.t !== "utf8") {
      root.keys.push({ kind: "key", id: leafId, name: bytesToDisplay(entry.key), entry });
      continue;
    }
    const segments = sep ? entry.key.v.split(sep) : [entry.key.v];
    const last = segments.pop() ?? "";
    let folder = root;
    for (const [i, name] of segments.entries()) {
      let next = folder.folders.get(name);
      if (!next) {
        // Segments never contain `sep`, so the joined path is unambiguous.
        next = { id: `f:${segments.slice(0, i + 1).join(sep)}`, name: displayText(name), folders: new Map(), keys: [] };
        folder.folders.set(name, next);
      }
      folder = next;
    }
    folder.keys.push({ kind: "key", id: leafId, name: displayText(last), entry });
  }
  return finish(root);
}

/** The rows a tree shows: depth-first, descending only into folders whose id is in `expanded`. */
export function visibleRows(root: FolderNode, expanded: Set<string>): TreeRow[] {
  const rows: TreeRow[] = [];
  const walk = (nodes: KeyNode[], depth: number) => {
    for (const node of nodes) {
      const open = node.kind === "folder" && expanded.has(node.id);
      rows.push({ id: node.id, depth, node, expanded: open });
      if (open) walk(node.children, depth + 1);
    }
  };
  walk(root.children, 0);
  return rows;
}
