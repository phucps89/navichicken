import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { dropSchema } from "../schemaActions";
import { SchemaForm } from "./FormDialog";

export function DropSchemaDialog({
  connection,
  database,
  schema,
}: {
  connection: ConnectionView_Serialize;
  database: string;
  schema: string;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [cascade, setCascade] = useState(false);
  return (
    <SchemaForm destructive submitLabel={t("schema_dialogs.drop")} onSubmit={() => dropSchema(client, connection, database, schema, cascade)}>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={cascade} onChange={(e) => setCascade(e.target.checked)} />
        {t("schema_dialogs.cascade")}
      </label>
      {cascade ? <p className="text-sm font-medium text-red-600">{t("schema_dialogs.cascade_warning")}</p> : null}
    </SchemaForm>
  );
}
