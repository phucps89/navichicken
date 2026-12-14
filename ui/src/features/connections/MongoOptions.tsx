import { useTranslation } from "react-i18next";
import { Input } from "@/components/ui/input";
import { codeInputProps } from "@/lib/codeInput";
import { Check, Field } from "./FormFields";

type Options = Record<string, string>;

/** `options` with `key` set to `value`, or without `key` when `value` is empty. */
function withOption(options: Options, key: string, value: string): Options {
  const next = { ...options };
  if (value === "") delete next[key];
  else next[key] = value;
  return next;
}

/**
 * The MongoDB driver options (`authSource`, `replicaSet`, `directConnection`).
 * Through an SSH tunnel the driver reaches one node only, so
 * `directConnection` is on and cannot be turned off (spec §8.3).
 */
export function MongoOptions({
  idPrefix,
  options,
  ssh,
  onChange,
}: {
  idPrefix: string;
  options: Options;
  ssh: boolean;
  onChange: (options: Options) => void;
}) {
  const { t } = useTranslation();
  const id = (name: string) => `${idPrefix}-mongo-${name}`;
  return (
    <>
      <div className="grid grid-cols-2 gap-3">
        <Field id={id("auth-source")} label={t("connections.form.mongo.auth_source")}>
          <Input
            {...codeInputProps}
            id={id("auth-source")}
            value={options.authSource ?? ""}
            onChange={(e) => onChange(withOption(options, "authSource", e.target.value))}
          />
        </Field>
        <Field id={id("replica-set")} label={t("connections.form.mongo.replica_set")}>
          <Input
            {...codeInputProps}
            id={id("replica-set")}
            value={options.replicaSet ?? ""}
            onChange={(e) => onChange(withOption(options, "replicaSet", e.target.value))}
          />
        </Field>
      </div>
      <Check
        id={id("direct")}
        label={t("connections.form.mongo.direct_connection")}
        checked={options.directConnection === "true"}
        disabled={ssh}
        hint={ssh ? t("connections.form.mongo.direct_ssh_hint") : undefined}
        onChange={(on) => onChange(withOption(options, "directConnection", on ? "true" : ""))}
      />
    </>
  );
}
