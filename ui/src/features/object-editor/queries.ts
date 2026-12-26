import { commands, type ObjectRef_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import type { ObjectEditState } from "./objectEditState";

/** The editor's state for an existing object: its text and fingerprint as the server has them now. */
export async function loadObjectState(connId: string, object: ObjectRef_Serialize): Promise<ObjectEditState> {
  const source = await call(commands.objectEditSource(connId, object));
  const { kind, database, schema } = object;
  return {
    mode: "edit",
    loaded: source.text,
    edit: { original: object, kind, database, schema, text: source.text, original_fingerprint: source.fingerprint },
  };
}
