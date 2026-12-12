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
import { IpcErrorException, useErrorText } from "@/ipc/client";
import { HostKeyMismatchDialog } from "./HostKeyDialog";
import { useSessions } from "./sessionStore";

/** Why "Open" failed. A changed SSH host key gets its own red warning. */
export function OpenFailureDialog() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const failure = useSessions((s) => s.failure);
  const setFailure = useSessions((s) => s.setFailure);
  if (!failure) return null;
  const close = () => setFailure(null);
  const ipc = failure.error instanceof IpcErrorException ? failure.error.error : null;
  if (ipc?.code === "ssh.host_key_mismatch") return <HostKeyMismatchDialog error={ipc} onClose={close} />;
  return (
    <Dialog open onOpenChange={(open) => open || close()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("connections.open_failed", { name: failure.name })}</DialogTitle>
          <DialogDescription className="text-destructive">{errorText(failure.error)}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={close}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
