import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { Tab } from "@/app/tabsStore";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";

/** The sub-views of a Redis tab. */
export type RedisView = "keys" | "console" | "server";

const VIEWS: RedisView[] = ["keys", "console", "server"];

/**
 * A Redis tab: one database (`tab.redisDb`) of a connection, with its key
 * browser, console and server panel as sub-tabs. The sub-views are filled
 * in by the key browser, console and server panel.
 */
export function RedisTab({ tab }: { tab: Tab }) {
  const { t } = useTranslation();
  const [view, setView] = useState<RedisView>("keys");
  return (
    <Tabs value={view} onValueChange={(v) => setView(v as RedisView)} className="h-full gap-0">
      <TabsList aria-label={t("redis.tab.views", { db: tab.redisDb ?? 0 })} className="m-1">
        {VIEWS.map((v) => (
          <TabsTrigger key={v} value={v}>
            {t(`redis.tab.${v}`)}
          </TabsTrigger>
        ))}
      </TabsList>
      {VIEWS.map((v) => (
        <TabsContent key={v} value={v} className="min-h-0 border-t" />
      ))}
    </Tabs>
  );
}
