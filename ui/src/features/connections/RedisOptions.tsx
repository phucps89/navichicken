import { useTranslation } from "react-i18next";
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { codeInputProps } from "@/lib/codeInput";
import { Field } from "./FormFields";

type Options = Record<string, string>;

/** The Redis default key separator (spec §15). */
export const DEFAULT_KEY_SEPARATOR = ":";
const MAX_DB = 4_294_967_295;

/** `options` with `key` set to `value`, or without `key` when `value` is `null`. */
function withOption(options: Options, key: string, value: string | null): Options {
  const next = { ...options };
  if (value === null) delete next[key];
  else next[key] = value;
  return next;
}

/**
 * The Redis driver options (`db`, `mode`, `key_separator`). Defaults are not
 * written: an empty database index is 0, standalone is the default mode, `:`
 * the default separator. A cluster has database 0 only and is never reached
 * through an SSH tunnel (spec §8.3).
 */
export function RedisOptions({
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
  const cluster = options.mode === "cluster";
  const id = (name: string) => `${idPrefix}-redis-${name}`;
  const clusterViaSsh = cluster && ssh;
  return (
    <div className="grid grid-cols-3 gap-3">
      <Field id={id("db")} label={t("connections.form.redis.db")} hint={cluster ? t("connections.form.redis.db_cluster_hint") : undefined}>
        <Input
          {...codeInputProps}
          id={id("db")}
          type="number"
          min={0}
          max={MAX_DB}
          placeholder="0"
          disabled={cluster}
          value={cluster ? "" : (options.db ?? "")}
          onChange={(e) => {
            const raw = e.target.value;
            const n = Math.trunc(Number(raw));
            const db = raw === "" || !Number.isFinite(n) ? null : String(Math.min(Math.max(n, 0), MAX_DB));
            onChange(withOption(options, "db", db));
          }}
        />
      </Field>
      <Field
        id={id("mode")}
        label={t("connections.form.redis.mode")}
        error={clusterViaSsh ? t("connections.form.redis.cluster_ssh_error") : undefined}
      >
        <NativeSelect
          id={id("mode")}
          value={cluster ? "cluster" : "standalone"}
          aria-invalid={clusterViaSsh || undefined}
          onChange={(e) =>
            onChange(
              e.target.value === "cluster"
                ? // A cluster only has database 0.
                  withOption(withOption(options, "db", null), "mode", "cluster")
                : withOption(options, "mode", null),
            )
          }
        >
          <option value="standalone">{t("connections.form.redis.mode_standalone")}</option>
          <option value="cluster">{t("connections.form.redis.mode_cluster")}</option>
        </NativeSelect>
      </Field>
      <Field id={id("separator")} label={t("connections.form.redis.key_separator")}>
        <Input
          {...codeInputProps}
          id={id("separator")}
          value={options.key_separator ?? DEFAULT_KEY_SEPARATOR}
          onChange={(e) =>
            onChange(
              withOption(
                options,
                "key_separator",
                e.target.value === DEFAULT_KEY_SEPARATOR ? null : e.target.value,
              ),
            )
          }
        />
      </Field>
    </div>
  );
}
