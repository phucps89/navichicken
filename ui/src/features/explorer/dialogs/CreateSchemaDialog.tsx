import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { createSchema } from "../schemaActions";
import { NameField, nameTooLong, SchemaForm } from "./FormDialog";

export function CreateSchemaDialog({ connection, database }: { connection: ConnectionView_Serialize; database: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [name, setName] = useState("");
  return (
    <SchemaForm
      submitLabel={t("schema_dialogs.create")}
      disabled={name === "" || nameTooLong(connection.config.kind, name)}
      onSubmit={() => createSchema(client, connection, database, name)}
    >
      <NameField kind={connection.config.kind} label={t("schema_dialogs.name")} value={name} onChange={setName} />
    </SchemaForm>
  );
}
