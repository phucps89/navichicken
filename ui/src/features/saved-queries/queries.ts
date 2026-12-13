import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands, type SavedQuery_Deserialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Keyed by profile, so a profile switch never shows the previous profile's queries. */
export const savedQueryKeys = {
  all: (profile: string | null) => ["saved-queries", profile] as const,
};

/** Every saved query of the open profile (bound to a connection or not). */
export function useSavedQueries() {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: savedQueryKeys.all(profile),
    queryFn: () => call(commands.listSavedQueries(null)),
    enabled: profile !== null,
  });
}

export function useSaveQuery() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (query: SavedQuery_Deserialize) => call(commands.saveQuery(query)),
    onSuccess: () => client.invalidateQueries({ queryKey: ["saved-queries"] }),
  });
}

export function useDeleteSavedQuery() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => call(commands.deleteSavedQuery(id)),
    onSuccess: () => client.invalidateQueries({ queryKey: ["saved-queries"] }),
  });
}
