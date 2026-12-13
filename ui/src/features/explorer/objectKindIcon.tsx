import {
  Database,
  Eye,
  FolderTree,
  KeyRound,
  ListOrdered,
  type LucideIcon,
  SquareFunction,
  Table2,
  Workflow,
  Zap,
} from "lucide-react";
import type { DataSourceKind, ObjectKind } from "@/ipc/bindings";
import { cn } from "@/lib/utils";

/**
 * The icon and colour of each object kind, used everywhere an object is
 * shown: the explorer's group rows ("Tables (42)") and object rows, the ⌘P
 * finder and the table / DDL tab titles. Colours are distinct in light and
 * dark themes and avoid the environment colours (red / orange / green).
 * Postgres materialized views are `View` objects: they share its icon.
 */
export function objectKindIcon(kind: ObjectKind): { icon: LucideIcon; className: string } {
  switch (kind) {
    case "Database":
      return { icon: Database, className: "text-sky-600 dark:text-sky-400" };
    case "Schema":
      return { icon: FolderTree, className: "text-indigo-600 dark:text-indigo-400" };
    case "Table":
      return { icon: Table2, className: "text-blue-600 dark:text-blue-400" };
    case "View":
      return { icon: Eye, className: "text-violet-600 dark:text-violet-400" };
    case "Procedure":
      return { icon: Workflow, className: "text-cyan-700 dark:text-cyan-400" };
    case "Function":
      return { icon: SquareFunction, className: "text-fuchsia-600 dark:text-fuchsia-400" };
    case "Trigger":
      return { icon: Zap, className: "text-purple-600 dark:text-purple-400" };
    case "Sequence":
      return { icon: ListOrdered, className: "text-slate-600 dark:text-slate-300" };
    case "Index":
      return { icon: KeyRound, className: "text-yellow-700 dark:text-yellow-300" };
    default: {
      // Every ObjectKind is handled: a new one fails to compile here.
      const unhandled: never = kind;
      return unhandled;
    }
  }
}

/** The kind's icon (decorative: the text beside it names the object). */
export function ObjectKindIcon({ kind, className }: { kind: ObjectKind; className?: string }) {
  const { icon: Icon, className: color } = objectKindIcon(kind);
  return <Icon aria-hidden data-kind={kind} className={cn("size-4 shrink-0", color, className)} />;
}

/** A brand-neutral letter badge for a connection's driver (no third-party logos). */
export function DriverBadge({ kind, label }: { kind: DataSourceKind; label: string }) {
  return (
    <span
      aria-hidden
      data-driver={kind}
      title={label}
      className={cn(
        "shrink-0 rounded-sm border px-0.5 font-mono text-[9px] leading-tight font-semibold",
        kind === "MySql" ? "border-sky-500/60 text-sky-700 dark:text-sky-300" : "border-indigo-500/60 text-indigo-700 dark:text-indigo-300",
      )}
    >
      {label}
    </span>
  );
}
