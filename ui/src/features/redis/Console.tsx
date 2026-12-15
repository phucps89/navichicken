import type { TFunction } from "i18next";
import { ChevronDown, ChevronRight, Eraser, Square } from "lucide-react";
import { type ClipboardEvent, type KeyboardEvent, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useHistory } from "@/features/history/queries";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { commands, type ConnectionView_Serialize, type KvReply } from "@/ipc/bindings";
import { call, IpcErrorException, useErrorText } from "@/ipc/client";
import { codeInputProps } from "@/lib/codeInput";
import { cn } from "@/lib/utils";
import { displayText } from "./bytes";
import { type ConsoleEntry, ConsoleModel } from "./consoleModel";
import { errorCode, isPreview, itemShownText } from "./viewers/shared";

function closeQuietly(id: string) {
  // Closing a console the backend already dropped (connection closed) is fine.
  call(commands.redisCloseConsole(id)).catch(() => undefined);
}

/** The prompt of a line: `db<n>>`, or `db<n>(TX)>` while a `MULTI` is open. */
function promptText(t: TFunction, db: number, inMulti: boolean): string {
  return t(inMulti ? "redis.console.prompt_multi" : "redis.console.prompt", { db });
}

/**
 * The console of a Redis tab: one line per run, through the safety gate.
 *
 * Its backend console (its own server connection) is opened when it is
 * first shown and closed when it unmounts (the Redis tab closes). A run
 * after the backend dropped the console (the connection was closed) shows
 * that error; the next run opens a new console in database `db`. Nothing is
 * ever run again on its own.
 *
 * Enter runs the line; Shift+Enter does nothing (one command per run).
 * Up / Down recall this session's lines, then the profile's Redis history.
 * Lines stay in memory: the backend's history (redacted) is the only place
 * they are stored.
 */
