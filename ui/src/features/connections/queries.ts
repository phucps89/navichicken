import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  commands,
  type ConnectionInput_Deserialize,
  type ConnectionView_Serialize,
  type DataSourceKind,
  type Group_Serialize,
} from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useExplorerUi } from "@/features/explorer/explorerStore";
import { useActiveProfileId } from "@/features/profile/queries";
import { useSessions } from "./sessionStore";

/** Keyed by profile, so a profile switch never shows the previous profile's data. */
export const connectionKeys = {
  connections: (profile: string | null) => ["connections", profile] as const,
  groups: (profile: string | null) => ["groups", profile] as const,
};

export function useConnections() {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: connectionKeys.connections(profile),
    queryFn: () => call(commands.listConnections()),
    enabled: profile !== null,
  });
}

export function useGroups() {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: connectionKeys.groups(profile),
    queryFn: () => call(commands.listGroups()),
    enabled: profile !== null,
  });
}

function useRefresh() {
  const client = useQueryClient();
  return () =>
    Promise.all([
      client.invalidateQueries({ queryKey: ["connections"] }),
      client.invalidateQueries({ queryKey: ["groups"] }),
    ]);
}

/**
 * Mutations whose variables or result hold a secret: dropped from the mutation
 * cache as soon as the form using them unmounts.
 */
export const SECRET_MUTATION = { gcTime: 0 } as const;

export function useSaveConnection() {
  const refresh = useRefresh();
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: (input: ConnectionInput_Deserialize) => call(commands.saveConnection(input)),
    onSuccess: refresh,
  });
}

export function useDuplicateConnection() {
  const refresh = useRefresh();
  return useMutation({ mutationFn: (id: string) => call(commands.duplicateConnection(id)), onSuccess: refresh });
}

/** Deletes a connection; the backend closes it too when it is open. */
export function useDeleteConnection() {
  const refresh = useRefresh();
  return useMutation({
    mutationFn: (id: string) => call(commands.deleteConnection(id)),
    onSuccess: (_data, id) => {
      useSessions.getState().closed(id);
      return refresh();
    },
  });
}

export function useSaveGroup() {
  const refresh = useRefresh();
  return useMutation({ mutationFn: (group: Group_Serialize) => call(commands.saveGroup(group)), onSuccess: refresh });
}

export function useDeleteGroup() {
  const refresh = useRefresh();
  return useMutation({ mutationFn: (id: string) => call(commands.deleteGroup(id)), onSuccess: refresh });
}

export function useParseUri() {
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: ({ kind, uri }: { kind: DataSourceKind; uri: string }) => call(commands.parseConnectionUri(kind, uri)),
  });
}

/** Opens a saved connection (an SSH host key prompt may appear meanwhile). */
export function useOpenConnection() {
  const { setOpening, opened, setFailure } = useSessions.getState();
  return useMutation({
    mutationFn: (c: ConnectionView_Serialize) => call(commands.openConnection(c.config.id)),
    onMutate: (c) => setOpening(c.config.id, true),
    onSuccess: (view) => {
      opened(view);
      // Show the connection's databases right away.
      useExplorerUi.getState().setExpanded(view.conn_id, true);
    },
    onError: (error, c) => setFailure({ name: c.config.name, error }),
    onSettled: (_data, _error, c) => setOpening(c.config.id, false),
  });
}

export function useCloseConnection() {
  return useMutation({
    mutationFn: (id: string) => call(commands.closeConnection(id)),
    onSuccess: (_data, id) => useSessions.getState().closed(id),
  });
}

/** Test Connection on the form's current settings (may carry typed secrets). */
export function useTestConnection() {
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: (input: ConnectionInput_Deserialize) => call(commands.testConnection(input)),
  });
}
