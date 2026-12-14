import { mockIPC } from "@tauri-apps/api/mocks";
import type { ReactElement } from "react";
import { vi } from "vitest";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, GatedOutcome_Serialize, IpcBytes, KvOp_Serialize, KvReply, ValuePage_Serialize, ValueRequest_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";

/** Shared fixtures of the value viewer tests. */
export const t = i18n.getFixedT("en");

export const connection: ConnectionView_Serialize = {
  config: {
    id: "r1",
    name: "cache",
    kind: "Redis",
    group_id: null,
    environment: "Dev",
    read_only: false,
    endpoint: { Tcp: { host: "cache", port: 6379 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

/** The key every viewer test reads: b"\xffk", not UTF-8. */
export const redisKey: IpcBytes = { t: "base64", v: btoa("\xffk") };

/** Bytes given as a Latin-1 string (`"\xff\x00"`), base64 as the backend sends non-UTF-8. */
export const latin1 = (s: string): IpcBytes => ({ t: "base64", v: btoa(s) });
export const utf8 = (v: string): IpcBytes => ({ t: "utf8", v });

export type Read = { connId: string; db: number; key: IpcBytes; req: ValueRequest_Serialize };
export type Apply = { connId: string; db: number; op: KvOp_Serialize; confirmToken: string | null };

/**
 * Mocks `redis_read_value` (answered by `read`) and `redis_apply` (answered
 * by `apply`, done by default); returns the calls as they arrive.
 */
export function mockRedis(read: (req: ValueRequest_Serialize) => ValuePage_Serialize, apply?: (a: Apply) => GatedOutcome_Serialize<KvReply>) {
  useGatedDialogs.setState({ queue: [] });
  const calls = { reads: [] as Read[], applies: [] as Apply[] };
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "redis_read_value": {
        const a = args as Read;
        calls.reads.push(a);
        return read(a.req);
      }
      case "redis_apply": {
        const a = args as Apply;
        calls.applies.push(a);
        return apply ? apply(a) : { kind: "done", value: { t: "int", v: 1 } };
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
  return calls;
}

/** Virtualized lists need a height to render rows in jsdom. */
export function giveElementsHeight() {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(600);
}

/** Renders a viewer with the host of gated-call dialogs. */
export function renderViewer(ui: ReactElement) {
  return renderWithProviders(
    <>
      {ui}
      <GatedCallHost />
    </>,
  );
}