export function Console({ connection, db }: { connection: ConnectionView_Serialize; db: number }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const promptId = useId();
  const connId = connection.config.id;
  const usable = useConnectionUsable(connId);
  const env = envStyles(connection.config.environment);
  const [model] = useState(() => new ConsoleModel());
  const [entries, setEntries] = useState(model.entries);
  const [prompt, setPromptState] = useState({ db, inMulti: false });
  /** The prompt as last set (state lags a render): what a line is echoed with once its console is open. */
  const promptRef = useRef(prompt);
  const setPrompt = useCallback((p: { db: number; inMulti: boolean }) => {
    promptRef.current = p;
    setPromptState(p);
  }, []);
  /** The database outside any transaction: where a console reopened after a lost connection starts. */
  const committedDb = useRef(db);
  const [text, setText] = useState("");
  const [running, setRunning] = useState(false);
  /** Set at once (state lags a render): a second Enter before it re-renders runs nothing. */
  const busy = useRef(false);
  const [failure, setFailure] = useState<unknown>(null);
  const [pasteNote, setPasteNote] = useState(false);
  const logRef = useRef<HTMLDivElement>(null);
  const history = useHistory("", "redis");

  useEffect(() => {
    model.setProfileHistory((history.data ?? []).map((e) => e.sql));
  }, [model, history.data]);

  // The backend console: opened once (a new one after the backend dropped it).
  const session = useRef<string | null>(null);
  const opening = useRef<Promise<string> | null>(null);
  const alive = useRef(true);

  const openSession = useCallback((): Promise<string> => {
    if (session.current) return Promise.resolve(session.current);
    if (!opening.current) {
      const p = call(commands.redisOpenConsole(connId, db))
        .then((id) => {
          if (!alive.current) {
            closeQuietly(id);
            throw new IpcErrorException({ code: "session.not_found", params: { id }, detail: null });
          }
          session.current = id;
          // A new console starts in the tab's database, outside any transaction.
          committedDb.current = db;
          setPrompt({ db, inMulti: false });
          return id;
        })
        .finally(() => {
          if (opening.current === p) opening.current = null;
        });
      opening.current = p;
    }
    return opening.current;
  }, [connId, db, setPrompt]);

  useEffect(() => {
    alive.current = true;
    openSession().then(
      () => setFailure(null),
      (e: unknown) => {
        if (alive.current) setFailure(e);
      },
    );
    return () => {
      alive.current = false;
      const id = session.current;
      session.current = null;
      if (id) closeQuietly(id);
    };
  }, [openSession]);

  useEffect(() => {
    const log = logRef.current;
    if (log) log.scrollTop = log.scrollHeight;
  }, [entries, running]);

  const runGated = useGatedCall((token, sessionId: string, line: string) => call(commands.redisConsoleRun(sessionId, line, token)), connection);

  const run = async () => {
    const line = text;
    // Nothing is sent while the connection cannot be used (the input is disabled then too).
    if (!usable || busy.current || line.trim() === "") return;
    busy.current = true;
    model.addLine(line);
    setText("");
    setPasteNote(false);
    setFailure(null);
    setRunning(true);
    // Echoed with the prompt it runs under: read again once the console is open (a new one starts in `db`).
    let at = promptRef.current;
    let entry: Omit<ConsoleEntry, "id">;
    let notice: Omit<ConsoleEntry, "id"> | null = null;
    let sessionId: string | null = null;
    try {
      sessionId = await openSession();
      at = promptRef.current;
      const value = await runGated(sessionId, line);
      if (value === null) {
        entry = { line, db: at.db, inMulti: at.inMulti, elapsedMs: null, outcome: { kind: "not_run" } };
      } else {
        setPrompt({ db: value.db, inMulti: value.in_multi });
        if (!value.in_multi) committedDb.current = value.db;
        entry = { line, db: at.db, inMulti: at.inMulti, elapsedMs: value.elapsed_ms, outcome: { kind: "reply", reply: value.reply, warnings: value.warnings } };
      }
    } catch (error) {
      const code = errorCode(error);
      if (code === "session.not_found" && session.current === sessionId) {
        // The backend no longer has this console (its connection was closed): the next run opens
        // a new one in `db`, outside any transaction. The prompt says so before the next line is
        // typed, and nothing is run again.
        session.current = null;
        const lostTransaction = promptRef.current.inMulti;
        committedDb.current = db;
        setPrompt({ db, inMulti: false });
        notice = { line: "", db, inMulti: false, elapsedMs: null, outcome: { kind: "reopened", db, lostTransaction } };
      }
      // The console's connection was dropped (stopped, lost, timed out): the next line runs in a
      // reopened console, in the database outside the transaction, which is gone.
      if (code === "session.connection_lost" || code === "run.timeout") setPrompt({ db: committedDb.current, inMulti: false });
      entry = { line, db: at.db, inMulti: at.inMulti, elapsedMs: null, outcome: { kind: "error", error } };
    } finally {
      busy.current = false;
      setRunning(false);
    }
    model.addEntry(entry);
    if (notice) model.addEntry(notice);
    setEntries(model.entries);
  };

  const stop = () => {
    const id = session.current;
    if (id) call(commands.redisConsoleStop(id)).catch((e: unknown) => setFailure(e));
  };

  const clear = () => {
    model.clear();
    setEntries(model.entries);
  };

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      // Shift+Enter does nothing: one command per run.
      if (!e.shiftKey && !e.nativeEvent.isComposing) void run();
      return;
    }
    if (e.key === "ArrowUp" || e.key === "ArrowDown") {
      const next = model.recall(e.key === "ArrowUp" ? "up" : "down", text);
      e.preventDefault();
      if (next !== null) setText(next);
    }
  };

  /** A paste with line breaks keeps only its first non-blank line (one command per run). */
  const onPaste = (e: ClipboardEvent<HTMLInputElement>) => {
    const pasted = e.clipboardData.getData("text");
    if (!/[\r\n]/.test(pasted)) return;
    e.preventDefault();
    const first = pasted.split(/\r\n|\r|\n/).find((l) => l.trim() !== "") ?? "";
    const el = e.currentTarget;
    const start = el.selectionStart ?? text.length;
    const end = el.selectionEnd ?? start;
    setText(text.slice(0, start) + first + text.slice(end));
    model.resetRecall();
    setPasteNote(true);
  };

  return (
    <div className={cn("flex h-full min-h-0 flex-col border-t-2", env.border)}>
      <div role="toolbar" aria-label={t("redis.console.toolbar")} className="flex items-center gap-2 border-b px-2 py-1">
        <EnvBadge environment={connection.config.environment} />
        <span className="min-w-0 flex-1 truncate text-xs font-medium">{connection.config.name}</span>
        {running ? (
          <>
            <span className="text-xs text-muted-foreground">{t("redis.console.running")}</span>
            <Button size="xs" variant="outline" onClick={stop}>
              <Square />
              {t("redis.console.stop")}
            </Button>
          </>
        ) : null}
        <Button size="xs" variant="outline" onClick={clear}>
          <Eraser />
          {t("redis.console.clear")}
        </Button>
      </div>
      {failure ? (
        <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
          {errorText(failure)}
        </p>
      ) : null}
      <div ref={logRef} role="log" aria-label={t("redis.console.output")} className="min-h-0 flex-1 overflow-auto px-2 py-1 font-mono text-xs">
        <ol>
          {entries.map((e) => (
            <EntryView key={e.id} entry={e} />
          ))}
        </ol>
      </div>
      <div className="border-t px-2 py-1">
        <div className="flex items-center gap-2 font-mono text-xs">
          <span id={promptId} className="shrink-0 text-muted-foreground">
            {promptText(t, prompt.db, prompt.inMulti)}
          </span>
          <input
            {...codeInputProps}
            aria-label={t("redis.console.input")}
            aria-describedby={promptId}
            placeholder={t("redis.console.placeholder")}
            className="min-w-0 flex-1 bg-transparent py-1 outline-none"
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              model.resetRecall();
            }}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
          />
        </div>
        {pasteNote ? <p className="text-xs text-muted-foreground">{t("redis.console.one_line_paste")}</p> : null}
      </div>
    </div>
  );
}

