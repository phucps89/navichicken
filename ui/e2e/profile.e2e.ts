/**
 * Profile round trip (spec §11.4, §15): create a profile and a connection,
 * export the profile, delete it, import the file into a new profile, and
 * connect again without typing the password. The profile is locked with a
 * master password, so the run also covers the vault used when there is no
 * Secret Service (Linux CI runners have none).
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect } from "@wdio/globals";
import { MYSQL, dataDir } from "./env.ts";
import {
  button,
  choice,
  chooseMenuItem,
  closeTopDialog,
  connectionItem,
  control,
  createConnection,
  createPassphraseProfile,
  filesContaining,
  iconButton,
  openConnection,
  profileButton,
  queueDialogPath,
  t,
  topDialog,
  typeInto,
  waitForDialogs,
  waitForText,
} from "./helpers.ts";

const PROFILE = "E2E profile";
const CONNECTION = "E2E MySQL";
const MASTER_PASSWORD = "e2e master password 1";
const EXPORT_PASSPHRASE = "e2e export passphrase 2";

describe("profile export and import", () => {
  const exportDir = fs.mkdtempSync(path.join(os.tmpdir(), "nc-e2e-export-"));
  const exportFile = path.join(exportDir, "e2e.ncprofile");

  it("starts with an empty data dir", async () => {
    await profileButton(null).waitForDisplayed();
    await waitForText(t("tree.no_profile"));
  });

  it("creates a profile locked with a master password", async () => {
    await createPassphraseProfile(PROFILE, MASTER_PASSWORD);
  });

  it("creates a connection and connects", async () => {
    await createConnection({ name: CONNECTION, db: MYSQL });
    await openConnection(CONNECTION);
  });

  it("exports the profile to an encrypted file", async () => {
    await iconButton(t("toolbar.settings")).click();
    const settings = await topDialog();
    await button(t("transfer.backup.export"), settings).click();
    const dialog = await topDialog();
    await waitForText(t("transfer.export.title"), dialog);
    await typeInto(await control(t("transfer.export.passphrase"), dialog), EXPORT_PASSPHRASE);
    await typeInto(await control(t("transfer.export.passphrase_confirm"), dialog), EXPORT_PASSPHRASE);
    await queueDialogPath(exportFile);
    await button(t("transfer.export.submit"), dialog).click();
    await waitForText(t("transfer.export.done", { count: 1 }), dialog);
    await closeTopDialog();
    await closeTopDialog();

    // The file exists and does not hold the database password in clear.
    expect(fs.existsSync(exportFile)).toBe(true);
    expect(filesContaining(exportDir, [MYSQL.password])).toEqual([]);
  });

  it("deletes the profile", async () => {
    await profileButton(PROFILE).click();
    await chooseMenuItem(t("profile.menu.delete"));
    const dialog = await topDialog();
    await waitForText(t("profile.delete.title"), dialog);
    await button(t("common.delete"), dialog).click();
    await waitForDialogs(0);
    await profileButton(null).waitForDisplayed();
    await connectionItem(CONNECTION).waitForExist({ reverse: true });
  });

  it("imports the file into a new profile", async () => {
    await iconButton(t("toolbar.settings")).click();
    const settings = await topDialog();
    await button(t("transfer.backup.import"), settings).click();
    const dialog = await topDialog();
    await waitForText(t("transfer.import.title"), dialog);
    await queueDialogPath(exportFile);
    await button(t("transfer.import.choose_file"), dialog).click();
    await waitForText(exportFile, dialog);
    await typeInto(await control(t("transfer.import.passphrase"), dialog), EXPORT_PASSPHRASE);
    await button(t("transfer.import.read"), dialog).click();

    // Preview: the connection is new; no profile is open, so it goes to a new one.
    await waitForText(CONNECTION, dialog);
    await waitForText(t("transfer.import.status_new"), dialog);
    expect(await choice(t("transfer.import.target_new"), dialog).isSelected()).toBe(true);
    await choice(t("profile.create.protection_passphrase"), dialog).click();
    await typeInto(await control(t("profile.create.passphrase"), dialog), MASTER_PASSWORD);
    await typeInto(await control(t("profile.create.passphrase_confirm"), dialog), MASTER_PASSWORD);
    await button(t("transfer.import.submit"), dialog).click();

    await waitForText(t("transfer.import.report.title"), dialog);
    await waitForText(t("transfer.import.report.imported", { count: 1 }), dialog);
    await closeTopDialog();
    await closeTopDialog();
    // The import opens the new profile, named after the exported one.
    await profileButton(PROFILE).waitForDisplayed();
  });

  it("connects with the imported password", async () => {
    await connectionItem(CONNECTION).waitForDisplayed();
    await openConnection(CONNECTION);
  });

  it("never writes the password in clear to the data dir or the logs", async () => {
    // Logging is on (the log file is checked too).
    expect(fs.readdirSync(path.join(dataDir(), "logs")).length).toBeGreaterThan(0);
    expect(filesContaining(dataDir(), [MYSQL.password, MASTER_PASSWORD, EXPORT_PASSPHRASE])).toEqual([]);
  });
});
