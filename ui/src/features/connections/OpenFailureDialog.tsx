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
import type { IpcError_Serialize } from "@/ipc/bindings";
import { IpcErrorException, useErrorText } from "@/ipc/client";
import { HostKeyMismatchDialog } from "./HostKeyDialog";
import { useConnections } from "./queries";
import { useSessions } from "./sessionStore";

const HOST_KEY_MISMATCH = "ssh.host_key_mismatch";

/** Why "Open" failed. A changed SSH host key gets its own red warning. */
export function OpenFailureDialog() {
  const { t } = useTranslation();
  const failure = useSessions((s) => s.failure);
  const setFailure = useSessions((s) => s.setFailure);
  if (!failure) return null;
  const ipc = failure.error instanceof IpcErrorException ? failure.error.error : null;
  return (
    <ErrorDialog
      title={t("connections.open_failed", { name: failure.name })}
      error={ipc ?? failure.error}
      onClose={() => setFailure(null)}
    />
  );
}

/**
 * An open connection's SSH tunnel gave up reconnecting. A changed host key
 * (possible interception) gets the red warning; "Open again" is in the tree.
 */
export function ConnectionLostDialog() {
  const { t } = useTranslation();
  const lost = useSessions((s) => s.lost);
  const setLost = useSessions((s) => s.setLost);
  const { data: connections } = useConnections();
  if (!lost) return null;
  const name = connections?.find((c) => c.config.id === lost.connId)?.config.name ?? "";
  return (
    <ErrorDialog title={t("connections.lost_title", { name })} error={lost.error} onClose={() => setLost(null)} />
  );
}

function ErrorDialog({ title, error, onClose }: { title: string; error: unknown; onClose: () => void }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  if ((error as IpcError_Serialize | null)?.code === HOST_KEY_MISMATCH) {
    return <HostKeyMismatchDialog error={error as IpcError_Serialize} onClose={onClose} />;
  }
  return (
    <Dialog open onOpenChange={(open) => open || onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription className="text-destructive">{errorText(error)}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
