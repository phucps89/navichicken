import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type Tab, useTabs } from "@/app/tabsStore";
import { NameDialog } from "@/components/NameDialog";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { savedQueryKeys, useSaveQuery } from "./queries";

/**
 * Saving an editor tab as a saved query (⌘/Ctrl+S). The first save of a tab
 * asks for a name in `dialog` and remembers the query's id on the tab; later
 * saves update that query silently. `error` holds the last failure of a silent save.
 *
 * `database` is the tab's current database (the session's, which follows
 * `USE`); a new query is saved on it. A re-save keeps the query's stored
 * database unless the tab is now on another database than the one the
 * query opens on (its own, else `defaultDatabase`, also when its own was
 * missing): then the query moves to the current one (see `resavedDatabase`).
 */
export function useSaveQueryFromTab(
  tab: Tab,
  database: string | null,
  defaultDatabase: string | null,
  getText: () => string,
) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const profile = useActiveProfileId();
  const save = useSaveQuery();
  const [naming, setNaming] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const latest = useRef({ tab, database, defaultDatabase, getText });
  useEffect(() => {
    latest.current = { tab, database, defaultDatabase, getText };
  });

  const fields = () => {
    const { tab, database, getText } = latest.current;
    return { connection_id: tab.connId, database, sql: getText(), updated_at: new Date().toISOString() };
  };

  const request = async () => {
    // Another dialog is open: the shortcut would act on the editor behind it.
    if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return;
    setError(null);
    const id = latest.current.tab.savedQueryId;
    if (id) {
      try {
        const all = await client.fetchQuery({
          queryKey: savedQueryKeys.all(profile),
          queryFn: () => call(commands.listSavedQueries(null)),
          staleTime: 0,
        });
        // The name is read back so a rename from the tree is not undone.
        const existing = all.find((q) => q.id === id);
        if (existing) {
          const { database: current, defaultDatabase, tab } = latest.current;
          const database = resavedDatabase(existing.database, current, defaultDatabase, tab.missingDatabase ?? null);
          await save.mutateAsync({ ...existing, ...fields(), database });
          return;
        }
        // Deleted meanwhile: it is saved again as a new query.
      } catch (e) {
        setError(e);
        return;
      }
    }
    setNaming(true);
  };

  const dialog = (
    <NameDialog
      open={naming}
      title={t("saved.save_title")}
      label={t("saved.name")}
      initial=""
      submitLabel={t("common.save")}
      pending={save.isPending}
      error={save.error}
      onSubmit={(raw) => {
        const name = raw.trim();
        if (!name) return;
        const id = crypto.randomUUID();
        save.mutate(
          { id, name, ...fields() },
          {
            onSuccess: () => {
              useTabs.getState().update(latest.current.tab.id, { savedQueryId: id, title: name });
              setNaming(false);
            },
          },
        );
      }}
      onOpenChange={(open) => {
        if (open) return;
        save.reset();
        setNaming(false);
      }}
    />
  );
  return { request, dialog, error };
}

/**
 * The database a re-saved query keeps: its stored one (`null` = none) while
 * the tab is still on the database the query opens on (the stored one, else
 * the connection's default; the default too when the stored one was found
 * `missing` on opening), else the tab's current one.
 */
export function resavedDatabase(
  stored: string | null,
  current: string | null,
  defaultDatabase: string | null,
  missing: string | null = null,
): string | null {
  const opensOn = stored !== null && stored !== missing ? stored : defaultDatabase;
  return current === opensOn ? stored : current;
}
