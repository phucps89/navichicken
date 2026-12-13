import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { ObjectKind } from "@/ipc/bindings";
import { ObjectKindIcon, objectKindIcon } from "./objectKindIcon";

/** Every ObjectKind; `satisfies` makes a missing or unknown kind a type error. */
const ALL = {
  Database: true,
  Schema: true,
  Table: true,
  View: true,
  Procedure: true,
  Function: true,
  Trigger: true,
  Sequence: true,
  Index: true,
} satisfies Record<ObjectKind, true>;
const KINDS = Object.keys(ALL) as ObjectKind[];

describe("objectKindIcon", () => {
  it("gives every kind its own icon and colour, never an environment colour", () => {
    const icons = new Set(KINDS.map((k) => objectKindIcon(k).icon));
    const colors = new Set(KINDS.map((k) => objectKindIcon(k).className));
    expect(icons.size).toBe(KINDS.length);
    expect(colors.size).toBe(KINDS.length);
    for (const k of KINDS) {
      expect(objectKindIcon(k).className, k).not.toMatch(/red|orange|green|emerald|lime/);
      expect(objectKindIcon(k).className, k).toMatch(/dark:/);
    }
  });

  it("renders a decorative icon", () => {
    const { container } = render(<ObjectKindIcon kind="Trigger" />);
    const svg = container.querySelector("svg")!;
    expect(svg).toHaveAttribute("aria-hidden", "true");
    expect(svg).toHaveAttribute("data-kind", "Trigger");
    expect(svg.getAttribute("class")).toContain("lucide-zap");
  });
});
