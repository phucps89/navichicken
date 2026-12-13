import { Download, Upload } from "lucide-react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { useActiveProfileId } from "@/features/profile/queries";
import { ExportDialog } from "./ExportDialog";
import { ImportDialog } from "./ImportDialog";

/**
 * Settings → Profile backup: losing the keychain entry loses the profile
 * (spec §11.3), so this reminds the user to export regularly, and hosts the
 * export and import dialogs.
 */
export function BackupSection() {
  const { t } = useTranslation();
  const id = useId();
  const profile = useActiveProfileId();
  const [dialog, setDialog] = useState<"export" | "import" | null>(null);
  const close = (open: boolean) => open || setDialog(null);
  return (
    <section className="grid gap-2" aria-labelledby={`${id}-title`}>
      <div className="flex items-center gap-2">
        <Label id={`${id}-title`}>{t("transfer.backup.title")}</Label>
        <div className="ml-auto flex gap-2">
          <Button type="button" size="sm" variant="outline" disabled={profile === null} onClick={() => setDialog("export")}>
            <Upload />
            {t("transfer.backup.export")}
          </Button>
          <Button type="button" size="sm" variant="outline" onClick={() => setDialog("import")}>
            <Download />
            {t("transfer.backup.import")}
          </Button>
        </div>
      </div>
      <p className="text-sm text-muted-foreground">
        {profile === null ? t("transfer.backup.no_profile") : t("transfer.backup.description")}
      </p>
      <ExportDialog open={dialog === "export"} onOpenChange={close} />
      <ImportDialog open={dialog === "import"} onOpenChange={close} />
    </section>
  );
}
