import type { Environment } from "@/ipc/bindings";

/** How a connection's environment is shown everywhere (tree badge, tab, editor bar). */
export interface EnvStyle {
  /** Tailwind classes for a filled badge (background + text). */
  color: string;
  /** i18n key of the environment's short name. */
  label: string;
  /** Tailwind class for a border in the environment colour. */
  border: string;
  /** Top border of the active editor tab, in the environment colour. */
  tabTop: string;
  /** Top border of an inactive editor tab: the environment colour, faded. */
  tabTopMuted: string;
}

// Literal class names (Tailwind only generates classes it can see in source).
const STYLES: Record<Environment, EnvStyle> = {
  Prod: {
    color: "bg-red-600 text-white",
    label: "env.prod",
    border: "border-red-600",
    tabTop: "border-t-red-600",
    tabTopMuted: "border-t-red-600/35",
  },
  Staging: {
    color: "bg-orange-500 text-white",
    label: "env.staging",
    border: "border-orange-500",
    tabTop: "border-t-orange-500",
    tabTopMuted: "border-t-orange-500/35",
  },
  Dev: {
    color: "bg-green-600 text-white",
    label: "env.dev",
    border: "border-green-600",
    tabTop: "border-t-green-600",
    tabTopMuted: "border-t-green-600/35",
  },
  Other: {
    color: "bg-gray-500 text-white",
    label: "env.other",
    border: "border-gray-500",
    tabTop: "border-t-gray-500",
    tabTopMuted: "border-t-gray-500/35",
  },
};

/** Prod red, Staging orange, Dev green, Other gray. */
export function envStyles(env: Environment): EnvStyle {
  return STYLES[env];
}
