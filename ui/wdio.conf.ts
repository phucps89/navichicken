/**
 * E2E tests: WebdriverIO drives the real app through `tauri-driver`
 * (Linux: WebKitWebDriver, Windows: msedgedriver; macOS is not supported by
 * tauri-driver and is checked by hand, see docs/acceptance/phase-1.md).
 *
 * `pnpm e2e` builds a debug binary with the E2E file-dialog hook
 * (`VITE_E2E=1`, see src/lib/fileDialog.ts), then runs every `e2e/*.e2e.ts`
 * spec in its own app session with a fresh data dir (`NC_DATA_DIR`).
 *
 * Environment:
 * - `NC_E2E_SKIP_BUILD=1`: reuse the binary already built.
 * - `NC_E2E_APP`: the app binary (default: `target/debug/navichicken[.exe]`).
 * - `TAURI_DRIVER`: the tauri-driver binary (default: `~/.cargo/bin/tauri-driver`).
 * - `NC_E2E_ROOT`: parent of the per-session data dirs (default: `<tmp>/navichicken-e2e`).
 *   They are kept after the run so CI can upload the logs.
 * - `NC_E2E_SKIP`: specs to leave out, by name, comma-separated (`redis` skips
 *   `e2e/redis.e2e.ts`): for a runner without that database server.
 * - Database URIs: see e2e/env.ts.
 */
import { type ChildProcess, spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const uiDir = path.dirname(fileURLToPath(import.meta.url));
const repoDir = path.resolve(uiDir, "..");
const exe = process.platform === "win32" ? ".exe" : "";
const application = process.env.NC_E2E_APP ?? path.join(repoDir, "target", "debug", `navichicken${exe}`);
const tauriDriverBin = process.env.TAURI_DRIVER ?? path.join(os.homedir(), ".cargo", "bin", `tauri-driver${exe}`);
const e2eRoot = process.env.NC_E2E_ROOT ?? path.join(os.tmpdir(), "navichicken-e2e");
const DRIVER_PORT = 4444;
const isWindows = process.platform === "win32";
/** Screenshots and page text of failed tests (uploaded by CI with the app logs). */
const failuresDir = path.join(e2eRoot, "failures");
/** msedgedriver's own verbose log (Windows), uploaded by CI on failure. */
const driverLogsDir = path.join(e2eRoot, "driver-logs");

let tauriDriver: ChildProcess | undefined;
let stopping = false;

/** Resolves once something listens on the port (tauri-driver is up). */
async function waitForPort(port: number, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const open = await new Promise<boolean>((resolve) => {
      const socket = net.connect(port, "127.0.0.1");
      socket.once("connect", () => {
        socket.destroy();
        resolve(true);
      });
      socket.once("error", () => resolve(false));
    });
    if (open) return;
    if (Date.now() > deadline) throw new Error(`tauri-driver did not listen on port ${port}`);
    await new Promise((r) => setTimeout(r, 100));
  }
}

/**
 * Windows: a wrapper around the msedgedriver on PATH that adds a verbose
 * log, given to tauri-driver as its native driver. `undefined` when there
 * is no msedgedriver on PATH (tauri-driver then reports it).
 */
function verboseEdgeDriver(): string | undefined {
  const where = spawnSync("where", ["msedgedriver"], { encoding: "utf8" });
  const driver = where.status === 0 ? where.stdout.split(/\r?\n/)[0]?.trim() : undefined;
  if (!driver) return undefined;
  fs.mkdirSync(driverLogsDir, { recursive: true });
  const wrapper = path.join(e2eRoot, "msedgedriver-verbose.cmd");
  const log = path.join(driverLogsDir, "msedgedriver.log");
  fs.writeFileSync(wrapper, `@echo off\r\n"${driver}" %* --verbose --append-log --log-path="${log}"\r\n`);
  return wrapper;
}

function stopTauriDriver() {
  stopping = true;
  tauriDriver?.kill();
  tauriDriver = undefined;
  // Killing tauri-driver leaves the native driver (behind the wrapper) running.
  if (isWindows) spawnSync("taskkill", ["/IM", "msedgedriver.exe", "/F", "/T"], { stdio: "ignore" });
}

