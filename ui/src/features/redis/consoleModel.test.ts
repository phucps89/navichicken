import { describe, expect, it } from "vitest";
import { ConsoleModel, MAX_ENTRIES } from "./consoleModel";

function entry(line: string) {
  return { line, db: 0, inMulti: false, elapsedMs: 1, outcome: { kind: "reply" as const, reply: { t: "simple" as const, v: "OK" }, warnings: [] } };
}

describe("ConsoleModel", () => {
  it("consoleModel_history_recall_up_down", () => {
    const m = new ConsoleModel();
    m.setProfileHistory(["p1", "b", "p2"]);
    m.addLine("a");
    m.addLine("b");

    // Up: this session's lines, newest first, then the profile's; a line already offered is skipped.
    expect(m.recall("up", "draft")).toBe("b");
    expect(m.recall("up", "b")).toBe("a");
    expect(m.recall("up", "a")).toBe("p1");
    expect(m.recall("up", "p1")).toBe("p2");
    // Past the oldest: nothing more.
    expect(m.recall("up", "p2")).toBeNull();

    // Down walks back and ends on the text typed before recalling.
    expect(m.recall("down", "p2")).toBe("p1");
    expect(m.recall("down", "p1")).toBe("a");
    expect(m.recall("down", "a")).toBe("b");
    expect(m.recall("down", "b")).toBe("draft");
    expect(m.recall("down", "draft")).toBeNull();

    // Typing ends the recall: Up starts again from the newest line, keeping the new text.
    m.recall("up", "x");
    m.resetRecall();
    expect(m.recall("up", "typed")).toBe("b");
    expect(m.recall("down", "b")).toBe("typed");

    // A new line is the newest; the same line twice in a row is kept once.
    m.addLine("c");
    m.addLine("c");
    expect(m.recall("up", "")).toBe("c");
    expect(m.recall("up", "c")).toBe("b");

    // Nothing to recall: null both ways.
    const empty = new ConsoleModel();
    expect(empty.recall("up", "")).toBeNull();
    expect(empty.recall("down", "")).toBeNull();
  });

  it("keeps at most 1,000 entries, and clearing keeps the recall", () => {
    const m = new ConsoleModel();
    for (let i = 0; i < MAX_ENTRIES + 5; i++) {
      m.addLine(`GET k${i}`);
      m.addEntry(entry(`GET k${i}`));
    }
    expect(m.entries).toHaveLength(MAX_ENTRIES);
    expect(m.entries[0]!.line).toBe("GET k5");
    expect(m.entries.at(-1)!.line).toBe(`GET k${MAX_ENTRIES + 4}`);
    // Each entry has its own id.
    expect(new Set(m.entries.map((e) => e.id)).size).toBe(MAX_ENTRIES);

    const before = m.entries;
    m.clear();
    expect(m.entries).toHaveLength(0);
    // A change gives a new array (React sees it); the old one is untouched.
    expect(before).toHaveLength(MAX_ENTRIES);
    expect(m.recall("up", "")).toBe(`GET k${MAX_ENTRIES + 4}`);
  });
});
