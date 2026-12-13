import { useTranslation } from "react-i18next";
import type { Environment } from "@/ipc/bindings";
import { cn } from "@/lib/utils";
import { envStyles } from "./envStyles";

/** The environment's short name on its colour (tree, tabs, editor bar, status bar, confirm dialog). */
export function EnvBadge({ environment, className }: { environment: Environment; className?: string }) {
  const { t } = useTranslation();
  const env = envStyles(environment);
  return (
    <span className={cn("shrink-0 rounded px-1 text-[10px] leading-4 font-semibold", env.color, className)}>
      {t(env.label)}
    </span>
  );
}
