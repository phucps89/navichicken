import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useErrorText } from "@/ipc/client";
import { type SchemaDialog, useSchemaDialogs } from "../schemaActions";
import { AlterDatabaseDialog } from "./AlterDatabaseDialog";
import { CreateDatabaseDialog } from "./CreateDatabaseDialog";
import { CreateSchemaDialog } from "./CreateSchemaDialog";
import { DropSchemaDialog } from "./DropSchemaDialog";
import { RenameTableDialog } from "./RenameTableDialog";

/** The dialog opened from the explorer's menus. Mounted once, by the connection tree. */
export function SchemaDialogs() {
  const { t } = useTranslation();
  const dialog = useSchemaDialogs((s) => s.dialog);
  const show = useSchemaDialogs((s) => s.show);
  const pending = useSchemaDialogs((s) => s.pending !== null && s.pending === s.dialog);
  if (!dialog) return null;
  const name = dialog.kind === "rename_table" ? dialog.table.name : dialog.kind === "drop_schema" ? dialog.schema : undefined;
  return (
    <Dialog open onOpenChange={(open) => !open && !pending && show(null)}>
      <DialogContent aria-describedby={undefined} closeDisabled={pending}>
        <DialogHeader>
          <DialogTitle>
            {t(`schema_dialogs.${dialog.kind}_title`, { name: dialog.kind === "alter_database" ? dialog.database : name })}
          </DialogTitle>
        </DialogHeader>
        <Body dialog={dialog} onClose={() => show(null)} />
      </DialogContent>
    </Dialog>
  );
}

function Body({ dialog, onClose }: { dialog: SchemaDialog; onClose: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  switch (dialog.kind) {
    case "create_database":
      return <CreateDatabaseDialog connection={dialog.connection} />;
    case "alter_database":
      return <AlterDatabaseDialog connection={dialog.connection} database={dialog.database} />;
    case "create_schema":
      return <CreateSchemaDialog connection={dialog.connection} database={dialog.database} />;
    case "drop_schema":
      return <DropSchemaDialog connection={dialog.connection} database={dialog.database} schema={dialog.schema} />;
    case "rename_table":
      return <RenameTableDialog connection={dialog.connection} table={dialog.table} />;
    case "error":
      return (
        <>
          <p role="alert" className="text-sm text-destructive">
            {errorText(dialog.error)}
          </p>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose}>
              {t("common.close")}
            </Button>
          </DialogFooter>
        </>
      );
  }
}
