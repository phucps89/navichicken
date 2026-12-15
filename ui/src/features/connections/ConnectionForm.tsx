import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { AlertTriangle, FolderOpen, Info, Lightbulb } from "lucide-react";
import { type ClipboardEvent, type FormEvent, type ReactNode, useId, useState } from "react";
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
import { Input } from "@/components/ui/input";
import { NativeSelect } from "@/components/ui/native-select";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Textarea } from "@/components/ui/textarea";
import type {
  ConnectionConfig_Serialize,
  ConnectionView_Serialize,
  DataSourceKind,
  Endpoint,
  SecretFlags,
  SshAuth,
  SshConfig,
  TlsMode,
} from "@/ipc/bindings";
import { useAppInfo } from "@/app/queries";
import { useErrorText } from "@/ipc/client";
import { useConnectionsUi } from "./connectionsStore";
import { Check, Field } from "./FormFields";
import {
  EMPTY_SECRET,
  ENVIRONMENTS,
  defaultPort,
  hasOptionFields,
  type KindChoice,
  kindChoices,
  newConfig,
  optionsToText,
  prodWithoutTls,
  type SecretField,
  secretUpdate,
  suggestsRdsTls,
  supportsClientCert,
  supportsUnixSocket,
  textToOptions,
  tlsChoices,
} from "./formModel";
import { MongoOptions } from "./MongoOptions";
import { useGroups, useParseUri, useSaveConnection, useTestConnection } from "./queries";
import { RedisOptions } from "./RedisOptions";
import { useSessions } from "./sessionStore";
import { TestConnectionPanel } from "./TestConnectionPanel";
import { groupPaths } from "./tree";
import { codeInputProps } from "@/lib/codeInput";

type SecretName = keyof SecretFlags;

const NO_SECRETS: SecretFlags = {
  db_password: false,
  ssh_password: false,
  ssh_key_passphrase: false,
  ssh_private_key: false,
  tls_client_key: false,
};

const EMPTY_SECRETS: Record<SecretName, SecretField> = {
  db_password: EMPTY_SECRET,
  ssh_password: EMPTY_SECRET,
  ssh_key_passphrase: EMPTY_SECRET,
  ssh_private_key: EMPTY_SECRET,
  tls_client_key: EMPTY_SECRET,
};

const MAX_PORT = 65535;
const MAX_SECS = 2_147_483_647;

/** Non-negative integer from a number input, capped at `max` (empty → 0). */
function intValue(raw: string, max: number): number {
  const n = Math.trunc(Number(raw));
  return Number.isFinite(n) ? Math.min(Math.max(n, 0), max) : 0;
}

function kindOfUri(uri: string, fallback: DataSourceKind): DataSourceKind {
  const scheme = uri.trim().toLowerCase();
  if (scheme.startsWith("postgres")) return "Postgres";
  if (scheme.startsWith("mysql")) return "MySql";
  if (scheme.startsWith("redis://") || scheme.startsWith("rediss://")) return "Redis";
  if (scheme.startsWith("mongodb://") || scheme.startsWith("mongodb+srv://")) return "Mongo";
  return fallback;
}

/** Through an SSH tunnel MongoDB reaches one node only: `directConnection=true` (spec §8.3). */
function withSshRules(c: ConnectionConfig_Serialize): ConnectionConfig_Serialize {
  return c.kind === "Mongo" && c.ssh ? { ...c, options: { ...c.options, directConnection: "true" } } : c;
}

/** The kind list, plus the connection's own kind if no registered driver has it. */
function kindsFor(choices: KindChoice[], kind: DataSourceKind): KindChoice[] {
  return choices.some((k) => k.kind === kind) ? choices : [...choices, { kind, label: kind, port: 0 }];
}

type EndpointType = "tcp" | "socket" | "uri";

function endpointType(e: Endpoint): EndpointType {
  if (e.UnixSocket) return "socket";
  if (e.Uri) return "uri";
  return "tcp";
}

function sshAuthType(a: SshAuth): "Password" | "PrivateKeyFile" | "PrivateKeyStored" | "Agent" {
  return typeof a === "string" ? a : "PrivateKeyFile";
}

