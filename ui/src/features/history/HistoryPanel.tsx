import { CircleAlert, CircleCheck, Search, Trash2 } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useConnections } from "@/features/connections/queries";
import { formatDuration, formatNumber } from "@/i18n/format";
import type { HistoryEntry_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { useClearHistory, useHistory } from "./queries";

/** `value`, once it has stopped changing for `ms`. */
function useDebounced<T>(value: T, ms: number): T {
  const [debounced, setDebounced] = useState(value);
  useEffect(() => {
    const id = setTimeout(() => setDebounced(value), ms);
    return () => clearTimeout(id);
  }, [value, ms]);
  return debounced;
}

/**
 * The "History" tab of the result panel: statements run in this profile
 * (stored with secrets already redacted), newest first, with a search box.
 * Clicking an entry hands its SQL to `onInsert`; nothing is ever run from here.
 */
export function HistoryPanel({ onInsert }: { onInsert: (sql: string) => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [text, setText] = useState("");
  const [confirmClear, setConfirmClear] = useState(false);
  const history = useHistory(useDebounced(text, 200));
  const clear = useClearHistory();
  const connections = useConnections().data;
  const entries = history.data ?? [];

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center gap-2 border-b px-2 py-1">
        <div className="relative flex-1">
          <Search className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-muted-foreground" />
          <Input
            type="search"
            className="h-7 pl-7 text-xs"
            placeholder={t("history.search")}
            aria-label={t("history.search")}
            value={text}
            onChange={(e) => setText(e.target.value)}
          />
        </div>
        <Button size="xs" variant="outline" onClick={() => setConfirmClear(true)}>
          <Trash2 />
          {t("history.clear")}
        </Button>
      </div>
      {history.error ? (
        <p role="alert" className="px-2 py-1 text-xs text-destructive">
          {errorText(history.error)}
        </p>
      ) : null}
      <div className="min-h-0 flex-1 overflow-auto">
        {history.data && entries.length === 0 ? (
          <p className="p-2 text-sm text-muted-foreground">{text.trim() ? t("history.no_match") : t("history.empty")}</p>
        ) : (
          <ul>
            {entries.map((e) => (
              <HistoryRow
                key={e.id ?? `${e.executed_at}-${e.sql}`}
                entry={e}
                connectionName={connections?.find((c) => c.config.id === e.connection_id)?.config.name ?? null}
                onInsert={onInsert}
              />
            ))}
          </ul>
        )}
      </div>
      <ConfirmDialog
        open={confirmClear}
        title={t("history.clear_title")}
        description={t("history.clear_description")}
        confirmLabel={t("history.clear")}
        pending={clear.isPending}
        error={clear.error}
        onConfirm={() => clear.mutate(undefined, { onSuccess: () => setConfirmClear(false) })}
        onOpenChange={(open) => {
          if (open) return;
          clear.reset();
          setConfirmClear(false);
        }}
      />
    </div>
  );
}

function HistoryRow(props: {
  entry: HistoryEntry_Serialize;
  connectionName: string | null;
  onInsert: (sql: string) => void;
}) {
  const { t, i18n } = useTranslation();
  const { entry: e } = props;
  const StatusIcon = e.ok ? CircleCheck : CircleAlert;
  const meta = [
    new Date(e.executed_at).toLocaleString(i18n.language),
    props.connectionName,
    e.database,
    formatDuration(e.duration_ms),
    e.rows === null ? null : t("history.rows", { count: e.rows, n: formatNumber(e.rows) }),
  ].filter((part): part is string => !!part);
  return (
    <li className="border-b">
      <button
        type="button"
        className="grid w-full gap-0.5 px-2 py-1.5 text-left outline-none hover:bg-accent focus-visible:bg-accent"
        title={t("history.insert_hint")}
        onClick={() => props.onInsert(e.sql)}
      >
        <span className="line-clamp-3 font-mono text-xs break-words whitespace-pre-wrap">{e.sql}</span>
        <span className="flex items-center gap-1 text-xs text-muted-foreground">
          <StatusIcon
            className={e.ok ? "size-3 text-green-600" : "size-3 text-destructive"}
            aria-label={e.ok ? t("history.ok") : t("history.failed")}
            role="img"
          />
          {meta.join(" · ")}
        </span>
      </button>
    </li>
  );
}
