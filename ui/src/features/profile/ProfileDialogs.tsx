import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useAppSettings } from "@/app/queries";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { NameDialog } from "@/components/NameDialog";
import { CreateProfileDialog } from "./CreateProfileDialog";
import { useSwitchProfile } from "./ProfileSwitcher";
import { useProfileUi } from "./profileStore";
import { useDeleteProfile, useProfiles, useRenameProfile } from "./queries";
import { UnlockDialog } from "./UnlockDialog";

/**
 * Hosts the profile dialogs and, once per app start, reopens the last profile:
 * directly when it uses the keychain, through the unlock dialog otherwise.
 */
export function ProfileDialogs() {
  const { t } = useTranslation();
  const dialog = useProfileUi((s) => s.dialog);
  const show = useProfileUi((s) => s.show);
  const close = (open: boolean) => open || show(null);
  const rename = useRenameProfile();
  const remove = useDeleteProfile();
  useReopenLastProfile();

  return (
    <>
      <CreateProfileDialog open={dialog?.kind === "create"} onOpenChange={close} />
      <UnlockDialog profile={dialog?.kind === "unlock" ? dialog.profile : null} onOpenChange={close} />
      <NameDialog
        open={dialog?.kind === "rename"}
        title={t("profile.rename.title")}
        label={t("profile.create.name")}
        initial={dialog?.kind === "rename" ? dialog.profile.name : ""}
        submitLabel={t("common.save")}
        pending={rename.isPending}
        error={rename.error}
        onSubmit={(name) =>
          dialog?.kind === "rename" &&
          rename.mutate({ id: dialog.profile.id, name }, { onSuccess: () => show(null) })
        }
        onOpenChange={(open) => {
          if (!open) rename.reset();
          close(open);
        }}
      />
      <ConfirmDialog
        open={dialog?.kind === "delete"}
        title={t("profile.delete.title")}
        description={t("profile.delete.description", { name: dialog?.kind === "delete" ? dialog.profile.name : "" })}
        confirmLabel={t("common.delete")}
        pending={remove.isPending}
        error={remove.error}
        onConfirm={() => dialog?.kind === "delete" && remove.mutate(dialog.profile.id, { onSuccess: () => show(null) })}
        onOpenChange={(open) => {
          if (!open) remove.reset();
          close(open);
        }}
      />
    </>
  );
}

function useReopenLastProfile() {
  const { data: profiles } = useProfiles();
  const { data: settings } = useAppSettings();
  const switchTo = useSwitchProfile();
  const tried = useRef(false);
  useEffect(() => {
    if (tried.current || !profiles || !settings) return;
    tried.current = true;
    if (profiles.active) return;
    const last = profiles.profiles.find((p) => p.id === settings.last_profile);
    if (last) switchTo(last);
  }, [profiles, settings, switchTo]);
}
