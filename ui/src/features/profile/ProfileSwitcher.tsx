import { ChevronDown, Pencil, Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { ProfileMeta } from "@/ipc/bindings";
import { useProfileUi } from "./profileStore";
import { useOpenProfile, useProfiles } from "./queries";

/** Opens a profile: keychain profiles directly, passphrase profiles through the unlock dialog. */
export function useSwitchProfile() {
  const show = useProfileUi((s) => s.show);
  const setOpenError = useProfileUi((s) => s.setOpenError);
  const open = useOpenProfile();
  return (profile: ProfileMeta) => {
    setOpenError(null);
    if (profile.protection === "passphrase") {
      show({ kind: "unlock", profile });
    } else {
      open.mutate({ id: profile.id, passphrase: null }, { onError: setOpenError });
    }
  };
}

/** Toolbar dropdown: the open profile, the others to switch to, and profile actions. */
export function ProfileSwitcher() {
  const { t } = useTranslation();
  const { data } = useProfiles();
  const show = useProfileUi((s) => s.show);
  const switchTo = useSwitchProfile();
  const profiles = data?.profiles ?? [];
  const active = profiles.find((p) => p.id === data?.active) ?? null;

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" size="sm" disabled={!data}>
          {t("toolbar.profile", { name: active?.name ?? t("toolbar.no_profile") })}
          <ChevronDown />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="min-w-56">
        {profiles.length > 0 ? <DropdownMenuLabel>{t("profile.menu.switch")}</DropdownMenuLabel> : null}
        {profiles.map((p) => (
          <DropdownMenuCheckboxItem
            key={p.id}
            checked={p.id === active?.id}
            onSelect={() => p.id !== active?.id && switchTo(p)}
          >
            {p.name}
          </DropdownMenuCheckboxItem>
        ))}
        {profiles.length > 0 ? <DropdownMenuSeparator /> : null}
        <DropdownMenuItem onSelect={() => show({ kind: "create" })}>
          <Plus />
          {t("profile.menu.create")}
        </DropdownMenuItem>
        {active ? (
          <>
            <DropdownMenuItem onSelect={() => show({ kind: "rename", profile: active })}>
              <Pencil />
              {t("profile.menu.rename")}
            </DropdownMenuItem>
            <DropdownMenuItem variant="destructive" onSelect={() => show({ kind: "delete", profile: active })}>
              <Trash2 />
              {t("profile.menu.delete")}
            </DropdownMenuItem>
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
