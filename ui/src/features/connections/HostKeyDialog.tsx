import { useMutation } from "@tanstack/react-query";
import { ShieldAlert, ShieldQuestion } from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useActiveProfileId } from "@/features/profile/queries";
import { commands, type HostKeyPrompt, type IpcError_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useTauriEvent } from "@/ipc/events";
import { cn } from "@/lib/utils";

/** Event the backend emits when an SSH server presents a host key it has not stored. */
export const HOST_KEY_PROMPT_EVENT = "host-key-prompt";
/** The backend counts an unanswered prompt as "no" after this long. */
export const HOST_KEY_PROMPT_TIMEOUT_MS = 120_000;

interface Pending {
  prompt: HostKeyPrompt;
  /** When the prompt arrived (`Date.now()`). */
  at: number;
}

/**
 * Asks whether to trust SSH host keys the profile has not stored, one prompt at
 * a time. Closing the dialog counts as "Cancel". A prompt disappears when the
 * backend stops waiting for it (`timeoutMs`) and when the profile changes.
 *
 * When the server already has a trusted key of another type, this is not a
 * first connection: the dialog warns in red and focuses Cancel.
 */
export function HostKeyDialog({ timeoutMs = HOST_KEY_PROMPT_TIMEOUT_MS }: { timeoutMs?: number }) {
  const { t } = useTranslation();
  const profile = useActiveProfileId();
  const [queue, setQueue] = useState<Pending[]>([]);
  const drop = (id: string) => setQueue((q) => q.filter((p) => p.prompt.prompt_id !== id));
  const answer = useMutation({
    mutationFn: ({ id, trust }: { id: string; trust: boolean }) => call(commands.answerHostKey(id, trust)),
    // An expired prompt needs nothing more: the connection attempt reports it.
    onSettled: (_d, _e, { id }) => drop(id),
  });

  useTauriEvent<HostKeyPrompt>(HOST_KEY_PROMPT_EVENT, (prompt) =>
    setQueue((q) => [...q, { prompt, at: Date.now() }]),
  );

  // The backend drops every waiting prompt when the profile is switched or
  // closed (its first load, from "unknown" to open, is not a switch).
  const [shownProfile, setShownProfile] = useState(profile);
  if (profile !== shownProfile) {
    setShownProfile(profile);
    if (shownProfile !== null) setQueue([]);
  }

  const head = queue[0];
  // Gone once the backend has stopped waiting for an answer.
  useEffect(() => {
    if (!head) return;
    const timer = setTimeout(() => drop(head.prompt.prompt_id), Math.max(0, head.at + timeoutMs - Date.now()));
    return () => clearTimeout(timer);
  }, [head, timeoutMs]);

  const prompt = head?.prompt;
  const keyTypeChanged = (prompt?.known_key_types.length ?? 0) > 0;
  const reply = (trust: boolean) => {
    if (prompt && !answer.isPending) answer.mutate({ id: prompt.prompt_id, trust });
  };

  return (
    <Dialog open={prompt !== undefined} onOpenChange={(open) => open || reply(false)}>
      <DialogContent
        role={keyTypeChanged ? "alertdialog" : "dialog"}
        className={cn(keyTypeChanged && "border-destructive")}
        onOpenAutoFocus={(e) => {
          if (!keyTypeChanged) return;
          // Trusting must be a deliberate choice here.
          e.preventDefault();
          (e.currentTarget as HTMLElement | null)?.querySelector<HTMLElement>("[data-host-key-cancel]")?.focus();
        }}
      >
        <DialogHeader>
          {keyTypeChanged ? (
            <DialogTitle className="flex items-center gap-2 text-destructive">
              <ShieldAlert className="size-5" aria-hidden />
              {t("host_key.other_type_title")}
            </DialogTitle>
          ) : (
            <DialogTitle className="flex items-center gap-2">
              <ShieldQuestion className="size-5 text-amber-600" aria-hidden />
              {t("host_key.title")}
            </DialogTitle>
          )}
          <DialogDescription className={cn(keyTypeChanged && "text-destructive")}>
            {prompt
              ? keyTypeChanged
                ? t("host_key.other_type_description", {
                    host: prompt.host,
                    port: prompt.port,
                    types: prompt.known_key_types.join(", "),
                  })
                : t("host_key.description", { host: prompt.host, port: prompt.port })
              : null}
          </DialogDescription>
        </DialogHeader>
        {prompt ? (
          <dl className="grid gap-1 text-sm">
            {keyTypeChanged ? (
              <>
                <dt className="text-muted-foreground">{t("host_key.known_types")}</dt>
                <dd className="font-mono">{prompt.known_key_types.join(", ")}</dd>
              </>
            ) : null}
            <dt className="text-muted-foreground">{t("host_key.key_type")}</dt>
            <dd className="font-mono">{prompt.key_type}</dd>
            <dt className="text-muted-foreground">{t("host_key.fingerprint")}</dt>
            <dd className="font-mono break-all select-all">{prompt.fingerprint}</dd>
          </dl>
        ) : null}
        <DialogFooter>
          <Button
            data-host-key-cancel
            type="button"
            variant="outline"
            disabled={answer.isPending}
            onClick={() => reply(false)}
          >
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            variant={keyTypeChanged ? "destructive" : "default"}
            disabled={answer.isPending}
            onClick={() => reply(true)}
          >
            {t("host_key.trust")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** The saved and presented fingerprints of an `ssh.host_key_mismatch` error. */
export function HostKeyMismatchDetails({ error }: { error: IpcError_Serialize }) {
  const { t } = useTranslation();
  return (
    <div className="grid gap-2 text-sm">
      <dl className="grid gap-1">
        <dt className="text-muted-foreground">{t("host_key.expected")}</dt>
        <dd className="font-mono break-all">{error.params.expected}</dd>
        <dt className="text-muted-foreground">{t("host_key.presented")}</dt>
        <dd className="font-mono break-all text-destructive">{error.params.presented}</dd>
      </dl>
      <p>{t("host_key.mismatch_hint")}</p>
    </div>
  );
}

/**
 * The SSH server's host key changed: shown in red, with no way to trust the
 * new key here. The old key must be deleted in Settings → Known hosts first.
 */
export function HostKeyMismatchDialog({ error, onClose }: { error: IpcError_Serialize; onClose: () => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open onOpenChange={(open) => open || onClose()}>
      <DialogContent role="alertdialog" className="border-destructive">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-destructive">
            <ShieldAlert className="size-5" aria-hidden />
            {t("host_key.mismatch_title")}
          </DialogTitle>
          <DialogDescription>
            {t("host_key.mismatch_description", { host: error.params.host ?? "", port: error.params.port ?? "" })}
          </DialogDescription>
        </DialogHeader>
        <HostKeyMismatchDetails error={error} />
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
