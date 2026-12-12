import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { commands, type ConnectionInput_Deserialize, type DataSourceKind, type Group_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useActiveProfileId } from "@/features/profile/queries";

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

export function useDeleteConnection() {
  const refresh = useRefresh();
  return useMutation({ mutationFn: (id: string) => call(commands.deleteConnection(id)), onSuccess: refresh });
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