/** A `redis.parse_error`'s position (UTF-16 offset into the line), if this is one. */
function parsePosition(error: unknown): number | null {
  if (errorCode(error) !== "redis.parse_error") return null;
  const err = error instanceof IpcErrorException ? error.error : (error as { params?: Record<string, string> });
  const n = Number(err.params?.position);
  return Number.isInteger(n) && n >= 0 ? n : null;
}

/** The line as typed, with the character at `position` underlined (a space past the end). */
function EchoLine({ line, position }: { line: string; position: number | null }) {
  if (position === null) return <span className="break-all whitespace-pre-wrap">{line}</span>;
  // Never split a surrogate pair.
  const code = line.charCodeAt(position);
  const end = code >= 0xd800 && code <= 0xdbff ? position + 2 : position + 1;
  return (
    <span className="break-all whitespace-pre-wrap">
      {line.slice(0, position)}
      <span data-parse-error className="underline decoration-destructive decoration-wavy decoration-2">
        {line.slice(position, end) || " "}
      </span>
      {line.slice(end)}
    </span>
  );
}

/** One line run, then its warnings above the reply, or why it failed or did not run. */
function EntryView({ entry }: { entry: ConsoleEntry }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { outcome } = entry;
  const position = outcome.kind === "error" ? parsePosition(outcome.error) : null;
  if (outcome.kind === "reopened") {
    return (
      <li className="border-b border-dashed py-1 font-sans text-muted-foreground last:border-b-0">
        {t(outcome.lostTransaction ? "redis.console.reopened_tx_lost" : "redis.console.reopened", { db: outcome.db })}
      </li>
    );
  }
  return (
    <li className="border-b border-dashed py-1 last:border-b-0">
      <div className="flex gap-2">
        <span className="shrink-0 text-muted-foreground">{promptText(t, entry.db, entry.inMulti)}</span>
        <EchoLine line={entry.line} position={position} />
      </div>
      {outcome.kind === "reply" ? (
        <>
          {outcome.warnings.map((w, i) => (
            <p key={i} className="font-sans text-amber-700 dark:text-amber-400">
              {errorText(w)}
            </p>
          ))}
          <ReplyTree reply={outcome.reply} />
          {entry.elapsedMs !== null ? <p className="font-sans text-[10px] text-muted-foreground">{t("redis.console.elapsed", { ms: entry.elapsedMs })}</p> : null}
        </>
      ) : outcome.kind === "error" ? (
        <div className="font-sans text-destructive">
          <p>{errorText(outcome.error)}</p>
          {position !== null ? <p>{t("redis.console.at_column", { column: position + 1 })}</p> : null}
        </div>
      ) : (
        <p className="font-sans text-muted-foreground">{t("redis.console.not_run")}</p>
      )}
    </li>
  );
}

