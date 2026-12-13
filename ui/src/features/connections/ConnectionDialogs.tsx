import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { NameDialog } from "@/components/NameDialog";
import { ConnectionFormDialog } from "./ConnectionForm";
import { useConnectionsUi } from "./connectionsStore";
import { HostKeyDialog } from "./HostKeyDialog";
import { ConnectionLostDialog, OpenFailureDialog } from "./OpenFailureDialog";
import { useDeleteConnection, useDeleteGroup, useSaveGroup } from "./queries";
import { useConnectionEvents } from "./useConnectionEvents";

/**
 * The connection form, the group and delete dialogs opened from the tree, and
 * what opening a connection may show: host key prompts and open failures.
 */
export function ConnectionDialogs() {
  const { t } = useTranslation();
  useConnectionEvents();
  const dialog = useConnectionsUi((s) => s.dialog);
  const show = useConnectionsUi((s) => s.show);
  const saveGroup = useSaveGroup();
  const deleteGroup = useDeleteGroup();
  const deleteConnection = useDeleteConnection();
  const done = { onSuccess: () => show(null) };
  const closeWith = (reset: () => void) => (open: boolean) => {
    if (open) return;
    reset();
    show(null);
  };

  const naming = dialog?.kind === "new-group" || dialog?.kind === "rename-group";
  return (
    <>
      <ConnectionFormDialog />
      <HostKeyDialog />
      <OpenFailureDialog />
      <ConnectionLostDialog />
      <NameDialog
        open={naming}
        title={dialog?.kind === "rename-group" ? t("groups.rename_title") : t("groups.new_title")}
        label={t("groups.name")}
        initial={dialog?.kind === "rename-group" ? dialog.group.name : ""}
        submitLabel={t("common.save")}
        pending={saveGroup.isPending}
        error={saveGroup.error}
        onSubmit={(name) => {
          if (dialog?.kind === "rename-group") saveGroup.mutate({ ...dialog.group, name }, done);
          if (dialog?.kind === "new-group")
            saveGroup.mutate({ id: crypto.randomUUID(), name, parent_id: dialog.parentId, sort: 0 }, done);
        }}
        onOpenChange={closeWith(saveGroup.reset)}
      />
      <ConfirmDialog
        open={dialog?.kind === "delete-group"}
        title={t("groups.delete_title")}
        description={t("groups.delete_description", { name: dialog?.kind === "delete-group" ? dialog.group.name : "" })}
        confirmLabel={t("common.delete")}
        pending={deleteGroup.isPending}
        error={deleteGroup.error}
        onConfirm={() => dialog?.kind === "delete-group" && deleteGroup.mutate(dialog.group.id, done)}
        onOpenChange={closeWith(deleteGroup.reset)}
      />
      <ConfirmDialog
        open={dialog?.kind === "delete-connection"}
        title={t("connections.delete_title")}
        description={t("connections.delete_description", {
          name: dialog?.kind === "delete-connection" ? dialog.connection.config.name : "",
        })}
        confirmLabel={t("common.delete")}
        pending={deleteConnection.isPending}
        error={deleteConnection.error}
        onConfirm={() =>
          dialog?.kind === "delete-connection" && deleteConnection.mutate(dialog.connection.config.id, done)
        }
        onOpenChange={closeWith(deleteConnection.reset)}
      />
    </>
  );
}