/** Which secret fields the form shows for these settings. */
function shownSecrets(c: ConnectionConfig_Serialize): Record<SecretName, boolean> {
  const ssh = c.ssh ? sshAuthType(c.ssh.auth) : null;
  return {
    db_password: c.auth.method === "Password",
    ssh_password: ssh === "Password",
    ssh_private_key: ssh === "PrivateKeyStored",
    ssh_key_passphrase: ssh === "PrivateKeyFile" || ssh === "PrivateKeyStored",
    tls_client_key: supportsClientCert(c.kind),
  };
}

/** Store dialog around [`ConnectionForm`] (new connection or edit). */
export function ConnectionFormDialog() {
  const { t } = useTranslation();
  const form = useConnectionsUi((s) => s.form);
  const openForm = useConnectionsUi((s) => s.openForm);
  const editing = form?.mode === "edit" ? form.connection : null;
  return (
    <Dialog open={form !== null} onOpenChange={(open) => open || openForm(null)}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{editing ? t("connections.form.title_edit") : t("connections.form.title_new")}</DialogTitle>
          <DialogDescription>{t("connections.form.description")}</DialogDescription>
        </DialogHeader>
        {form ? (
          <ConnectionForm
            key={editing?.config.id ?? "new"}
            initial={editing}
            defaultGroupId={form.mode === "new" ? form.groupId : null}
            onDone={() => openForm(null)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

/**
 * Connection settings in four tabs (General / SSH / TLS / Advanced). Secret
 * fields always start empty: stored secrets are never sent to the UI, only
 * whether one exists.
 */
export function ConnectionForm({
  initial,
  defaultGroupId = null,
  onDone,
}: {
  initial: ConnectionView_Serialize | null;
  defaultGroupId?: string | null;
  onDone: () => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const id = useId();
  const fid = (name: string) => `${id}-${name}`;
  const [config, setConfig] = useState<ConnectionConfig_Serialize>(() => initial?.config ?? newConfig(defaultGroupId));
  const saved = initial?.secrets ?? NO_SECRETS;
  const [secrets, setSecrets] = useState(EMPTY_SECRETS);
  const [optionsText, setOptionsText] = useState(() => optionsToText(config.options));
  const [uri, setUri] = useState("");
  const save = useSaveConnection();
  const test = useTestConnection();
  const parse = useParseUri();
  const { data: groups } = useGroups();
  const { data: appInfo } = useAppInfo();
  const kinds = kindChoices(appInfo?.drivers);
  const isOpen = useSessions((s) => (initial ? s.open[initial.config.id] !== undefined : false));
  // Saving closes an open connection whose environment or read-only flag changed (so they apply);
  // a new name alone applies at the next open.
  const safetyChangedWhileOpen =
    isOpen &&
    initial !== null &&
    (config.environment !== initial.config.environment || config.read_only !== initial.config.read_only);

  const update = (patch: Partial<ConnectionConfig_Serialize>) => setConfig((c) => ({ ...c, ...patch }));
  const updateTls = (patch: Partial<ConnectionConfig_Serialize["tls"]>) =>
    setConfig((c) => ({ ...c, tls: { ...c.tls, ...patch } }));
  const updateSsh = (patch: Partial<SshConfig>) =>
    setConfig((c) => (c.ssh ? { ...c, ssh: { ...c.ssh, ...patch } } : c));
  const setSecret = (name: SecretName, field: SecretField) => setSecrets((s) => ({ ...s, [name]: field }));

  const applyUri = (text: string) => {
    const trimmed = text.trim();
    if (!trimmed) return;
    // The URI may hold a password: whatever happens, it does not stay in the field.
    setUri("");
    parse.mutate(
      { kind: kindOfUri(trimmed, config.kind), uri: trimmed },
      {
        onSuccess: (p) => {
          // The URI only describes where and how to connect; the rest of the form stays.
          setConfig((c) =>
            withSshRules({
              ...p.config,
              id: c.id,
              name: c.name.trim() ? c.name : p.config.name,
              group_id: c.group_id,
              environment: c.environment,
              read_only: c.read_only,
              ssh: c.ssh,
            }),
          );
          setOptionsText(optionsToText(p.config.options));
          if (p.password) setSecret("db_password", { value: p.password, clear: false });
        },
      },
    );
  };

  const onPasteUri = (e: ClipboardEvent<HTMLInputElement>) => {
    const text = e.clipboardData.getData("text/plain");
    if (!text) return;
    // Parsed straight from the clipboard: the raw URI never enters the field.
    e.preventDefault();
    applyUri(text);
  };

  const setKind = (kind: DataSourceKind) => {
    // Redis and MongoDB take their own options only: none carries over to or from them.
    const resetOptions = kind !== config.kind && (hasOptionFields(kind) || hasOptionFields(config.kind));
    if (resetOptions) setOptionsText("");
    setConfig((c) => {
      const tcp = c.endpoint.Tcp;
      let endpoint: Endpoint =
        tcp && tcp.port === defaultPort(c.kind, kinds) ? { Tcp: { ...tcp, port: defaultPort(kind, kinds) } } : c.endpoint;
      if (endpoint.UnixSocket && !supportsUnixSocket(kind)) endpoint = { Tcp: { host: "", port: defaultPort(kind, kinds) } };
      return withSshRules({
        ...c,
        kind,
        endpoint,
        // Redis has a database index (an option), not a database name.
        default_database: kind === "Redis" ? null : c.default_database,
        options: resetOptions ? {} : c.options,
      });
    });
  };

  const setEndpointType = (type: EndpointType) => {
    if (type === endpointType(config.endpoint)) return;
    const endpoint: Endpoint =
      type === "tcp"
        ? { Tcp: { host: "", port: defaultPort(config.kind, kinds) } }
        : type === "socket"
          ? { UnixSocket: { path: "" } }
          : { Uri: { uri: "" } };
    update({ endpoint });
  };

  const browse = async (apply: (path: string) => void) => {
    const path = await openFileDialog({ multiple: false, directory: false });
    if (typeof path === "string") apply(path);
  };

  const shown = shownSecrets(config);
  /** A field that is not shown (any more) is left as stored, whatever was typed into it. */
  const secretToSend = (name: SecretName) => (shown[name] ? secretUpdate(secrets[name]) : "Keep");

  /** The form as a save / test input: settings plus what to do with each secret. */
  const input = () => ({
    config: {
      ...config,
      options: hasOptionFields(config.kind) ? config.options : textToOptions(optionsText),
      // Not shown for a kind that refuses it: never sent either.
      tls: supportsClientCert(config.kind) ? config.tls : { ...config.tls, client_cert_path: null },
    },
    secrets: {
      db_password: secretToSend("db_password"),
      ssh_password: secretToSend("ssh_password"),
      ssh_key_passphrase: secretToSend("ssh_key_passphrase"),
      ssh_private_key: secretToSend("ssh_private_key"),
      tls_client_key: secretToSend("tls_client_key"),
    },
  });

  const submit = (e: FormEvent) => {
    e.preventDefault();
    // Saved while open with new safety settings: the backend closed it (`apply_saved`).
    const closes = safetyChangedWhileOpen;
    save.mutate(input(), {
      onSuccess: (view) => {
        if (closes) useSessions.getState().closedForSettings(view.config.id);
        onDone();
      },
    });
  };

  const secretProps = (name: SecretName) => ({
    id: fid(name),
    field: secrets[name],
    saved: saved[name],
    onChange: (f: SecretField) => setSecret(name, f),
  });

  const tcp = config.endpoint.Tcp;
  const ssh = config.ssh;
  const sshAuth = ssh ? sshAuthType(ssh.auth) : "Password";
  const tls = tlsChoices(config);
  const tlsReasons = [...new Set(tls.flatMap((c) => (c.reason ? [c.reason] : [])))];
  const tlsModeRefused = tls.find((c) => c.mode === config.tls.mode)?.reason ?? null;
  const renamedWhileOpen =
    isOpen && initial !== null && !safetyChangedWhileOpen && config.name.trim() !== initial.config.name.trim();

  return (
    <form className="grid gap-4" onSubmit={submit}>
      {suggestsRdsTls(config) ? (
        <Notice icon={<Lightbulb />}>
          <span className="flex-1">{t("connections.form.rds_hint")}</span>
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => updateTls({ mode: "VerifyFull", use_rds_bundle: true })}
          >
            {t("connections.form.rds_apply")}
          </Button>
        </Notice>
      ) : null}
      {prodWithoutTls(config) ? (
        <Notice icon={<AlertTriangle />} warning>
          {t("connections.form.prod_tls_warning")}
        </Notice>
      ) : null}
      {config.kind === "Redis" && config.options.mode === "cluster" && ssh ? (
        <Notice icon={<AlertTriangle />} warning>
          {t("connections.form.redis.cluster_ssh_warning")}
        </Notice>
      ) : null}
      {config.kind === "Mongo" && ssh ? (
        <Notice icon={<AlertTriangle />}>{t("connections.form.mongo.ssh_warning")}</Notice>
      ) : null}
      {safetyChangedWhileOpen ? <Notice icon={<Info />}>{t("connections.form.safety_open_notice")}</Notice> : null}
      {renamedWhileOpen ? <Notice icon={<Info />}>{t("connections.form.rename_open_notice")}</Notice> : null}

      <Tabs defaultValue="general">
        <TabsList>
          <TabsTrigger value="general">{t("connections.form.tab_general")}</TabsTrigger>
          <TabsTrigger value="ssh">{t("connections.form.tab_ssh")}</TabsTrigger>
          <TabsTrigger value="tls">{t("connections.form.tab_tls")}</TabsTrigger>
          <TabsTrigger value="advanced">{t("connections.form.tab_advanced")}</TabsTrigger>
        </TabsList>

        <TabsContent value="general" className="grid gap-3 pt-2">
          <Field id={fid("uri")} label={t("connections.form.uri")} hint={t("connections.form.uri_hint")}>
            <div className="flex gap-2">
              <Input
                {...codeInputProps}
                id={fid("uri")}
                value={uri}
                placeholder={t(
                  config.kind === "Redis"
                    ? "connections.form.redis.uri_placeholder"
                    : config.kind === "Mongo"
                      ? "connections.form.mongo.uri_placeholder"
                      : "connections.form.uri_placeholder",
                )}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => setUri(e.target.value)}
                onPaste={onPasteUri}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    applyUri(uri);
                  }
                }}
              />
              <Button type="button" variant="outline" disabled={!uri.trim() || parse.isPending} onClick={() => applyUri(uri)}>
                {t("connections.form.uri_apply")}
              </Button>
            </div>
            {parse.error ? <p className="text-sm text-destructive">{errorText(parse.error)}</p> : null}
          </Field>
          <div className="grid grid-cols-2 gap-3">
            <Field id={fid("name")} label={t("connections.form.name")}>
              <Input {...codeInputProps} id={fid("name")} value={config.name} onChange={(e) => update({ name: e.target.value })} required />
            </Field>
            <Field id={fid("kind")} label={t("connections.form.kind")}>
              <NativeSelect
                id={fid("kind")}
                value={config.kind}
                onChange={(e) => setKind(e.target.value as DataSourceKind)}
              >
                {kindsFor(kinds, config.kind).map((k) => (
                  <option key={k.kind} value={k.kind}>
                    {k.label}
                  </option>
                ))}
              </NativeSelect>
            </Field>
            <Field id={fid("env")} label={t("connections.form.environment")}>
              <NativeSelect
                id={fid("env")}
                value={config.environment}
                onChange={(e) => update({ environment: e.target.value as ConnectionConfig_Serialize["environment"] })}
              >
                {ENVIRONMENTS.map((env) => (
                  <option key={env} value={env}>
                    {t(`env.${env.toLowerCase()}`)}
                  </option>
                ))}
              </NativeSelect>
            </Field>
            <Field id={fid("group")} label={t("connections.form.group")}>
              <NativeSelect
                id={fid("group")}
                value={config.group_id ?? ""}
                onChange={(e) => update({ group_id: e.target.value || null })}
              >
                <option value="">{t("connections.form.no_group")}</option>
                {groupPaths(groups ?? []).map((g) => (
                  <option key={g.id} value={g.id}>
                    {g.path}
                  </option>
                ))}
              </NativeSelect>
            </Field>
          </div>
          <Field id={fid("endpoint")} label={t("connections.form.endpoint")}>
            <NativeSelect
              id={fid("endpoint")}
              value={endpointType(config.endpoint)}
              onChange={(e) => setEndpointType(e.target.value as EndpointType)}
            >
              <option value="tcp">{t("connections.form.endpoint_tcp")}</option>
              {supportsUnixSocket(config.kind) || config.endpoint.UnixSocket ? (
                <option value="socket">{t("connections.form.endpoint_socket")}</option>
              ) : null}
              <option value="uri">{t("connections.form.endpoint_uri")}</option>
            </NativeSelect>
          </Field>
          {tcp ? (
            <div className="grid grid-cols-[1fr_8rem] gap-3">
              <Field id={fid("host")} label={t("connections.form.host")}>
                <Input
                  {...codeInputProps}
                  id={fid("host")}
                  value={tcp.host}
                  spellCheck={false}
                  onChange={(e) => update({ endpoint: { Tcp: { ...tcp, host: e.target.value } } })}
                />
              </Field>
              <Field id={fid("port")} label={t("connections.form.port")}>
                <Input
                  {...codeInputProps}
                  id={fid("port")}
                  type="number"
                  min={1}
                  max={MAX_PORT}
                  value={tcp.port}
                  onChange={(e) => update({ endpoint: { Tcp: { ...tcp, port: intValue(e.target.value, MAX_PORT) } } })}
                />
              </Field>
            </div>
          ) : null}
          {config.endpoint.UnixSocket ? (
            <Field id={fid("socket")} label={t("connections.form.socket_path")}>
              <Input
                {...codeInputProps}
                id={fid("socket")}
                value={config.endpoint.UnixSocket.path}
                spellCheck={false}
                onChange={(e) => update({ endpoint: { UnixSocket: { path: e.target.value } } })}
              />
            </Field>
          ) : null}
          {config.endpoint.Uri ? (
            <Field
              id={fid("uri-endpoint")}
              label={t("connections.form.endpoint_uri")}
              hint={t(config.kind === "Mongo" ? "connections.form.mongo.uri_hint" : "connections.form.endpoint_uri_hint")}
            >
              <Input
                {...codeInputProps}
                id={fid("uri-endpoint")}
                value={config.endpoint.Uri.uri}
                spellCheck={false}
                onChange={(e) => update({ endpoint: { Uri: { uri: e.target.value } } })}
              />
            </Field>
          ) : null}
          <div className="grid grid-cols-2 gap-3">
            <Field id={fid("user")} label={t("connections.form.username")}>
              <Input
                {...codeInputProps}
                id={fid("user")}
                value={config.auth.username ?? ""}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => update({ auth: { ...config.auth, username: e.target.value || null } })}
              />
            </Field>
            <Field id={fid("auth")} label={t("connections.form.auth_method")}>
              <NativeSelect
                id={fid("auth")}
                value={config.auth.method}
                onChange={(e) =>
                  update({ auth: { ...config.auth, method: e.target.value as ConnectionConfig_Serialize["auth"]["method"] } })
                }
              >
                <option value="Password">{t("connections.form.auth_password")}</option>
                <option value="None">{t("connections.form.auth_none")}</option>
              </NativeSelect>
            </Field>
          </div>
          {shown.db_password ? (
            <SecretInput
              {...secretProps("db_password")}
              label={t("connections.form.password")}
              clearLabel={t("connections.form.clear_saved_password")}
            />
          ) : null}
          {config.kind !== "Redis" ? (
            <Field id={fid("db")} label={t("connections.form.database")}>
              <Input
                {...codeInputProps}
                id={fid("db")}
                value={config.default_database ?? ""}
                spellCheck={false}
                onChange={(e) => update({ default_database: e.target.value || null })}
              />
            </Field>
          ) : null}
          {config.kind === "Redis" ? (
            <RedisOptions idPrefix={id} options={config.options} ssh={ssh !== null} onChange={(options) => update({ options })} />
          ) : null}
          {config.kind === "Mongo" ? (
            <MongoOptions idPrefix={id} options={config.options} ssh={ssh !== null} onChange={(options) => update({ options })} />
          ) : null}
          <Check
            id={fid("ro")}
            label={t("connections.form.read_only")}
            checked={config.read_only}
            onChange={(read_only) => update({ read_only })}
          />
        </TabsContent>

        <TabsContent value="ssh" className="grid gap-3 pt-2">
          <Check
            id={fid("ssh-on")}
            label={t("connections.form.ssh_enabled")}
            checked={ssh !== null}
            onChange={(on) =>
              setConfig((c) =>
                withSshRules({
                  ...c,
                  ssh: on ? { host: "", port: 22, username: "", auth: "Password", keepalive_secs: 30 } : null,
                }),
              )
            }
          />
          {ssh ? (
            <>
              <div className="grid grid-cols-[1fr_8rem] gap-3">
                <Field id={fid("ssh-host")} label={t("connections.form.ssh_host")}>
                  <Input
                    {...codeInputProps}
                    id={fid("ssh-host")}
                    value={ssh.host}
                    spellCheck={false}
                    onChange={(e) => updateSsh({ host: e.target.value })}
                  />
                </Field>
                <Field id={fid("ssh-port")} label={t("connections.form.port")}>
                  <Input
                    {...codeInputProps}
                    id={fid("ssh-port")}
                    type="number"
                    min={1}
                    max={MAX_PORT}
                    value={ssh.port}
                    onChange={(e) => updateSsh({ port: intValue(e.target.value, MAX_PORT) })}
                  />
                </Field>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <Field id={fid("ssh-user")} label={t("connections.form.username")}>
                  <Input
                    {...codeInputProps}
                    id={fid("ssh-user")}
                    value={ssh.username}
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(e) => updateSsh({ username: e.target.value })}
                  />
                </Field>
                <Field id={fid("ssh-auth")} label={t("connections.form.ssh_auth")}>
                  <NativeSelect
                    id={fid("ssh-auth")}
                    value={sshAuth}
                    onChange={(e) => {
                      const v = e.target.value;
                      updateSsh({ auth: v === "PrivateKeyFile" ? { PrivateKeyFile: { path: "" } } : (v as SshAuth) });
                    }}
                  >
                    <option value="Password">{t("connections.form.ssh_auth_password")}</option>
                    <option value="PrivateKeyFile">{t("connections.form.ssh_auth_key_file")}</option>
                    <option value="PrivateKeyStored">{t("connections.form.ssh_auth_key_stored")}</option>
                    <option value="Agent">{t("connections.form.ssh_auth_agent")}</option>
                  </NativeSelect>
                </Field>
              </div>
              {shown.ssh_password ? (
                <SecretInput
                  {...secretProps("ssh_password")}
                  label={t("connections.form.ssh_password")}
                  clearLabel={t("connections.form.clear_saved_value")}
                />
              ) : null}
              {typeof ssh.auth === "object" ? (
                <PathField
                  id={fid("ssh-key")}
                  label={t("connections.form.ssh_key_file")}
                  value={ssh.auth.PrivateKeyFile.path}
                  onChange={(path) => updateSsh({ auth: { PrivateKeyFile: { path } } })}
                  onBrowse={() => browse((path) => updateSsh({ auth: { PrivateKeyFile: { path } } }))}
                />
              ) : null}
              {shown.ssh_private_key ? (
                <SecretInput
                  {...secretProps("ssh_private_key")}
                  label={t("connections.form.ssh_private_key")}
                  clearLabel={t("connections.form.clear_saved_value")}
                  multiline
                />
              ) : null}
              {shown.ssh_key_passphrase ? (
                <SecretInput
                  {...secretProps("ssh_key_passphrase")}
                  label={t("connections.form.ssh_key_passphrase")}
                  clearLabel={t("connections.form.clear_saved_value")}
                />
              ) : null}
              <Field id={fid("ssh-keepalive")} label={t("connections.form.keepalive_secs")}>
                <Input
                  {...codeInputProps}
                  id={fid("ssh-keepalive")}
                  type="number"
                  min={0}
                  value={ssh.keepalive_secs}
                  onChange={(e) => updateSsh({ keepalive_secs: intValue(e.target.value, MAX_SECS) })}
                />
              </Field>
            </>
          ) : null}
        </TabsContent>

        <TabsContent value="tls" className="grid gap-3 pt-2">
          <Field id={fid("tls-mode")} label={t("connections.form.tls_mode")}>
            <NativeSelect
              id={fid("tls-mode")}
              value={config.tls.mode}
              aria-invalid={tlsModeRefused !== null || undefined}
              onChange={(e) => updateTls({ mode: e.target.value as TlsMode })}
            >
              {tls.map(({ mode, reason }) => (
                <option
                  key={mode}
                  value={mode}
                  disabled={reason !== null}
                  title={reason ? t(`connections.form.tls_reason.${reason}`) : undefined}
                >
                  {t(`connections.tls_mode.${mode}`)}
                </option>
              ))}
            </NativeSelect>
            {tlsReasons.map((reason) => (
              <p
                key={reason}
                className={reason === tlsModeRefused ? "text-sm text-destructive" : "text-xs text-muted-foreground"}
              >
                {t(`connections.form.tls_reason.${reason}`)}
              </p>
            ))}
          </Field>
          <Check
            id={fid("rds")}
            label={t("connections.form.use_rds_bundle")}
            checked={config.tls.use_rds_bundle}
            onChange={(use_rds_bundle) => updateTls({ use_rds_bundle })}
          />
          <PathField
            id={fid("ca")}
            label={t("connections.form.ca_cert")}
            value={config.tls.ca_cert_path ?? ""}
            onChange={(p) => updateTls({ ca_cert_path: p || null })}
            onBrowse={() => browse((p) => updateTls({ ca_cert_path: p }))}
          />
          {shown.tls_client_key ? (
            <>
              <PathField
                id={fid("client-cert")}
                label={t("connections.form.client_cert")}
                value={config.tls.client_cert_path ?? ""}
                onChange={(p) => updateTls({ client_cert_path: p || null })}
                onBrowse={() => browse((p) => updateTls({ client_cert_path: p }))}
              />
              <SecretInput
                {...secretProps("tls_client_key")}
                label={t("connections.form.client_key")}
                clearLabel={t("connections.form.clear_saved_value")}
                multiline
              />
            </>
          ) : null}
        </TabsContent>

        <TabsContent value="advanced" className="grid gap-3 pt-2">
          <div className="grid grid-cols-3 gap-3">
            <Field id={fid("connect")} label={t("connections.form.connect_timeout")}>
              <Input
                {...codeInputProps}
                id={fid("connect")}
                type="number"
                min={1}
                value={config.timeouts.connect_secs}
                onChange={(e) =>
                  update({ timeouts: { ...config.timeouts, connect_secs: intValue(e.target.value, MAX_SECS) } })
                }
              />
            </Field>
            <Field id={fid("query")} label={t("connections.form.query_timeout")} hint={t("connections.form.query_timeout_hint")}>
              <Input
                {...codeInputProps}
                id={fid("query")}
                type="number"
                min={0}
                value={config.timeouts.query_secs ?? ""}
                onChange={(e) =>
                  update({
                    timeouts: {
                      ...config.timeouts,
                      query_secs: e.target.value === "" ? null : intValue(e.target.value, MAX_SECS) || null,
                    },
                  })
                }
              />
            </Field>
            <Field id={fid("keepalive")} label={t("connections.form.keepalive_secs")}>
              <Input
                {...codeInputProps}
                id={fid("keepalive")}
                type="number"
                min={0}
                value={config.timeouts.keepalive_secs}
                onChange={(e) =>
                  update({ timeouts: { ...config.timeouts, keepalive_secs: intValue(e.target.value, MAX_SECS) } })
                }
              />
            </Field>
          </div>
          {!hasOptionFields(config.kind) ? (
            <Field id={fid("options")} label={t("connections.form.options")} hint={t("connections.form.options_hint")}>
              <Textarea
                {...codeInputProps}
                id={fid("options")}
                value={optionsText}
                spellCheck={false}
                className="font-mono"
                onChange={(e) => setOptionsText(e.target.value)}
              />
            </Field>
          ) : null}
        </TabsContent>
      </Tabs>

      {save.error ? (
        <p role="alert" className="text-sm text-destructive">
          {errorText(save.error)}
        </p>
      ) : null}
      <TestConnectionPanel report={test.data} pending={test.isPending} error={test.error} />
      <DialogFooter>
        <Button
          type="button"
          variant="outline"
          className="sm:mr-auto"
          disabled={test.isPending}
          onClick={() => test.mutate(input())}
        >
          {t("connections.test.button")}
        </Button>
        <Button type="button" variant="outline" onClick={onDone}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={save.isPending}>
          {t("connections.form.save")}
        </Button>
      </DialogFooter>
    </form>
  );
}

