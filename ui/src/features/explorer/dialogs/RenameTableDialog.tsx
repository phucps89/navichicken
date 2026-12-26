import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConnectionView_Serialize, TableRef_Serialize } from "@/ipc/bindings";
import { renameTable } from "../schemaActions";
import { NameField, nameTooLong, SchemaForm } from "./FormDialog";

export function RenameTableDialog({ connection, table }: { connection: ConnectionView_Serialize; table: TableRef_Serialize }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [name, setName] = useState(table.name);
  return (
    <SchemaForm
      submitLabel={t("schema_dialogs.rename")}
      disabled={name === "" || name === table.name || nameTooLong(connection.config.kind, name)}
      onSubmit={() => renameTable(client, connection, table, name)}
    >
      <NameField kind={connection.config.kind} label={t("schema_dialogs.new_name")} value={name} onChange={setName} />
      {connection.config.kind === "MySql" ? (
        <p className="text-sm text-amber-700">{t("schema_dialogs.mysql_rename_warning")}</p>
      ) : null}
    </SchemaForm>
  );
}
