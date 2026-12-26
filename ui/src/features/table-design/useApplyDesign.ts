import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type Tab, useTabs } from "@/app/tabsStore";
import { useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { explorerKeys } from "@/features/explorer/queries";
import type { ConfirmItem } from "@/features/safety/ConfirmDialog";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { flushTabs, scheduleSave } from "@/features/sql-editor/autosave";
import {
  commands,
  type ConnectionView_Serialize,
  type DdlApplyReport_Serialize,
  type DdlStatement_Serialize,
  type DesignRequest_Serialize,
  type ElementKind,
  type GatedOutcome_Serialize,
  type IpcError_Serialize,
  type LockMode,
  type MergeConflict,
  type SchemaChange_Serialize,
  type Table_Serialize as Table,
  type TableDesignReload_Serialize,
  type TablePreview_Serialize,
} from "@/ipc/bindings";
import { call, IpcErrorException } from "@/ipc/client";
import { undoRenames, withDraftIds } from "./designModel";
import { afterReload, beginApply, finishApply, resolveSwaps, type TableDesignState } from "./designTabState";
import { designRequest } from "./queries";

/** The statement the server refused to run online, by its SQL. */
export interface Refused {
  sql: string;
}

/** The online clauses a "Run with lock" rendering leaves out. */
const ONLINE_CLAUSE = /,\s*(ALGORITHM|LOCK)\s*=\s*\w+/gi;

/** Whether `sql` is the refused statement, with or without its online clause. */
export function isRefused(sql: string, refused: Refused | null): boolean {
  const bare = (text: string) => text.replace(ONLINE_CLAUSE, "").trim();
  return refused !== null && bare(sql) === bare(refused.sql);
}

/** What the tab says after an apply or a reload. */
export type ApplyNotice =
  | { kind: "error"; error: unknown }
  | { kind: "retry_with_lock"; error: IpcError_Serialize }
  | { kind: "changed_on_server" }
  | { kind: "table_gone" };

const LOCK_REQUIRED = "ddl.lock_required";

const codeOf = (e: unknown) => (e instanceof IpcErrorException ? e.error.code : undefined);

const ranConversion = (applied: SchemaChange_Serialize[] | null) =>
  applied?.some((c) => c.kind === "alter_table" && c.change.kind === "convert_charset") ?? false;

/** The fields of element `id` of `kind` in `table`. */
function fieldsOf(table: Table, kind: ElementKind, id: string): Record<string, unknown> | undefined {
  switch (kind) {
    case "column":
      return table.columns.find((e) => e.id === id);
    case "index":
      return table.indexes.find((e) => e.id === id);
    case "foreign_key":
      return table.foreign_keys.find((e) => e.id === id);
    case "check":
      return table.checks.find((e) => e.id === id);
    case "primary_key":
      return table.primary_key?.id === id ? table.primary_key : undefined;
    case "options":
      return table.options;
  }
}

/** `draft` with `field` of element `id` set to `value`. */
function withField(draft: Table, kind: ElementKind, id: string, field: string, value: unknown): Table {
  const set = <T extends { id: string }>(list: T[]): T[] => list.map((e) => (e.id === id ? { ...e, [field]: value } : e));
  switch (kind) {
    case "column":
      return { ...draft, columns: set(draft.columns) };
    case "index":
      return { ...draft, indexes: set(draft.indexes) };
    case "foreign_key":
      return { ...draft, foreign_keys: set(draft.foreign_keys) };
    case "check":
      return { ...draft, checks: set(draft.checks) };
    case "primary_key":
      return draft.primary_key ? { ...draft, primary_key: { ...draft.primary_key, [field]: value } } : draft;
    case "options":
      return { ...draft, options: { ...draft.options, [field]: value } };
  }
}

/**
 * Applies a designer tab's draft through the safety gate, and reloads it from
 * the server when that is needed (design §5):
 * - before the call the log is set unknown and autosaved (`beginApply`, then
 *   `flushTabs`; a failed save still applies, with a warning); afterwards it
 *   holds what ran (`finishApply`);
 * - `ddl.lock_required` lists the statements that need the lock and offers
 *   "Run with lock"; a refused online clause offers "Run again with lock";
 *   either covers one apply: any outcome and any reload set the tab back to
 *   safe (a restored tab comes back safe, `parseDesignState`);
 * - a partial apply (statements that stay done) or an unknown outcome
 *   reloads and merges with the log; a concurrent change offers a reload;
 *   a stale preview is previewed again;
 * - success reads the table again as the new original and draft;
 * - a tab restored from autosave reloads once its connection is usable.
 */
export function useApplyDesign(tab: Tab, connection: ConnectionView_Serialize | undefined, preview: TablePreview_Serialize | undefined) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const connId = tab.connId;
  const usable = useConnectionUsable(connId);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<ApplyNotice | null>(null);
  const [partial, setPartial] = useState<{ executed: number; total: number } | null>(null);
  const [unsaved, setUnsaved] = useState(false);
  const [lockStatements, setLockStatements] = useState<DdlStatement_Serialize[] | null>(null);
  // Kept until an apply succeeds: the preview and the confirmation show it as locking.
  const [refused, setRefused] = useState<Refused | null>(null);
  const reloading = useRef(false);
  // The draft as it was before the last merge: "Use mine" takes its values back.
  const [merge, setMerge] = useState<{ conflicts: MergeConflict[]; preMerge: Table | null }>({ conflicts: [], preMerge: null });

  const gated = useGatedCall(
    async (
      token: string | null,
      request: DesignRequest_Serialize,
      fingerprint: string,
      hash: string,
    ): Promise<GatedOutcome_Serialize<DdlApplyReport_Serialize | typeof LOCK_REQUIRED>> => {
      const outcome = await call(commands.applyTableChanges(connId!, request, fingerprint, hash, token));
      // Not the gate's refusal: the designer offers "Run with lock" itself.
      if (outcome.kind === "blocked" && outcome.code === LOCK_REQUIRED) return { kind: "done", value: LOCK_REQUIRED };
      if (outcome.kind === "needs_confirmation") {
        // The items are the previewed statements, by index (the apply hashes them).
        const items: ConfirmItem[] = outcome.items.map((item) =>
          isRefused(preview?.statements[item.statement_index]?.sql ?? "", refused) ? { ...item, refusedOnline: true } : item,
        );
        return { ...outcome, items };
      }
      return outcome;
    },
    connection!,
  );

  // Read from the store at call time: these run across awaits.
  const current = useCallback(() => useTabs.getState().tabs.find((other) => other.id === tab.id)?.design, [tab.id]);
  const write = useCallback(
    (design: TableDesignState, titled = false) =>
      useTabs.getState().update(tab.id, {
        design,
        ...(titled ? { title: t("table_design.tab_title", { name: design.table.name }) } : {}),
      }),
    [tab.id, t],
  );

  /**
   * Reads the table again and merges the draft with the log (`applied`). A
   * new table is read as created: it becomes the original under the draft's
   * ids (read after the apply, so nothing ran since); not there, nothing ran.
   */
  const reload = useCallback(
    async (lockMode?: LockMode) => {
      const s = current();
      if (!s || !connId || reloading.current) return;
      reloading.current = true;
      setBusy(true);
      try {
        let result: TableDesignReload_Serialize | null = null;
        if (s.original === null) {
          if (s.applied?.length !== 0) {
            const loaded = await call(commands.loadTableModel(connId, s.draft.table)).catch((e: unknown) => {
              if (codeOf(e) === "db.object_not_found") return null;
              throw e;
            });
            if (loaded) {
              const original = withDraftIds(loaded.table, s.draft);
              // A primary key the draft left unnamed takes the server's name (PostgreSQL `<t>_pkey`).
              const key = s.draft.primary_key;
              const named = key && key.name === null && original.primary_key;
              const draft = named ? { ...s.draft, primary_key: { ...key, name: original.primary_key!.name } } : s.draft;
              result = await call(commands.reloadTableDesign(connId, loaded.table.table, original, draft, []));
            }
          }
        } else {
          result = await call(commands.reloadTableDesign(connId, s.table, s.original, s.draft, s.applied));
        }
        const now = current() ?? s;
        // "Run with lock" covers one apply: a reload is back to safe unless it asks again.
        const mode = lockMode ?? "safe";
        if (!result) {
          write({ ...now, applied: [], lockMode: mode });
          return;
        }
        write({ ...afterReload(now, result), lockMode: mode }, true);
        setMerge({ conflicts: result.conflicts, preMerge: s.draft });
      } catch (e) {
        setNotice(codeOf(e) === "db.object_not_found" ? { kind: "table_gone" } : { kind: "error", error: e });
      } finally {
        reloading.current = false;
        setBusy(false);
      }
    },
    [connId, current, write],
  );

  /** After a full success: the table as the server has it now is the new original and draft. */
  const loadApplied = async (s: TableDesignState) => {
    try {
      const loaded = await call(commands.loadTableModel(connId!, s.draft.table));
      const now = current() ?? s;
      const { table, fingerprint, capabilities } = loaded;
      write(
        {
          ...now,
          table: table.table,
          isNew: false,
          original: table,
          draft: table,
          fingerprint,
          capabilities,
          applied: [],
          lockMode: "safe",
          convertCharset: null,
          expressionDefaults: [],
        },
        true,
      );
      setMerge({ conflicts: [], preMerge: null });
    } catch (e) {
      // The log stays with the old original: a reload still merges right.
      setNotice({ kind: "error", error: e });
    }
  };

  const apply = async () => {
    const s = current();
    if (!s || !preview || !connId || !connection) return;
    setNotice(null);
    setPartial(null);
    setBusy(true);
    try {
      const before = s.applied;
      write(beginApply(s));
      scheduleSave();
      setUnsaved(!(await flushTabs()));
      let outcome: DdlApplyReport_Serialize | typeof LOCK_REQUIRED | null;
      try {
        outcome = await gated(designRequest(s), s.fingerprint, preview.preview_hash);
      } catch (e) {
        // Nothing ran.
        write({ ...finishApply(current() ?? s, before, null), lockMode: "safe" });
        const code = codeOf(e);
        if (code === "ddl.fingerprint_mismatch") setNotice({ kind: "changed_on_server" });
        else if (code === "ddl.preview_stale") void client.invalidateQueries({ queryKey: ["table_design", "preview", connId] });
        else setNotice({ kind: "error", error: e });
        return;
      }
      if (outcome === null || outcome === LOCK_REQUIRED) {
        write(finishApply(current() ?? s, before, null));
        if (outcome === LOCK_REQUIRED) setLockStatements(preview.statements.filter((st) => st.requires_lock));
        return;
      }
      const report = outcome;
      // "Run with lock" covers this apply only, whatever its outcome.
      const next: TableDesignState = { ...finishApply(current() ?? s, before, report), lockMode: "safe" };
      write(ranConversion(report.applied) ? { ...next, convertCharset: null } : next);
      void client.invalidateQueries({ queryKey: explorerKeys.connection(connId) });
      const { failure } = report;
      if (!failure) {
        setRefused(null);
        await loadApplied(next);
        return;
      }
      if (failure.retry_with_lock) {
        setRefused({ sql: preview.statements[failure.statement_index]?.sql ?? "" });
        setNotice({ kind: "retry_with_lock", error: failure.error });
      } else {
        setNotice({ kind: "error", error: failure.error });
      }
      // Not the failing index: a rolled-back Postgres segment ran nothing (F19).
      if (report.executed > 0) setPartial({ executed: report.executed, total: report.total });
      if (report.executed > 0 || report.applied === null) await reload();
    } finally {
      setBusy(false);
    }
  };

  // A restored tab reads its table again once it can (merging with the stored log).
  useEffect(() => {
    if (!tab.restored || !usable) return;
    useTabs.getState().update(tab.id, { restored: false });
    // After the effect: the reload sets this hook's state.
    queueMicrotask(() => void reload());
  }, [tab.restored, tab.id, usable, reload]);

  const drop = (rows: MergeConflict[]) => setMerge((m) => ({ ...m, conflicts: m.conflicts.filter((c) => !rows.includes(c)) }));
  const swaps = merge.conflicts.filter((c) => c.reason.kind === "swap_may_have_run");

  return {
    apply,
    busy,
    notice,
    partial,
    unsaved,
    lockStatements,
    refused,
    conflicts: merge.conflicts,
    /** A swap that may have run is open: nothing applies until the user decides. */
    swapOpen: swaps.length > 0,
    reload: (lockMode?: LockMode) => {
      setNotice(null);
      return reload(lockMode);
    },
    retryWithLock: () => {
      setNotice(null);
      return reload("allow_locking");
    },
    runWithLock: () => {
      const s = current();
      if (s) write({ ...s, lockMode: "allow_locking" });
      setLockStatements(null);
    },
    cancelLock: () => setLockStatements(null),
    backToSafe: () => {
      const s = current();
      if (s) write({ ...s, lockMode: "safe" });
    },
    keepAsNew: () => {
      const s = current();
      if (s) write({ ...s, isNew: true, original: null, fingerprint: "", applied: [] });
      setNotice(null);
    },
    takeMine: (c: MergeConflict) => {
      const s = current();
      const mine = merge.preMerge && fieldsOf(merge.preMerge, c.kind, c.id);
      if (s && mine && c.reason.kind === "changed_on_server") {
        write({ ...s, draft: withField(s.draft, c.kind, c.id, c.reason.field, mine[c.reason.field]) });
      }
      drop([c]);
    },
    dismiss: (c: MergeConflict) => drop([c]),
    keepPending: () => {
      const s = current();
      if (s) write(resolveSwaps(s));
      drop(swaps);
    },
    dropSwap: () => {
      const s = current();
      if (s?.original) write(resolveSwaps(s, undoRenames(s.draft, s.original, swaps.map((c) => c.id))));
      drop(swaps);
    },
  };
}
