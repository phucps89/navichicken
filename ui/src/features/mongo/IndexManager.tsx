import { useQueryClient } from "@tanstack/react-query";
import { Trash2, X } from "lucide-react";
import { useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { commands, type ConnectionView_Serialize, type DocTarget, type DocWriteSummary_Serialize, type IndexInfo_Serialize } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { codeInputProps } from "@/lib/codeInput";
import { cn } from "@/lib/utils";
import { useMongoWrite } from "./DocumentDialog";
import { ejsonToShell, parseEjson } from "./ejsonDisplay";
import { mongoKeys, useMongoIndexes } from "./queries";
import { JsonField } from "./QueryBar";

/** The index MongoDB keeps on `_id`: it can never be dropped, so it gets no drop button. */
const ID_INDEX = "_id_";

/** TTL text: empty (none), or whole seconds ≥ 0; `undefined` when it is neither. */
function readTtl(text: string): number | null | undefined {
  const s = text.trim();
  if (s === "") return null;
  if (!/^\d+$/.test(s)) return undefined;
  const n = Number(s);
  return Number.isSafeInteger(n) ? n : undefined;
}

/** An index's key document as shell JSON (`{status: 1}`); the stored text if it cannot be read. */
function keysText(keys: string): string {
  try {
    return ejsonToShell(parseEjson(keys), false);
  } catch {
    return keys;
  }
}

type Notice = { tone: "info" | "error"; text: string };

/**
 * The indexes of one collection (`mongo_list_indexes`): each with its keys
 * and options, and a drop button (none for `_id_`); and a form to create
 * one (keys, name, unique, sparse, TTL seconds).
 *
 * Create checks the keys with the backend (`mongo_check_json`,
 * `index_keys`) and the TTL (whole seconds ≥ 0) before anything is sent,
 * then sends `CreateIndex` through the safety gate (Prod confirms). Drop
 * sends `DropIndex` through the gate at once: its confirmation (always
 * asked, with the backend's preview) is the only dialog. After either, the
 * list (shared with the explorer tree) is read again.
 */
export function IndexManager({ connection, connId, target }: { connection: ConnectionView_Serialize; connId: string; target: DocTarget }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const client = useQueryClient();
  const indexes = useMongoIndexes(connId, target);
  const write = useMongoWrite(connection, connId, target);
  const [notice, setNotice] = useState<Notice | null>(null);
  const [dropping, setDropping] = useState<string | null>(null);

  const refresh = () => void client.invalidateQueries({ queryKey: mongoKeys.indexes(connId, target) });

  const drop = async (name: string) => {
    setNotice(null);
    setDropping(name);
    try {
      const summary = await write({ t: "drop_index", v: { name } });
      if (summary === null) return;
      setNotice({ tone: "info", text: t("mongo.index.dropped", { name }) });
      refresh();
    } catch (error) {
      setNotice({ tone: "error", text: errorText(error) });
    } finally {
      setDropping(null);
    }
  };

  const created = (summary: DocWriteSummary_Serialize) => {
    const name = summary.result.t === "index_created" ? summary.result.v.name : "";
    setNotice({ tone: "info", text: t("mongo.index.created", { name }) });
    refresh();
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <CreateIndexForm connId={connId} write={write} onCreated={created} onStart={() => setNotice(null)} />
      {notice ? (
        <div
          role={notice.tone === "error" ? "alert" : "status"}
          className={cn("flex items-center gap-2 border-b px-2 py-1 text-xs", notice.tone === "error" ? "text-destructive" : "text-muted-foreground")}
        >
          <span className="flex-1">{notice.text}</span>
          <button type="button" aria-label={t("common.close")} onClick={() => setNotice(null)}>
            <X className="size-3" aria-hidden />
          </button>
        </div>
      ) : null}
      <div className="min-h-0 flex-1 overflow-auto">
        {indexes.isPending ? <p className="p-3 text-sm text-muted-foreground">{t("mongo.index.loading")}</p> : null}
        {indexes.error ? (
          <p role="alert" className="p-3 text-sm text-destructive">
            {errorText(indexes.error)}
          </p>
        ) : null}
        {indexes.data?.length === 0 ? <p className="p-3 text-sm text-muted-foreground">{t("mongo.index.empty")}</p> : null}
        {indexes.data && indexes.data.length > 0 ? (
          <table aria-label={t("mongo.index.list")} className="w-full text-xs">
            <thead className="border-b text-left text-muted-foreground">
              <tr>
                <th className="px-2 py-1 font-medium">{t("mongo.index.name")}</th>
                <th className="px-2 py-1 font-medium">{t("mongo.index.keys")}</th>
                <th className="px-2 py-1 font-medium">{t("mongo.index.options")}</th>
                <th className="w-8" />
              </tr>
            </thead>
            <tbody>
              {indexes.data.map((index) => (
                <IndexRow key={index.name} index={index} dropping={dropping !== null} onDrop={() => void drop(index.name)} />
              ))}
            </tbody>
          </table>
        ) : null}
      </div>
    </div>
  );
}

function IndexRow({ index, dropping, onDrop }: { index: IndexInfo_Serialize; dropping: boolean; onDrop: () => void }) {
  const { t } = useTranslation();
  const options = [
    index.unique ? t("mongo.index.unique") : null,
    index.sparse ? t("mongo.index.sparse") : null,
    index.ttl_secs != null ? t("mongo.index.ttl_value", { secs: index.ttl_secs }) : null,
  ].filter((o): o is string => o !== null);
  return (
    <tr className="border-b">
      <td className="px-2 py-1 font-mono">{index.name}</td>
      <td className="px-2 py-1 font-mono">{keysText(index.keys)}</td>
      <td className="px-2 py-1">
        <span className="flex flex-wrap gap-1">
          {options.map((o) => (
            <span key={o} className="rounded bg-muted px-1.5 py-0.5">
              {o}
            </span>
          ))}
        </span>
      </td>
      <td className="px-1 py-0.5 text-right">
        {index.name === ID_INDEX ? null : (
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="size-6"
            aria-label={t("mongo.index.drop_label", { name: index.name })}
            title={t("mongo.index.drop_label", { name: index.name })}
            disabled={dropping}
            onClick={onDrop}
          >
            <Trash2 className="size-3.5" aria-hidden />
          </Button>
        )}
      </td>
    </tr>
  );
}

type Problem = { field: "keys" | "ttl" | "write"; error: unknown };

/** Keys (one-line shell JSON), name, unique, sparse and TTL seconds, then Create. */
function CreateIndexForm({
  connId,
  write,
  onCreated,
  onStart,
}: {
  connId: string;
  write: ReturnType<typeof useMongoWrite>;
  onCreated: (summary: DocWriteSummary_Serialize) => void;
  onStart: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const [keys, setKeys] = useState("");
  const [name, setName] = useState("");
  const [unique, setUnique] = useState(false);
  const [sparse, setSparse] = useState(false);
  const [ttl, setTtl] = useState("");
  const [problem, setProblem] = useState<Problem | null>(null);
  const [busy, setBusy] = useState(false);
  // Set at once (state updates later): a second Create in the same moment is ignored.
  const busyRef = useRef(false);

  const create = async (keysText: string) => {
    if (busyRef.current) return;
    onStart();
    setProblem(null);
    const ttlSecs = readTtl(ttl);
    if (ttlSecs === undefined) {
      setProblem({ field: "ttl", error: null });
      return;
    }
    busyRef.current = true;
    setBusy(true);
    try {
      try {
        await call(commands.mongoCheckJson(connId, keysText, "index_keys"));
      } catch (error) {
        setProblem({ field: "keys", error });
        return;
      }
      const summary = await write({
        t: "create_index",
        v: { keys: keysText, options: { name: name.trim() === "" ? null : name.trim(), unique, sparse, ttl_secs: ttlSecs } },
      });
      if (summary === null) return;
      setKeys("");
      setName("");
      setUnique(false);
      setSparse(false);
      setTtl("");
      onCreated(summary);
    } catch (error) {
      setProblem({ field: "write", error });
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  const problemText =
    problem === null
      ? null
      : problem.field === "ttl"
        ? t("mongo.index.ttl_invalid")
        : problem.field === "keys"
          ? `${t("mongo.index.keys")}: ${errorText(problem.error)}`
          : errorText(problem.error);

  return (
    <form
      aria-label={t("mongo.index.create_title")}
      className="grid gap-1 border-b p-2"
      onSubmit={(e) => {
        e.preventDefault();
        void create(keys);
      }}
    >
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <JsonField
          label={t("mongo.index.keys")}
          placeholder={t("mongo.index.keys_placeholder")}
          value={keys}
          invalid={problem?.field === "keys"}
          onChange={setKeys}
          onSubmit={(text) => void create(text)}
          className="min-w-64 flex-[2]"
        />
        <Input
          aria-label={t("mongo.index.name")}
          placeholder={t("mongo.index.name_placeholder")}
          value={name}
          onChange={(e) => setName(e.target.value)}
          className="h-7 w-48 text-xs"
          {...codeInputProps}
        />
        <label htmlFor={`${id}-unique`} className="flex items-center gap-1">
          <input id={`${id}-unique`} type="checkbox" checked={unique} onChange={(e) => setUnique(e.target.checked)} />
          {t("mongo.index.unique")}
        </label>
        <label htmlFor={`${id}-sparse`} className="flex items-center gap-1">
          <input id={`${id}-sparse`} type="checkbox" checked={sparse} onChange={(e) => setSparse(e.target.checked)} />
          {t("mongo.index.sparse")}
        </label>
        <Input
          aria-label={t("mongo.index.ttl")}
          placeholder={t("mongo.index.ttl_placeholder")}
          inputMode="numeric"
          value={ttl}
          aria-invalid={problem?.field === "ttl"}
          onChange={(e) => setTtl(e.target.value)}
          className="h-7 w-36 text-xs"
          {...codeInputProps}
        />
        <Button type="submit" size="sm" className="h-7" disabled={busy}>
          {t("mongo.index.create")}
        </Button>
      </div>
      {problemText ? (
        <p role="alert" className="text-xs text-destructive">
          {problemText}
        </p>
      ) : null}
    </form>
  );
}
