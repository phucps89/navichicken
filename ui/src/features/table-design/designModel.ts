/**
 * Edits of a table draft. Pure: no input is changed, and an edit that does
 * nothing returns its input. Element ids are kept through renames and
 * restores, so the backend's diff reads a rename as a rename.
 */
import type {
  Check_Serialize as Check,
  Column_Serialize as Column,
  ElementKind,
  ForeignKey_Serialize as ForeignKey,
  Index_Serialize as Index,
  PrimaryKey_Serialize as PrimaryKey,
  Table_Serialize as Table,
  TableOptions_Serialize as TableOptions,
  TableRef_Serialize as TableRef,
  ValidationIssue,
} from "@/ipc/bindings";
import type { TableDesignState } from "./designTabState";

type ListKey = "columns" | "indexes" | "foreign_keys" | "checks";
type Element<K extends ListKey> = Table[K][number];

/** The same form as `ElementId::new`: a UUID v4 without dashes. */
export const newElementId = (): string => crypto.randomUUID().replaceAll("-", "");

/** Has attributes no renderer can reproduce. */
export const isReadOnly = (element: { unsupported: string[] }): boolean => element.unsupported.length > 0;

export const isReadOnlyColumn = (c: Column): boolean => c.generated !== null;

function append<K extends ListKey>(draft: Table, key: K, element: Element<K>): { draft: Table; id: string } {
  return { draft: { ...draft, [key]: [...draft[key], element] }, id: element.id };
}

function update<K extends ListKey>(draft: Table, key: K, id: string, patch: Partial<Element<K>>): Table {
  const list: Element<K>[] = draft[key];
  const old = list.find((e) => e.id === id);
  if (!old || isReadOnly(old)) return draft;
  return { ...draft, [key]: list.map((e) => (e === old ? { ...old, ...patch, id } : e)) };
}

function remove(draft: Table, key: ListKey, id: string): Table {
  const list: Element<ListKey>[] = draft[key];
  // Read-only elements may be dropped: that loses no attribute.
  if (!list.some((e) => e.id === id)) return draft;
  return { ...draft, [key]: list.filter((e) => e.id !== id) };
}

// Column references: keys name their columns, so they follow a rename.
type Rename = (name: string) => string;

const sameTable = (a: TableRef, b: TableRef) => a.database === b.database && a.schema === b.schema && a.name === b.name;

const pkRefs = (pk: PrimaryKey, f: Rename): PrimaryKey => ({ ...pk, columns: pk.columns.map(f) });

const indexRefs = (i: Index, f: Rename): Index => ({
  ...i,
  parts: i.parts.map((p) => (p.column === null ? p : { ...p, column: f(p.column) })),
});

const fkRefs = (fk: ForeignKey, f: Rename, table: TableRef): ForeignKey => ({
  ...fk,
  columns: fk.columns.map(f),
  ref_columns: sameTable(fk.ref_table, table) ? fk.ref_columns.map(f) : fk.ref_columns,
});

const isReferenced = (t: Table, name: string): boolean =>
  (t.primary_key?.columns.includes(name) ?? false) ||
  t.indexes.some((i) => i.parts.some((p) => p.column === name)) ||
  t.foreign_keys.some((fk) => fk.columns.includes(name) || (sameTable(fk.ref_table, t.table) && fk.ref_columns.includes(name)));

/** Original name -> draft name of the renamed columns, applied all at once (swaps). */
function renames(original: Table, draft: Table): Rename {
  const now = new Map(draft.columns.map((c) => [c.id, c.name]));
  const map = new Map(original.columns.map((c) => [c.name, now.get(c.id) ?? c.name]));
  return (name) => map.get(name) ?? name;
}

/**
 * After a new table was renamed from `from`, its self-referencing keys follow.
 * Call with the whole new name, not per keystroke: a half-typed one may be
 * another table's.
 */
export function followTableRename(draft: Table, from: string): Table {
  const old = { ...draft.table, name: from };
  if (!from || from === draft.table.name || !draft.foreign_keys.some((fk) => sameTable(fk.ref_table, old))) return draft;
  return {
    ...draft,
    foreign_keys: draft.foreign_keys.map((fk) => (sameTable(fk.ref_table, old) ? { ...fk, ref_table: draft.table } : fk)),
  };
}

export function addColumn(draft: Table, afterId?: string): { draft: Table; id: string } {
  const id = newElementId();
  const column: Column = {
    id,
    name: "",
    data_type: "",
    nullable: true,
    default: null,
    auto_increment: false,
    identity: null,
    comment: null,
    charset: null,
    collation: null,
    generated: null,
    on_update: null,
    unsupported: [],
  };
  const after = draft.columns.findIndex((c) => c.id === afterId);
  const at = after < 0 ? draft.columns.length : after + 1;
  return { draft: { ...draft, columns: draft.columns.toSpliced(at, 0, column) }, id };
}

