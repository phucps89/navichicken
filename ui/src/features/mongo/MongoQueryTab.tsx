import type { Tab } from "@/app/tabsStore";

/**
 * A MongoDB find / aggregate editor on `tab.mongoState.target`, its texts
 * in `tab.mongoState` (autosaved). The editors, results and explain come
 * with the query editor.
 */
export function MongoQueryTab({ tab }: { tab: Tab }) {
  const target = tab.mongoState?.target ?? tab.target;
  return (
    <div className="flex h-full flex-col">
      <header className="border-b px-2 py-1 font-mono text-xs text-muted-foreground">
        {target ? `${target.database}.${target.collection}` : null}
      </header>
    </div>
  );
}
