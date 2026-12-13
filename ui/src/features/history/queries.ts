import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** How many entries the panel loads at most. */
export const HISTORY_LIMIT = 200;

export const historyKeys = {
  search: (profile: string | null, text: string) => ["history", profile, text] as const,
  enabled: (profile: string | null) => ["history-enabled", profile] as const,
};

/** SQL history entries whose SQL contains `text`, newest first. */
export function useHistory(text: string) {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: historyKeys.search(profile, text),
    queryFn: () => call(commands.searchHistory(text, HISTORY_LIMIT, "sql")),
    enabled: profile !== null,
    // A new entry may have been recorded since: always show the latest.
    staleTime: 0,
    // Keep the previous list on screen while a new search loads.
    placeholderData: keepPreviousData,
  });
}

export function useClearHistory() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: () => call(commands.clearHistory()),
    onSuccess: () => client.invalidateQueries({ queryKey: ["history"] }),
  });
}

export function useHistoryEnabled() {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: historyKeys.enabled(profile),
    queryFn: () => call(commands.getHistoryEnabled()),
    enabled: profile !== null,
  });
}

export function useSetHistoryEnabled() {
  const client = useQueryClient();
  const profile = useActiveProfileId();
  return useMutation({
    mutationFn: (enabled: boolean) => call(commands.setHistoryEnabled(enabled)),
    onSuccess: (_data, enabled) => client.setQueryData(historyKeys.enabled(profile), enabled),
  });
}
