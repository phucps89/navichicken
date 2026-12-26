import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { useSessions } from "@/features/connections/sessionStore";
import { commands, type DesignRequest_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useDebounced } from "@/lib/useDebounced";
import type { TableDesignState } from "./designTabState";

export const PREVIEW_DEBOUNCE_MS = 400;

export function designRequest(state: TableDesignState): DesignRequest_Serialize {
  return {
    table: state.table,
    original: state.original,
    draft: state.draft,
    convert_charset: state.convertCharset,
    lock_mode: state.lockMode,
  };
}

/**
 * The preview of `request` (`null`: none wanted). `data` and `error` are only
 * ever those of this very request; while they are not in yet, `updating` is
 * set and `previous` holds the last preview, which belongs to an older one.
 */
export function usePreview(connId: string | null, request: DesignRequest_Serialize | null) {
  const generation = useSessions((s) => (connId ? s.open[connId]?.generation : undefined));
  const key = request && JSON.stringify(request);
  const debounced = useDebounced(key, PREVIEW_DEBOUNCE_MS);
  const enabled = connId !== null && key !== null;
  const query = useQuery({
    // Keyed by the request, so a late answer for an older draft never replaces a newer one.
    queryKey: ["table_design", "preview", connId, generation, debounced],
    queryFn: () => call(commands.previewTableChanges(connId!, JSON.parse(debounced!) as DesignRequest_Serialize)),
    enabled: enabled && debounced !== null,
    placeholderData: keepPreviousData,
  });
  const settled = enabled && key === debounced && query.fetchStatus === "idle" && !query.isPlaceholderData;
  return {
    data: settled && !query.isError ? query.data : undefined,
    error: settled ? query.error : null,
    previous: enabled ? query.data : undefined,
    updating: enabled && !(settled && (query.isError || query.data !== undefined)),
  };
}