/**
 * A new name is carried into the keys (never into CHECK text), so pass whole
 * names (on blur), not keystrokes. A rename that would leave two columns
 * sharing a name that keys use, or a key column without a name, is refused:
 * afterwards nothing could tell which column a key means.
 */
export function updateColumn(draft: Table, id: string, patch: Partial<Column>): Table {
  const next = update(draft, "columns", id, patch);
  const from = draft.columns.find((c) => c.id === id)?.name;
  const to = patch.name;
  if (next === draft || from === undefined || to === undefined || to === from) return next;
  const clash = to !== "" && draft.columns.some((c) => c.id !== id && c.name === to);
  const used = isReferenced(draft, from);
  if ((used && (to === "" || clash)) || (clash && isReferenced(draft, to))) return draft;
  if (!used) return next;
  const f: Rename = (name) => (name === from ? to : name);
  return {
    ...next,
    primary_key: next.primary_key && pkRefs(next.primary_key, f),
    indexes: next.indexes.map((i) => indexRefs(i, f)),
    foreign_keys: next.foreign_keys.map((fk) => fkRefs(fk, f, next.table)),
  };
}

export function moveColumn(draft: Table, id: string, dir: "up" | "down"): Table {
  const from = draft.columns.findIndex((c) => c.id === id);
  const to = from + (dir === "up" ? -1 : 1);
  const column = draft.columns[from];
  if (!column || to < 0 || to >= draft.columns.length) return draft;
  return { ...draft, columns: draft.columns.toSpliced(from, 1).toSpliced(to, 0, column) };
}

/** Keys that name the column are left for validation to flag. */
export const removeColumn = (draft: Table, id: string): Table => remove(draft, "columns", id);

// A key may only name a column that has a name of its own.
const keyName = (draft: Table, columnId: string): string | null => {
  const name = draft.columns.find((c) => c.id === columnId)?.name;
  return name && draft.columns.filter((c) => c.name === name).length === 1 ? name : null;
};

function writePrimaryKey(draft: Table, columns: string[]): Table {
  const old = draft.primary_key;
  if (old && isReadOnly(old)) return draft;
  if (columns.length === 0) return old ? { ...draft, primary_key: null } : draft;
  const key = old ?? { id: newElementId(), name: null, columns: [], unsupported: [] };
  return { ...draft, primary_key: { ...key, columns } };
}

/** `null` or `[]` clears it. Refused for a column without a name of its own. */
export function setPrimaryKey(draft: Table, columnIds: string[] | null): Table {
  const names = (columnIds ?? []).map((id) => keyName(draft, id));
  return names.every((n) => n !== null) ? writePrimaryKey(draft, names) : draft;
}

/** Appends the column to the key, or takes it out. */
export function togglePrimaryKeyColumn(draft: Table, columnId: string): Table {
  const name = draft.columns.find((c) => c.id === columnId)?.name;
  const columns = draft.primary_key?.columns ?? [];
  if (name && columns.includes(name)) return writePrimaryKey(draft, columns.filter((n) => n !== name));
  const added = keyName(draft, columnId);
  return added === null ? draft : writePrimaryKey(draft, [...columns, added]);
}

export const addIndex = (draft: Table) =>
  append(draft, "indexes", {
    id: newElementId(),
    name: "",
    parts: [],
    unique: false,
    method: null,
    is_constraint: false,
    predicate: null,
    unsupported: [],
  });
export const updateIndex = (draft: Table, id: string, patch: Partial<Index>): Table => update(draft, "indexes", id, patch);
export const removeIndex = (draft: Table, id: string): Table => remove(draft, "indexes", id);

export const addForeignKey = (draft: Table) =>
  append(draft, "foreign_keys", {
    id: newElementId(),
    name: "",
    columns: [],
    ref_table: { ...draft.table, name: "" },
    ref_columns: [],
    // The server's default, so that a reload does not differ.
    on_delete: "no_action",
    on_update: "no_action",
    unsupported: [],
  });
export const updateForeignKey = (draft: Table, id: string, patch: Partial<ForeignKey>): Table =>
  update(draft, "foreign_keys", id, patch);
export const removeForeignKey = (draft: Table, id: string): Table => remove(draft, "foreign_keys", id);

export const addCheck = (draft: Table) =>
  append(draft, "checks", { id: newElementId(), name: "", expression: "", unsupported: [] });
export const updateCheck = (draft: Table, id: string, patch: Partial<Check>): Table => update(draft, "checks", id, patch);
export const removeCheck = (draft: Table, id: string): Table => remove(draft, "checks", id);