export const config: WebdriverIO.Config = {
  runner: "local",
  hostname: "127.0.0.1",
  port: DRIVER_PORT,
  specs: ["./e2e/**/*.e2e.ts"],
  exclude: (process.env.NC_E2E_SKIP ?? "")
    .split(",")
    .map((name) => name.trim())
    .filter((name) => name !== "")
    .map((name) => `./e2e/${name}.e2e.ts`),
  maxInstances: 1,
  capabilities: [
    {
      // tauri-driver turns this into the native driver's capabilities.
      "tauri:options": { application },
    } as WebdriverIO.Capabilities,
  ],
  logLevel: "warn",
  waitforTimeout: 30_000,
  connectionRetryCount: 3,
  framework: "mocha",
  reporters: ["spec"],
  // Each step of a spec builds on the previous one: stop at the first failure.
  mochaOpts: { ui: "bdd", timeout: 180_000, bail: true },

  onPrepare() {
    fs.mkdirSync(e2eRoot, { recursive: true });
    if (process.env.NC_E2E_SKIP_BUILD === "1") return;
    // `tauri build` runs `pnpm build` (beforeBuildCommand), which sees VITE_E2E.
    const build = spawnSync("pnpm", ["tauri", "build", "--debug", "--no-bundle"], {
      cwd: uiDir,
      stdio: "inherit",
      shell: process.platform === "win32",
      env: { ...process.env, VITE_E2E: "1" },
    });
    if (build.status !== 0) throw new Error(`E2E build failed (exit ${build.status})`);
  },

  async beforeSession() {
    // A clean data dir per spec, in English whatever the runner's locale.
    const dataDir = fs.mkdtempSync(path.join(e2eRoot, "data-"));
    fs.writeFileSync(path.join(dataDir, "app.json"), JSON.stringify({ language: "en" }));
    process.env.NC_DATA_DIR = dataDir;
    stopping = false;
    // The app inherits this environment through tauri-driver and the native driver.
    const native = isWindows ? verboseEdgeDriver() : undefined;
    tauriDriver = spawn(tauriDriverBin, native ? ["--native-driver", native] : [], {
      stdio: [null, process.stdout, process.stderr],
      env: { ...process.env, NC_DATA_DIR: dataDir },
    });
    tauriDriver.on("error", (error) => {
      console.error("tauri-driver error:", error);
      process.exit(1);
    });
    tauriDriver.on("exit", (code) => {
      if (!stopping) {
        console.error("tauri-driver exited with code:", code);
        process.exit(1);
      }
    });
    await waitForPort(DRIVER_PORT, 15_000);
  },

  /** A failed test leaves a screenshot and the page text (with the result grids' accessible tables). */
  async afterTest(test, _context, { passed }) {
    if (passed) return;
    fs.mkdirSync(failuresDir, { recursive: true });
    const name = `${test.parent} ${test.title}`.replace(/[^\w.-]+/g, "_").slice(0, 120);
    try {
      await browser.saveScreenshot(path.join(failuresDir, `${name}.png`));
    } catch (e) {
      console.error("no screenshot:", e);
    }
    // Password fields emptied: nothing typed into them is written out.
    const html = await browser.execute(() => {
      const copy = document.body.cloneNode(true) as HTMLElement;
      for (const input of copy.querySelectorAll('input[type="password"]')) input.removeAttribute("value");
      return copy.outerHTML;
    });
    fs.writeFileSync(path.join(failuresDir, `${name}.html`), html);
    // TEMPORARY: why the grid's accessible table is missing (render loop? throttled timers?).
    const probe = await browser.execute(async () => {
      const canvas = document.querySelector('canvas[data-testid="data-grid-canvas"]');
      const region = canvas?.closest('[role="region"]') ?? document.body;
      let mutations = 0;
      const seen: string[] = [];
      const observer = new MutationObserver((records) => {
        mutations += records.length;
        for (const r of records) if (seen.length < 20) seen.push(`${r.type}:${(r.target as Element).tagName ?? "#text"}:${r.attributeName ?? ""}`);
      });
      observer.observe(region, { attributes: true, childList: true, subtree: true });
      const t0 = performance.now();
      await new Promise((r) => setTimeout(r, 200));
      const timer200 = performance.now() - t0;
      await new Promise((r) => setTimeout(r, 1000));
      observer.disconnect();
      // The grid component's props, read from React's fiber of the canvas.
      let gridProps: Record<string, unknown> | null = null;
      if (canvas) {
        const key = Object.keys(canvas).find((k) => k.startsWith("__reactFiber"));
        type Fiber = { memoizedProps?: Record<string, unknown>; return?: Fiber };
        let fiber = key ? (canvas as unknown as Record<string, Fiber>)[key] : undefined;
        while (fiber && !(fiber.memoizedProps && "accessibilityHeight" in fiber.memoizedProps)) fiber = fiber.return;
        if (fiber?.memoizedProps) {
          const { width, height, accessibilityHeight, rows, cellYOffset, cellXOffset, firstColAccessible, experimental } = fiber.memoizedProps;
          gridProps = { width, height, accessibilityHeight, rows, cellYOffset, cellXOffset, firstColAccessible, experimental: JSON.stringify(experimental) };
        }
      }
      // After a scroll event (new offsets), does the table appear?
      canvas?.parentElement?.parentElement?.querySelector(".dvn-scroller")?.dispatchEvent(new Event("scroll"));
      (canvas as HTMLElement | null)?.focus();
      await new Promise((r) => setTimeout(r, 1000));
      return {
        gridProps,
        childrenAfterFocus: canvas?.children.length ?? -1,
        visibility: document.visibilityState,
        hasFocus: document.hasFocus(),
        timer200,
        canvasChildren: canvas?.children.length ?? -1,
        canvasSize: canvas ? `${canvas.getAttribute("width")}x${canvas.getAttribute("height")}` : null,
        mutations,
        seen,
      };
    });
    console.log("grid probe:", JSON.stringify(probe));
  },

  afterSession() {
    stopTauriDriver();
  },

  onComplete() {
    stopTauriDriver();
  },
};

// afterSession does not run when a session fails to start.
process.on("exit", stopTauriDriver);
for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, () => {
    stopTauriDriver();
    process.exit(1);
  });
}
