import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands, type HistoryLanguage } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** How many entries the panel loads at most. */
export const HISTORY_LIMIT = 200;

export const historyKeys = {
  /** Every filter of the search is in the key: SQL and Redis lists never share an entry. */
  search: (profile: string | null, language: HistoryLanguage, text: string) => ["history", profile, language, text] as const,
  enabled: (profile: string | null) => ["history-enabled", profile] as const,
};

/**
 * History entries of `language` (SQL statements, Redis console lines...)
 * whose text contains `text`, newest first, at most [`HISTORY_LIMIT`].
 */
export function useHistory(text: string, language: HistoryLanguage = "sql") {
  const profile = useActiveProfileId();
  return useQuery({
    queryKey: historyKeys.search(profile, language, text),
    queryFn: () => call(commands.searchHistory(text, HISTORY_LIMIT, language)),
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
