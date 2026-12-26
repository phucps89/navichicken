import type { ObjectEdit_Serialize, ObjectKind, ObjectRef_Serialize } from "@/ipc/bindings";
import { bool, isRecord, nullable, oneOf, parseJson, shape, str } from "@/lib/guards";

/** What an `object_edit` tab edits. Autosaved as the tab's `content`. */
export interface ObjectEditState {
  mode: "new" | "edit";
  edit: ObjectEdit_Serialize;
  /**
   * The definition of an object that was dropped and not restored: the only
   * copy of it, kept until the user dismisses it.
   */
  recovery?: { ddl: string; object: string } | null;
  /** The server's text that `original_fingerprint` is of: what a recreate would drop. */
  loaded?: string;
  /**
   * A recreating apply is in flight. Read back from storage, its outcome is
   * unknown, so `loaded` becomes the `recovery`.
   */
  applying?: boolean;
}

type Recovery = NonNullable<ObjectEditState["recovery"]>;

/** `next` added to the recovery: one that is there is never replaced, a different text goes after it. */
export function keepRecovery(kept: Recovery | null | undefined, next: Recovery): Recovery {
  if (!kept) return next;
  if (kept.ddl.includes(next.ddl)) return kept;
  return { ...kept, ddl: `${kept.ddl.replace(/;\s*$/, "")};\n\n${next.ddl}` };
}

export function serializeObjectEdit(s: ObjectEditState): string {
  return JSON.stringify(s);
}

// A record, so the compiler requires every kind.
const KINDS: Record<ObjectKind, true> = {
  Database: true,
  Schema: true,
  Table: true,
  View: true,
  Procedure: true,
  Function: true,
  Trigger: true,
  Sequence: true,
  Index: true,
};
const kind = oneOf(...Object.keys(KINDS));

const objectEditState = shape<ObjectEditState>({
  mode: oneOf("new", "edit"),
  edit: shape<ObjectEdit_Serialize>({
    original: nullable(
      shape<ObjectRef_Serialize>({
        kind,
        database: str,
        schema: nullable(str),
        name: str,
        parent: nullable(str),
        signature: nullable(str),
      }),
    ),
    kind,
    database: str,
    schema: nullable(str),
    text: str,
    original_fingerprint: nullable(str),
  }),
  recovery: (v) => v === undefined || nullable(shape<NonNullable<ObjectEditState["recovery"]>>({ ddl: str, object: str }))(v),
  loaded: (v) => v === undefined || str(v),
  applying: (v) => v === undefined || bool(v),
});

/** A stored draft read back; `null` when it is not one. Never throws. */
export function parseObjectEdit(text: string): ObjectEditState | null {
  const raw = parseJson(text);
  if (!isRecord(raw) || !isRecord(raw.edit)) return null;
  // Saved before the fingerprint existed: none (the server skips its change check).
  const fingerprint = raw.edit.original_fingerprint === undefined ? null : raw.edit.original_fingerprint;
  const state = { ...raw, edit: { ...raw.edit, original_fingerprint: fingerprint } };
  if (!objectEditState(state)) return null;
  const parsed = state as unknown as ObjectEditState;
  // Editing is exactly having an original object.
  const { original } = parsed.edit;
  if ((parsed.mode === "edit") !== (original !== null)) return null;
  if (!parsed.applying || parsed.loaded === undefined || !original) return parsed;
  const object = `${original.schema ?? original.database}.${original.name}`;
  return { ...parsed, applying: false, recovery: keepRecovery(parsed.recovery, { ddl: parsed.loaded, object }) };
}