export const setOptions = (draft: Table, patch: Partial<TableOptions>): Table => ({
  ...draft,
  options: { ...draft.options, ...patch },
});

/** Discards every pending change; a new table becomes an empty one. */
export function resetDraft(state: TableDesignState): TableDesignState {
  const { draft, original } = state;
  const empty: Table = {
    ...draft,
    columns: [],
    primary_key: null,
    indexes: [],
    foreign_keys: [],
    checks: [],
    options: {
      engine: null,
      charset: null,
      collation: null,
      comment: null,
      auto_increment: null,
      tablespace: null,
      partition: null,
    },
  };
  return { ...state, draft: original ?? empty, convertCharset: null, expressionDefaults: [] };
}

function equal(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || !a || !b) return false;
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every((k) => equal((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]))
  );
}

/** The ids outside the longest run that kept its relative order. */
function moved(original: Column[], draft: Column[]): string[] {
  const was = new Map(original.map((c, i) => [c.id, i]));
  const kept = draft.filter((c) => was.has(c.id));
  const runs: string[][] = [];
  kept.forEach((c, i) => {
    let best: string[] = [];
    kept.slice(0, i).forEach((p, j) => {
      if (was.get(p.id)! < was.get(c.id)! && runs[j]!.length > best.length) best = runs[j]!;
    });
    runs.push([...best, c.id]);
  });
  const stayed = new Set(runs.reduce<string[]>((a, b) => (b.length > a.length ? b : a), []));
  return kept.filter((c) => !stayed.has(c.id)).map((c) => c.id);
}

type Mark = "new" | "renamed" | "changed";

/** By element id; an unchanged element has no mark. A key that only follows a column rename is unchanged. */
export function elementMarks(original: Table | null, draft: Table): Map<string, Mark> {
  const marks = new Map<string, Mark>();
  const f = original ? renames(original, draft) : (name: string) => name;
  const mark = <T extends { id: string }>(was: T[], now: T[], follow: (e: T) => T = (e) => e) => {
    const byId = new Map(was.map((e) => [e.id, e]));
    for (const element of now) {
      const old = byId.get(element.id);
      if (!old) marks.set(element.id, "new");
      else if ((old as { name?: string | null }).name !== (element as { name?: string | null }).name)
        marks.set(element.id, "renamed");
      else if (!equal(follow(old), element)) marks.set(element.id, "changed");
    }
  };
  const pk = (t: Table | null) => (t?.primary_key ? [t.primary_key] : []);
  mark(original?.columns ?? [], draft.columns);
  mark(pk(original), pk(draft), (k) => pkRefs(k, f));
  mark(original?.indexes ?? [], draft.indexes, (i) => indexRefs(i, f));
  mark(original?.foreign_keys ?? [], draft.foreign_keys, (k) => fkRefs(k, f, draft.table));
  mark(original?.checks ?? [], draft.checks);
  for (const id of original ? moved(original.columns, draft.columns) : []) {
    if (!marks.has(id)) marks.set(id, "changed");
  }
  return marks;
}

export type RemovedElement = { kind: Exclude<ElementKind, "options">; id: string; name: string };

export function removedElements(original: Table | null, draft: Table): RemovedElement[] {
  if (!original) return [];
  const gone = (kind: RemovedElement["kind"], was: { id: string; name: string | null }[], now: { id: string }[]) => {
    const ids = new Set(now.map((e) => e.id));
    return was.filter((e) => !ids.has(e.id)).map((e) => ({ kind, id: e.id, name: e.name ?? "PRIMARY KEY" }));
  };
  const pk = (t: Table) => (t.primary_key ? [t.primary_key] : []);
  return [
    ...gone("column", original.columns, draft.columns),
    ...gone("primary_key", pk(original), pk(draft)),
    ...gone("index", original.indexes, draft.indexes),
    ...gone("foreign_key", original.foreign_keys, draft.foreign_keys),
    ...gone("check", original.checks, draft.checks),
  ];
}

/**
 * Puts a removed element back with its original id: a column after the
 * columns that preceded it, a key naming its columns as they are now called.
 */
export function restoreElement(state: TableDesignState, kind: RemovedElement["kind"], id: string): TableDesignState {
  const { original, draft } = state;
  if (!original || !removedElements(original, draft).some((r) => r.kind === kind && r.id === id)) return state;
  const f = renames(original, draft);
  const restored = (next: Partial<Table>) => ({ ...state, draft: { ...draft, ...next } });
  const the = <T extends { id: string }>(list: T[]) => list.find((e) => e.id === id)!;
  switch (kind) {
    case "column": {
      const index = original.columns.findIndex((c) => c.id === id);
      const before = new Set(original.columns.slice(0, index).map((c) => c.id));
      const at = draft.columns.findLastIndex((c) => before.has(c.id)) + 1;
      return restored({ columns: draft.columns.toSpliced(at, 0, original.columns[index]!) });
    }
    case "primary_key":
      return restored({ primary_key: pkRefs(original.primary_key!, f) });
    case "index":
      return restored({ indexes: [...draft.indexes, indexRefs(the(original.indexes), f)] });
    case "foreign_key":
      return restored({ foreign_keys: [...draft.foreign_keys, fkRefs(the(original.foreign_keys), f, draft.table)] });
    case "check":
      return restored({ checks: [...draft.checks, the(original.checks)] });
  }
}