/** Children of a container shown per click of "Show more". */
const CHILD_PAGE = 100;
/** A container starts open with at most this many children: 100 at the top, 10 inside another. */
const OPEN_TOP = 100;
const OPEN_NESTED = 10;

/** A child of a container: a reply after its prefix (`3) `, `3) field => `), or a map pair whose key is itself a container. */
type Child = { prefix: string; reply: KvReply } | { prefix: string; pair: [KvReply, KvReply] };

function isContainer(r: KvReply): r is Extract<KvReply, { t: "array" | "set" | "map" }> {
  return r.t === "array" || r.t === "set" || r.t === "map";
}

/** How many elements a container holds: those shown plus those omitted. */
function sizeOf(r: Extract<KvReply, { t: "array" | "set" | "map" }>): number {
  let n = 0;
  if (r.t === "map") for (const [k] of r.v) n += k.t === "omitted" ? k.v.count : 1;
  else for (const e of r.v) n += e.t === "omitted" ? e.v.count : 1;
  return n;
}

/** A reply that is not a container, as text (bytes by the display rule). */
function scalarText(t: TFunction, r: Exclude<KvReply, { t: "array" | "set" | "map" }>): string {
  switch (r.t) {
    case "nil":
      return t("redis.reply.nil");
    case "int":
      return t("redis.reply.int", { v: r.v });
    case "double":
      return t("redis.reply.double", { v: r.v });
    case "bool":
      return t(r.v ? "redis.reply.true" : "redis.reply.false");
    case "simple":
      return displayText(r.v);
    case "error":
      return t("redis.reply.error", { v: displayText(r.v) });
    case "bulk":
      return itemShownText(r.v);
    case "omitted":
      return t("redis.reply.omitted", { count: r.v.count });
  }
}

function containerText(t: TFunction, r: Extract<KvReply, { t: "array" | "set" | "map" }>): string {
  return t(`redis.reply.${r.t}`, { count: sizeOf(r) });
}

/** The children of a container, numbered from 1; an omitted marker has no number. */
function childrenOf(t: TFunction, r: Extract<KvReply, { t: "array" | "set" | "map" }>): Child[] {
  if (r.t !== "map") return r.v.map((e, i) => ({ prefix: e.t === "omitted" ? "" : `${i + 1}) `, reply: e }));
  return r.v.map(([k, v], i): Child => {
    if (k.t === "omitted") return { prefix: "", reply: k };
    if (isContainer(k)) return { prefix: `${i + 1}) `, pair: [k, v] };
    return { prefix: `${i + 1}) ${scalarText(t, k)} => `, reply: v };
  });
}

/**
 * A reply as a tree. A container with many children starts collapsed and
 * shows them [`CHILD_PAGE`] at a time, so a reply of 10,000 elements
 * renders a handful of rows. Arrow keys move between rows and open or
 * close them; Enter and Space toggle.
 */