function PathField(props: {
  id: string;
  label: string;
  value: string;
  onChange: (path: string) => void;
  onBrowse: () => void;
}) {
  const { t } = useTranslation();
  return (
    <Field id={props.id} label={props.label}>
      <div className="flex gap-2">
        <Input {...codeInputProps} id={props.id} value={props.value} spellCheck={false} onChange={(e) => props.onChange(e.target.value)} />
        <Button type="button" variant="outline" onClick={props.onBrowse}>
          <FolderOpen />
          {t("connections.form.browse")}
        </Button>
      </div>
    </Field>
  );
}

/**
 * A secret input. Never pre-filled; a stored value shows as a placeholder hint
 * with a button to delete it on save.
 */
function SecretInput(props: {
  id: string;
  label: string;
  clearLabel: string;
  field: SecretField;
  saved: boolean;
  multiline?: boolean;
  onChange: (field: SecretField) => void;
}) {
  const { t } = useTranslation();
  const { field, saved } = props;
  const placeholder = saved && !field.clear ? t("connections.form.secret_saved") : undefined;
  const set = (value: string) => props.onChange({ ...field, value });
  return (
    <Field id={props.id} label={props.label}>
      {props.multiline ? (
        <Textarea
          {...codeInputProps}
          id={props.id}
          value={field.value}
          placeholder={placeholder}
          spellCheck={false}
          autoComplete="off"
          className="font-mono"
          onChange={(e) => set(e.target.value)}
        />
      ) : (
        <Input
          {...codeInputProps}
          id={props.id}
          type="password"
          value={field.value}
          placeholder={placeholder}
          autoComplete="new-password"
          onChange={(e) => set(e.target.value)}
        />
      )}
      {saved && !field.clear ? (
        <Button
          type="button"
          variant="link"
          size="sm"
          className="h-auto justify-self-start p-0"
          onClick={() => props.onChange({ ...field, clear: true })}
        >
          {props.clearLabel}
        </Button>
      ) : null}
      {saved && field.clear ? (
        <p className="flex items-center gap-2 text-xs text-muted-foreground">
          {t("connections.form.secret_will_clear")}
          <Button
            type="button"
            variant="link"
            size="sm"
            className="h-auto p-0"
            onClick={() => props.onChange({ ...field, clear: false })}
          >
            {t("common.undo")}
          </Button>
        </p>
      ) : null}
    </Field>
  );
}

function Notice({ icon, warning, children }: { icon: ReactNode; warning?: boolean; children: ReactNode }) {
  return (
    <div
      role="note"
      className={
        warning
          ? "flex items-center gap-2 rounded-md border border-red-600/50 bg-red-600/10 p-2 text-sm [&>svg]:size-4 [&>svg]:shrink-0 [&>svg]:text-red-600"
          : "flex items-center gap-2 rounded-md border p-2 text-sm [&>svg]:size-4 [&>svg]:shrink-0"
      }
    >
      {icon}
      {children}
    </div>
  );
}