/**
 * The CHECKs whose expression uses the column, for a warning before a rename
 * (MySQL refuses it, error 3959). A tokenizer, not a parser: comments, string
 * literals, function names and casts are not column names.
 */
export function checksMentioningColumn(draft: Table, oldName: string): Check[] {
  const pg = draft.table.schema !== null;
  // Only MySQL escapes with a backslash inside a string.
  const string = pg ? "'(?:''|[^'])*'?" : "'(?:''|\\\\[\\s\\S]|[^'\\\\])*'?";
  const tokens = new RegExp(
    `/\\*[\\s\\S]*?\\*/|--\\s[^\\n]*|${string}|\`(?:\`\`|[^\`])*\`|"(?:""|[^"])*"|[\\p{L}\\p{N}_$]+|::|\\S`,
    "gu",
  );
  const lower = oldName.toLowerCase();
  const isColumn = (token: string, previous: string | undefined, following: string | undefined) => {
    const quote = token[0];
    if (quote === "`" || quote === '"') {
      const name = token.slice(1, -1).replaceAll(quote + quote, quote);
      return pg ? name === oldName : name.toLowerCase() === lower;
    }
    if (following === "(" || previous === "::") return false;
    // PostgreSQL folds an unquoted name to lower case.
    return pg ? token.toLowerCase() === oldName : token.toLowerCase() === lower;
  };
  return draft.checks.filter((check) => {
    const all = (check.expression.match(tokens) ?? []).filter((t) => !t.startsWith("/*") && !t.startsWith("--"));
    return all.some((t, i) => t[0] !== "'" && isColumn(t, all[i - 1], all[i + 1]));
  });
}

/** Keyed `"<element id>:<field>"`; issues of the table itself under `"table"`. */
export function issuesByElement(issues: ValidationIssue[]): Map<string, ValidationIssue[]> {
  const map = new Map<string, ValidationIssue[]>();
  for (const issue of issues) {
    const key = issue.element ? `${issue.element}:${issue.field ?? ""}` : "table";
    map.set(key, [...(map.get(key) ?? []), issue]);
  }
  return map;
}

/**
 * `draft` with the elements `ids` named as in `original` again ("Drop it" on
 * a rename swap that may have run); keys follow their columns back.
 */
export function undoRenames(draft: Table, original: Table, ids: string[]): Table {
  const back = <T extends { id: string; name: string }>(list: T[], from: T[]): T[] =>
    list.map((e) => {
      const old = ids.includes(e.id) ? from.find((o) => o.id === e.id) : undefined;
      return old ? { ...e, name: old.name } : e;
    });
  const columns = back(draft.columns, original.columns);
  const map = new Map(draft.columns.map((c, i) => [c.name, columns[i]!.name]));
  const f: Rename = (name) => map.get(name) ?? name;
  return {
    ...draft,
    columns,
    primary_key: draft.primary_key && pkRefs(draft.primary_key, f),
    indexes: back(draft.indexes, original.indexes).map((i) => indexRefs(i, f)),
    foreign_keys: back(draft.foreign_keys, original.foreign_keys).map((fk) => fkRefs(fk, f, draft.table)),
    checks: back(draft.checks, original.checks),
  };
}

/**
 * `server` under the ids of `draft`'s elements of the same name (the table's
 * too), so that a diff from it to `draft` reads what is left as changes to
 * those elements: a new table read after its first apply.
 */
export function withDraftIds(server: Table, draft: Table): Table {
  const ids = <T extends { id: string; name: string }>(list: T[], mine: T[]): T[] =>
    list.map((e) => ({ ...e, id: mine.find((m) => m.name === e.name)?.id ?? e.id }));
  return {
    ...server,
    id: draft.id,
    columns: ids(server.columns, draft.columns),
    // A table has one primary key, whatever its name.
    primary_key: server.primary_key && { ...server.primary_key, id: draft.primary_key?.id ?? server.primary_key.id },
    indexes: ids(server.indexes, draft.indexes),
    foreign_keys: ids(server.foreign_keys, draft.foreign_keys),
    checks: ids(server.checks, draft.checks),
  };
}
