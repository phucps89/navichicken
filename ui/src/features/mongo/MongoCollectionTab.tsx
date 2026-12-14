import type { Tab } from "@/app/tabsStore";

/**
 * The documents of one collection (or view), `tab.target`, with its query
 * bar state in `tab.mongoState` (autosaved). The grid, JSON tree, query
 * bar and edits come with the document browser.
 */
export function MongoCollectionTab({ tab }: { tab: Tab }) {
  const target = tab.mongoState?.target ?? tab.target;
  return (
    <div className="flex h-full flex-col">
      <header className="border-b px-2 py-1 font-mono text-xs text-muted-foreground">
        {target ? `${target.database}.${target.collection}` : null}
      </header>
    </div>
  );
}
