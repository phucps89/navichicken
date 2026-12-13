import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Download, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { commands, type KnownHost } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { useActiveProfileId } from "@/features/profile/queries";

const knownHostsKey = (profile: string | null) => ["known-hosts", profile] as const;

/**
 * Settings → Known hosts: the SSH host keys trusted in the open profile. A
 * changed server key can only be accepted after its old key is deleted here.
 */
export function KnownHostsSection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const profile = useActiveProfileId();
  const client = useQueryClient();
  const hosts = useQuery({
    queryKey: knownHostsKey(profile),
    queryFn: () => call(commands.listKnownHosts()),
    enabled: profile !== null,
  });
  const refresh = () => client.invalidateQueries({ queryKey: ["known-hosts"] });
  const remove = useMutation({
    mutationFn: (h: KnownHost) => call(commands.deleteKnownHost(h.host, h.port, h.key_type)),
    onSuccess: refresh,
  });
  const importFile = useMutation({ mutationFn: () => call(commands.importKnownHosts()), onSuccess: refresh });
  const error = hosts.error ?? remove.error ?? importFile.error;

  return (
    <section className="grid gap-2" aria-labelledby="settings-known-hosts">
      <div className="flex items-center gap-2">
        <Label id="settings-known-hosts">{t("known_hosts.title")}</Label>
        <Button
          type="button"
          size="sm"
          variant="outline"
          className="ml-auto"
          disabled={profile === null || importFile.isPending}
          onClick={() => importFile.mutate()}
        >
          <Download />
          {t("known_hosts.import")}
        </Button>
      </div>
      <p className="text-sm text-muted-foreground">
        {profile === null ? t("known_hosts.no_profile") : t("known_hosts.description")}
      </p>
      {importFile.data !== undefined ? (
        <p role="status" className="text-sm">
          {t("known_hosts.imported", { count: importFile.data })}
        </p>
      ) : null}
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(error)}
        </p>
      ) : null}
      {profile !== null && hosts.data?.length === 0 ? (
        <p className="text-sm text-muted-foreground">{t("known_hosts.empty")}</p>
      ) : null}
      {hosts.data && hosts.data.length > 0 ? (
        <div className="max-h-56 overflow-auto rounded-md border">
          <table className="w-full text-sm">
            <thead className="sticky top-0 bg-background text-left text-muted-foreground">
              <tr>
                <th className="px-2 py-1 font-medium">{t("known_hosts.host")}</th>
                <th className="px-2 py-1 font-medium">{t("known_hosts.key_type")}</th>
                <th className="px-2 py-1 font-medium">{t("known_hosts.fingerprint")}</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {hosts.data.map((h) => (
                <tr key={`${h.host}:${h.port}:${h.key_type}`} className="border-t">
                  <td className="px-2 py-1 whitespace-nowrap">{`${h.host}:${h.port}`}</td>
                  <td className="px-2 py-1 font-mono text-xs">{h.key_type}</td>
                  <td className="px-2 py-1 font-mono text-xs break-all">{h.fingerprint_sha256}</td>
                  <td className="px-1 py-1">
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      aria-label={t("known_hosts.delete", { host: `${h.host}:${h.port}` })}
                      title={t("known_hosts.delete", { host: `${h.host}:${h.port}` })}
                      disabled={remove.isPending}
                      onClick={() => remove.mutate(h)}
                    >
                      <Trash2 />
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
    </section>
  );
}
