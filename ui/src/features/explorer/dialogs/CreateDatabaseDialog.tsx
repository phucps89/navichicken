import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type ConnectionView_Serialize, type DatabaseOptions } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { createDatabase } from "../schemaActions";
import { NameField, nameTooLong, SchemaForm, SelectField } from "./FormDialog";

export function useDatabaseOptions(connId: string) {
  return useQuery({
    queryKey: ["explorer", connId, "database_options"],
    queryFn: () => call(commands.databaseOptions(connId)),
  });
}

/** "Loading…" or the error while `database_options` is not there. */
export function OptionsStatus({ error }: { error: unknown }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  return error ? (
    <p role="alert" className="text-sm text-destructive">
      {errorText(error)}
    </p>
  ) : (
    <p className="text-sm text-muted-foreground">{t("explorer.loading")}</p>
  );
}

export function CreateDatabaseDialog({ connection }: { connection: ConnectionView_Serialize }) {
  const options = useDatabaseOptions(connection.config.id);
  return options.data ? <Form connection={connection} options={options.data} /> : <OptionsStatus error={options.error} />;
}

function Form({ connection, options }: { connection: ConnectionView_Serialize; options: DatabaseOptions }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const mysql = options.kind === "my_sql" ? options : null;
  const pg = options.kind === "postgres" ? options : null;
  const [name, setName] = useState("");
  const [charset, setCharset] = useState(mysql?.default_charset ?? "");
  const [collation, setCollation] = useState(mysql?.default_collation ?? "");
  const [owner, setOwner] = useState(pg?.current_user ?? "");
  const [encoding, setEncoding] = useState("");
  const [template, setTemplate] = useState("");
  const [locale, setLocale] = useState("");
  const selected = mysql?.charsets.find((c) => c.name === charset);
  const server = t("schema_dialogs.server_default");

  const submit = () =>
    createDatabase(client, connection, {
      kind: "create_database",
      name,
      charset: charset || null,
      collation: collation || null,
      owner: owner || null,
      encoding: encoding || null,
      locale: locale || null,
      template: template || null,
    });

  return (
    <SchemaForm
      submitLabel={t("schema_dialogs.create")}
      disabled={name === "" || nameTooLong(connection.config.kind, name)}
      onSubmit={submit}
    >
      <NameField kind={connection.config.kind} label={t("schema_dialogs.name")} value={name} onChange={setName} />
      {mysql ? (
        <>
          <SelectField
            label={t("schema_dialogs.charset")}
            value={charset}
            options={mysql.charsets.map((c) => c.name)}
            onChange={(next) => {
              setCharset(next);
              setCollation(mysql.charsets.find((c) => c.name === next)?.default_collation ?? "");
            }}
          />
          <SelectField
            label={t("schema_dialogs.collation")}
            value={collation}
            options={selected?.collations ?? []}
            onChange={setCollation}
          />
        </>
      ) : null}
      {pg ? (
        <>
          <SelectField label={t("schema_dialogs.owner")} value={owner} options={pg.roles} onChange={setOwner} />
          <SelectField label={t("schema_dialogs.encoding")} value={encoding} options={pg.encodings} empty={server} onChange={setEncoding} />
          <SelectField label={t("schema_dialogs.template")} value={template} options={pg.templates} empty={server} onChange={setTemplate} />
          {pg.templates.length > 0 ? (
            <SelectField label={t("schema_dialogs.locale")} value={locale} options={pg.locales} empty={server} onChange={setLocale} />
          ) : null}
        </>
      ) : null}
    </SchemaForm>
  );
}