function ReplyTree({ reply }: { reply: KvReply }) {
  const { t } = useTranslation();
  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    // Keys on a row only (a "Show more" button keeps its own).
    const item = e.target as HTMLElement;
    if (item.getAttribute("role") !== "treeitem") return;
    const items = Array.from(e.currentTarget.querySelectorAll<HTMLElement>('[role="treeitem"]'));
    const i = items.indexOf(item);
    const expanded = item.getAttribute("aria-expanded");
    const toggle = () => item.querySelector<HTMLElement>(":scope > [data-toggle]")?.click();
    let next: HTMLElement | null | undefined;
    switch (e.key) {
      case "ArrowDown":
        next = items[i + 1];
        break;
      case "ArrowUp":
        next = items[i - 1];
        break;
      case "Home":
        next = items[0];
        break;
      case "End":
        next = items.at(-1);
        break;
      case "ArrowRight":
        if (expanded === "false") toggle();
        else if (expanded === "true") next = items[i + 1];
        break;
      case "ArrowLeft":
        if (expanded === "true") toggle();
        else next = item.parentElement?.closest<HTMLElement>('[role="treeitem"]');
        break;
      case "Enter":
      case " ":
        toggle();
        break;
      default:
        return;
    }
    e.preventDefault();
    next?.focus();
  };
  return (
    <ul role="tree" aria-label={t("redis.console.reply")} onKeyDown={onKeyDown} className="py-0.5">
      <ReplyNode child={{ prefix: "", reply }} depth={0} />
    </ul>
  );
}

function ReplyNode({ child, depth }: { child: Child; depth: number }) {
  const { t } = useTranslation();
  const reply = "reply" in child ? child.reply : null;
  const container = reply && isContainer(reply) ? reply : null;
  const size = "pair" in child ? 2 : container ? container.v.length : 0;
  const [open, setOpen] = useState(() => size <= (depth === 0 ? OPEN_TOP : OPEN_NESTED));
  const [shown, setShown] = useState(CHILD_PAGE);
  const children = useMemo((): Child[] | null => {
    if ("pair" in child)
      return [
        { prefix: `${t("redis.reply.key")}: `, reply: child.pair[0] },
        { prefix: `${t("redis.reply.value")}: `, reply: child.pair[1] },
      ];
    return container && open ? childrenOf(t, container) : null;
  }, [child, container, open, t]);
  const rowClass = "rounded-sm px-1 outline-none focus-visible:ring-2 focus-visible:ring-ring";
  const tabIndex = depth === 0 ? 0 : -1;

  if (reply && !container) {
    const scalar = reply as Exclude<KvReply, { t: "array" | "set" | "map" }>;
    const text = scalarText(t, scalar);
    return (
      <li role="treeitem" aria-label={child.prefix + text} tabIndex={tabIndex} className={cn(rowClass, "pl-5")}>
        <span className="text-muted-foreground">{child.prefix}</span>
        <span className={cn("break-all whitespace-pre-wrap", reply.t === "error" && "text-destructive", reply.t === "omitted" && "text-muted-foreground italic")}>{text}</span>
        {reply.t === "bulk" && isPreview(reply.v) ? <span className="ml-1 font-sans text-muted-foreground">{t("redis.reply.preview", { total: reply.v.len })}</span> : null}
      </li>
    );
  }

  const label = container ? containerText(t, container) : "";
  const all = children ?? [];
  return (
    <li role="treeitem" aria-label={(child.prefix + label).trim()} aria-expanded={open} tabIndex={tabIndex} className={cn(rowClass)}>
      <div data-toggle className="flex cursor-pointer items-center" onClick={() => setOpen((o) => !o)}>
        {open ? <ChevronDown className="size-4 shrink-0" aria-hidden /> : <ChevronRight className="size-4 shrink-0" aria-hidden />}
        <span className="text-muted-foreground">{child.prefix}</span>
        <span>{label}</span>
      </div>
      {open ? (
        <ul role="group" className="pl-4">
          {all.slice(0, shown).map((c, i) => (
            <ReplyNode key={i} child={c} depth={depth + 1} />
          ))}
          {all.length > shown ? (
            <li role="none" className="pl-5">
              <Button size="xs" variant="ghost" onClick={() => setShown((n) => n + CHILD_PAGE)}>
                {t("redis.reply.show_more", { left: all.length - shown })}
              </Button>
            </li>
          ) : null}
        </ul>
      ) : null}
    </li>
  );
}
