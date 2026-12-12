import { useEffect } from "react";
import type { ConnectionStatus_Serialize } from "@/ipc/bindings";
import { useTauriEvent } from "@/ipc/events";
import { useActiveProfileId } from "@/features/profile/queries";
import { useSessions } from "./sessionStore";

/** Event the backend emits when an open connection's state changes. */
export const CONNECTION_STATUS_EVENT = "connection-status";

/**
 * Keeps the open-connection store in step with the backend: applies
 * `connection-status` events, and forgets every connection when the profile
 * changes (the backend closes them all).
 */
export function useConnectionEvents() {
  const profile = useActiveProfileId();
  useTauriEvent<ConnectionStatus_Serialize>(CONNECTION_STATUS_EVENT, (status) =>
    useSessions.getState().applyStatus(status),
  );
  useEffect(() => {
    useSessions.getState().reset();
  }, [profile]);
}
