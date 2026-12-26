import { useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { alterDatabase } from "../schemaActions";
import { OptionsStatus, useDatabaseOptions } from "./CreateDatabaseDialog";
import { SchemaForm, SelectField } from "./FormDialog";

/** MySQL only. Nothing is preselected: the database's own charset is not known. */
export function AlterDatabaseDialog({ connection, database }: { connection: ConnectionView_Serialize; database: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const options = useDatabaseOptions(connection.config.id);
  const [charset, setCharset] = useState("");
  const [collation, setCollation] = useState("");
  if (options.data?.kind !== "my_sql") return <OptionsStatus error={options.error} />;
  const { charsets } = options.data;
  return (
    <SchemaForm
      submitLabel={t("schema_dialogs.save")}
      disabled={charset === ""}
      onSubmit={() => alterDatabase(client, connection, database, charset, collation)}
    >
      <p className="text-sm text-muted-foreground">{t("schema_dialogs.alter_database_hint")}</p>
      <SelectField
        label={t("schema_dialogs.charset")}
        value={charset}
        options={charsets.map((c) => c.name)}
        empty={t("schema_dialogs.choose")}
        onChange={(next) => {
          setCharset(next);
          setCollation(charsets.find((c) => c.name === next)?.default_collation ?? "");
        }}
      />
      <SelectField
        label={t("schema_dialogs.collation")}
        value={collation}
        options={charsets.find((c) => c.name === charset)?.collations ?? []}
        onChange={setCollation}
      />
    </SchemaForm>
  );
}
