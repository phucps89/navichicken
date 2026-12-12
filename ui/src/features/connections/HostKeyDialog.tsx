import { useMutation } from "@tanstack/react-query";
import { ShieldAlert, ShieldQuestion } from "lucide-react";
import { useState } from "react";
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
import { commands, type HostKeyPrompt, type IpcError_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { useTauriEvent } from "@/ipc/events";

/** Event the backend emits when an SSH server's host key is seen for the first time. */
export const HOST_KEY_PROMPT_EVENT = "host-key-prompt";

/**
 * Asks whether to trust SSH host keys seen for the first time, one prompt at a
 * time. Closing the dialog counts as "Cancel". The backend gives up after
 * 120 s on its own; a late answer is then simply ignored.
 */
export function HostKeyDialog() {
  const { t } = useTranslation();
  const [queue, setQueue] = useState<HostKeyPrompt[]>([]);
  const answer = useMutation({
    mutationFn: ({ id, trust }: { id: string; trust: boolean }) => call(commands.answerHostKey(id, trust)),
    // An expired prompt needs nothing more: the connection attempt reports it.
    onSettled: (_d, _e, { id }) => setQueue((q) => q.filter((p) => p.prompt_id !== id)),
  });

  useTauriEvent<HostKeyPrompt>(HOST_KEY_PROMPT_EVENT, (prompt) => setQueue((q) => [...q, prompt]));

  const prompt = queue[0];
  const reply = (trust: boolean) => {
    if (prompt && !answer.isPending) answer.mutate({ id: prompt.prompt_id, trust });
  };

  return (
    <Dialog open={prompt !== undefined} onOpenChange={(open) => open || reply(false)}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <ShieldQuestion className="size-5 text-amber-600" aria-hidden />
            {t("host_key.title")}
          </DialogTitle>
          <DialogDescription>
            {prompt ? t("host_key.description", { host: prompt.host, port: prompt.port }) : null}
          </DialogDescription>
        </DialogHeader>
        {prompt ? (
          <dl className="grid gap-1 text-sm">
            <dt className="text-muted-foreground">{t("host_key.key_type")}</dt>
            <dd className="font-mono">{prompt.key_type}</dd>
            <dt className="text-muted-foreground">{t("host_key.fingerprint")}</dt>
            <dd className="font-mono break-all select-all">{prompt.fingerprint}</dd>
          </dl>
        ) : null}
        <DialogFooter>
          <Button type="button" variant="outline" disabled={answer.isPending} onClick={() => reply(false)}>
            {t("common.cancel")}
          </Button>
          <Button type="button" disabled={answer.isPending} onClick={() => reply(true)}>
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
