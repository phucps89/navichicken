import { useTranslation } from "react-i18next";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { SHORTCUT_AREAS, SHORTCUTS, type ShortcutId, shortcutLabel } from "@/lib/shortcuts";
import { useUiStore } from "@/stores/ui";

/** Every shortcut of the registry, grouped by area, with this platform's keys (⌘/Ctrl+/). */
export function ShortcutsDialog() {
  const { t } = useTranslation();
  const open = useUiStore((s) => s.shortcutsOpen);
  const setOpen = useUiStore((s) => s.setShortcutsOpen);
  const ids = Object.keys(SHORTCUTS) as ShortcutId[];
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{t("shortcuts.title")}</DialogTitle>
          <DialogDescription>{t("shortcuts.description")}</DialogDescription>
        </DialogHeader>
        {SHORTCUT_AREAS.map((area) => (
          <section key={area} aria-labelledby={`shortcuts-${area}`} className="grid gap-1">
            <h3 id={`shortcuts-${area}`} className="text-sm font-medium">
              {t(`shortcuts.area.${area}`)}
            </h3>
            <dl className="grid grid-cols-[1fr_auto] gap-x-4 gap-y-1 text-sm">
              {ids
                .filter((id) => SHORTCUTS[id].area === area)
                .map((id) => (
                  <div key={id} className="contents">
                    <dt>{t(`shortcuts.action.${id.replace(".", "_")}`)}</dt>
                    <dd>
                      <kbd className="rounded border bg-muted px-1.5 py-0.5 font-mono text-xs">{shortcutLabel(id)}</kbd>
                    </dd>
                  </div>
                ))}
            </dl>
          </section>
        ))}
      </DialogContent>
    </Dialog>
  );
}
