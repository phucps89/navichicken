import type { IpcError_Serialize, KvReply } from "@/ipc/bindings";

/** Most entries a console keeps on screen (and lines it keeps to recall); older ones are dropped. */
export const MAX_ENTRIES = 1000;

/** How one line ended. */
export type ConsoleOutcome =
  /** It ran: the server's reply, and the backend's warnings about it (shown above it). */
  | { kind: "reply"; reply: KvReply; warnings: IpcError_Serialize[] }
  /** It failed (parse error, lost connection, timeout...): the IPC error. */
  | { kind: "error"; error: unknown }
  /** The user cancelled the confirmation, or the safety gate blocked it: nothing was sent. */
  | { kind: "not_run" }
  /**
   * A notice, not a line: the backend console is gone, so the next line runs in a new console in
   * database `db`; `lostTransaction` when a `MULTI` was open.
   */
  | { kind: "reopened"; db: number; lostTransaction: boolean };

/** One line run in the console and how it ended. */
export interface ConsoleEntry {
  id: number;
  /** The line as typed (kept in memory only: it may hold a secret). */
  line: string;
  /** The database the line was run in, and whether a `MULTI` was open (the prompt shown with it). */
  db: number;
  inMulti: boolean;
  /** Server time of the line, when it ran. */
  elapsedMs: number | null;
  outcome: ConsoleOutcome;
}

/**
 * What a console shows and recalls. Entries are replaced, never changed in
 * place, so each change gives a new `entries` array. Lines live in memory
 * only: the profile history (`HistoryRepo`, redacted) is the only place a
 * line is stored, and recall reads it back as the backend returns it.
 */
export class ConsoleModel {
  private list: readonly ConsoleEntry[] = [];
  private nextId = 1;
  /** Lines run in this console, oldest first. */
  private lines: string[] = [];
  /** The profile's Redis history, newest first. */
  private profile: string[] = [];
  /** Position in [`recallList`] while recalling; -1: not recalling. */
  private pos = -1;
  /** The text typed before recalling, given back by Down past the newest line. */
  private draft = "";

  get entries(): readonly ConsoleEntry[] {
    return this.list;
  }

  /** Records `line` as run, for recall (the same line twice in a row is kept once); ends any recall. */
  addLine(line: string) {
    if (this.lines.at(-1) !== line) {
      this.lines.push(line);
      if (this.lines.length > MAX_ENTRIES) this.lines.splice(0, this.lines.length - MAX_ENTRIES);
    }
    this.resetRecall();
  }

  /** Adds how a line ended, dropping the oldest entries past [`MAX_ENTRIES`]. */
  addEntry(entry: Omit<ConsoleEntry, "id">): ConsoleEntry {
    const added = { ...entry, id: this.nextId++ };
    const next = [...this.list, added];
    this.list = next.length > MAX_ENTRIES ? next.slice(next.length - MAX_ENTRIES) : next;
    return added;
  }

  /** Empties the screen; the lines stay to recall. */
  clear() {
    this.list = [];
  }

  /** The profile's Redis history lines, newest first (`search_history`, at most 200). */
  setProfileHistory(lines: string[]) {
    this.profile = lines;
  }

  /** Ends a recall (the user typed): the next Up starts again from the newest line. */
  resetRecall() {
    this.pos = -1;
  }

  /** This session's lines, newest first, then the profile's; each line once. */
  private recallList(): string[] {
    const seen = new Set<string>();
    const out: string[] = [];
    for (const line of [...this.lines].reverse().concat(this.profile)) {
      if (seen.has(line)) continue;
      seen.add(line);
      out.push(line);
    }
    return out;
  }

  /**
   * The line to show after Up (older) or Down (newer), `current` being the
   * text in the prompt; `null` when there is nothing further that way.
   * Down past the newest line gives back the text typed before recalling.
   */
  recall(direction: "up" | "down", current: string): string | null {
    const list = this.recallList();
    if (direction === "up") {
      if (this.pos + 1 >= list.length) return null;
      if (this.pos === -1) this.draft = current;
      this.pos += 1;
      return list[this.pos]!;
    }
    if (this.pos === -1) return null;
    this.pos -= 1;
    return this.pos === -1 ? this.draft : list[this.pos]!;
  }
}
