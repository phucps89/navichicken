English | [Tiếng Việt](README.vi.md)

# Navichicken

Navichicken is a fast, safe desktop database client for **MySQL** and **PostgreSQL** (including AWS RDS), built with **Rust** and **Tauri 2**. It runs on macOS, Windows and Linux. It is made for daily work with several databases at once, and for sharing connection profiles with teammates without ever exposing a password. Secrets stay in the Rust backend, the local profile database is encrypted, and production connections have guard rails against destructive mistakes.

> Status: Phase 1 (MySQL + PostgreSQL foundation) is implemented on branch `feat/phase-1`. Version 0.1.0.

## Features (Phase 1)

- **Databases:** MySQL (5.7, 8.x) and PostgreSQL (12+, incl. RDS), one driver crate per datasource.
- **Connections:** TCP, Unix socket, connection URI; TLS (Disable / Prefer / Require / Verify CA / Verify full) with the AWS RDS CA bundle built in, also working with MySQL 5.7; SSH tunnel (password, key, agent) with known-hosts checking and a host-key prompt. Double-click a connection to open it.
- **Profiles:** separate encrypted workspaces; the profile key lives in the OS keychain or behind a master password.
- **Explorer:** databases / schemas, tables, views, routines, triggers, sequences, indexes, DDL viewer. Each object kind has its own icon.
- **SQL editor:** syntax highlighting, autocomplete (keywords plus real table and column names), formatting, run at cursor / selection / all, cancel, multiple result sets, manual transactions (commit / rollback), tabs autosaved every 3 seconds.
- **Result grid and table data:** server-side paging, sort, filters (including `IN` / `NOT IN` lists), cell editing with date/time pickers, a pending-changes view with **SQL preview**, applied in one transaction. Copy cell / row / as `INSERT`; export to CSV or JSON.
- **Production safety:** environment colors (Dev / Staging / Prod / Other), read-only connections enforced on both client and server, confirmations for dangerous statements, type-the-name confirmation for the most destructive ones.
- **Saved queries and query history** per profile (secrets in SQL are masked in history and logs).
- **Encrypted profile export / import** (`.ncprofile`, age + passphrase).
- **Keyboard shortcuts** with a cheat-sheet dialog (`⌘/` on macOS, `Ctrl+/` elsewhere), light / dark theme, Vietnamese and English UI.

## Screenshots

Screenshots are captured from the running app (macOS, dev build, isolated data directory, no real data).

![New profile dialog: choose the system keychain or a master password](docs/screenshots/new-profile.png)
*Creating a profile: protect the profile key with the system keychain or with a master password.*

TODO: the remaining screenshots could not be captured in the automated session and will be added to `docs/screenshots/`:

| Planned image | What it shows |
|---|---|
| `main-window.png` | Connection tree with per-kind icons, SQL editor and result grid |
| `table-data-filter.png` | Table tab with an `IN` filter and highlighted pending edits |
| `prod-confirm.png` | Production confirmation dialog with type-the-name |
| `connection-form.png` | Connection form, TLS / SSH tabs |
| `shortcuts.png` | Keyboard shortcuts dialog |
| `export-profile.png` | Export profile dialog |

Why: the UI automation tool could not type into the WebView text fields, and creating demo data on the shared local MySQL server was not permitted for the automated agent. These shots need to be taken by hand.

## Install

### Option A: download a release

Get the installer from the repository's **Releases** page (built by `.github/workflows/release.yml` when a `v*` tag is pushed):

| OS | File |
|---|---|
| macOS (Apple Silicon and Intel) | `Navichicken_<version>_universal.dmg` |
| Windows | `Navichicken_<version>_x64_en-US.msi` |
| Linux | `Navichicken_<version>_amd64.AppImage` or `.deb` |

There is no telemetry and no auto-update: to upgrade, install the newer build over the old one. First-run notes (full details in [docs/INSTALL.md](docs/INSTALL.md), written in Vietnamese):

- **macOS:** the app is signed with the project's self-signed certificate and is **not notarized**. On macOS 15+, close the Gatekeeper warning, then open **System Settings → Privacy & Security → Open Anyway**. Or run `xattr -dr com.apple.quarantine /Applications/Navichicken.app`. Choose **Always Allow** when the Keychain asks about the profile key.
- **Windows:** the `.msi` is unsigned. In SmartScreen click **More info → Run anyway**.
- **Linux:** `chmod +x Navichicken_*_amd64.AppImage && ./Navichicken_*_amd64.AppImage` (install `libfuse2` if needed), or `sudo apt install ./Navichicken_*_amd64.deb`. Without a Secret Service (headless, WSL, minimal window managers) the app lets you protect a profile with a **master password** only. Forgetting it means the profile cannot be recovered, so export backups.

### Option B: build from source

Prerequisites:

- Rust stable (`rust-toolchain.toml` pins the `stable` channel with rustfmt and clippy)
- Node 24 and pnpm 10
- Linux only: `sudo apt-get install -y pkg-config libdbus-1-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev patchelf`
- macOS: Xcode command line tools. Windows: WebView2 and the MSVC build tools.

```sh
pnpm -C ui install        # install frontend dependencies
pnpm -C ui tauri dev      # run the app in development mode
pnpm -C ui tauri build    # produce an installer for your OS
```

To try the app without touching your real data, point it at a throwaway directory (absolute path): `NC_DATA_DIR=$(mktemp -d) pnpm -C ui tauri dev`.

Data directories: macOS `~/Library/Application Support/navichicken`, Windows `%APPDATA%\navichicken`, Linux `~/.local/share/navichicken` (logs in `logs/`).

## Usage guide

### Profiles

A profile is an isolated workspace: connections, groups, known SSH hosts, saved queries, history, open tabs and settings. Only one profile is open at a time. When you create one, choose how the 32-byte profile key is protected:

- **System keychain** (recommended): macOS Keychain, Windows Credential Manager, Linux Secret Service.
- **Master password:** asked every time you open the profile. Used automatically on Linux without a Secret Service. Forgetting it loses the profile, so keep an exported backup.

### Connections

Create one with **New connection**. Pick the kind (MySQL or PostgreSQL), then:

- **Endpoint:** TCP (host and port), Unix socket (macOS / Linux), or a URI. A password pasted inside a URI is moved to the encrypted secret store and removed from the saved URI.
- **TLS:** Disable, Prefer (default), Require, Verify CA, Verify full. For `*.rds.amazonaws.com` hosts, Verify full with the bundled RDS CA bundle is suggested. A MySQL 5.7 server that only offers DHE ciphers falls back to plaintext in Prefer mode, with a warning.
- **SSH tunnel:** password, private key (with passphrase) or agent. The first time a host is seen you are asked to trust its key; a changed key blocks the connection (remove the old key in **Settings → Known hosts** if the change is intentional).
- **Environment** (Dev / Staging / Prod / Other), **read-only**, group (folder) and default database.
- **Test connection** before saving. Double-click a connection in the tree to open it.

### Explorer

Browse databases / schemas and their tables, views, routines, triggers, sequences and indexes. There is a quick filter at the top of the tree, context menus per object kind, **View DDL** for any object, and `⌘P` / `Ctrl+P` quick open.

### SQL editor

- Run: `⌘↵` runs the statement at the cursor (or the selection); `⌘⇧↵` runs everything. A script with several statements produces one result tab each and stops on the first error.
- **Stop** cancels the query on the server.
- Auto-commit is on by default; switch to **manual transaction** to get Commit / Rollback buttons. The status line shows execution time, row count and transaction state.
- Tabs are autosaved every 3 seconds and restored on restart.

### Result grid and table data

- Opening a table pages on the server (`LIMIT` / `OFFSET`), with sort and filters. Filters support comparison operators, `LIKE`, `IS NULL`, and `IN` / `NOT IN` with a comma-separated list (quote values that contain commas).
- Editing is available when the rows come from a single table with a primary key or non-null unique key (otherwise the grid is read-only and says why). Edit cells (date/time columns have pickers), add or delete rows; changes stay pending and highlighted. Review them in the **SQL preview**, then **Apply**: everything runs in one transaction, each `UPDATE` / `DELETE` is keyed and must affect exactly one row, otherwise all is rolled back.
- Copy a cell, a row, or rows as `INSERT`. Export a result to **CSV** or **JSON**.

### Production safety

| Mechanism | Behavior |
|---|---|
| Environment color | Prod is red, Staging orange, Dev green, in the tab, status bar, editor header and tree. The window title shows `[PROD]`. |
| Read-only | Writes are blocked by the client classifier and also by the server session (`READ ONLY` transaction / `default_transaction_read_only`). |
| Dangerous statements | `DROP`, `TRUNCATE`, `DELETE` / `UPDATE` without `WHERE` always ask for confirmation, showing the statement and connection name. |
| Prod connections | Every write or DDL statement asks for confirmation; the most destructive ones require **typing the object name**. |

### Saved queries and history

Save the editor content as a saved query (per connection / database). History records every run per profile with a Unicode-aware search box; it can be turned off in Settings. Passwords in `IDENTIFIED BY`, `PASSWORD '...'`, URIs and similar patterns are masked.

### Export and import a profile

**Settings → Profile backup → Export profile…** creates a `.ncprofile`: choose connections, whether to include passwords (default yes), saved queries (default yes), history (default no) and embedded SSH keys (default no). The passphrase must be at least **12 characters** (a strength meter helps). There is no unencrypted export. **Import** asks for the passphrase, shows a preview, lets you import as a new profile or merge, and resolves duplicate connections (skip / overwrite / copy).

### Keyboard shortcuts

On macOS the modifier is `⌘`; on Windows and Linux it is `Ctrl`. Open the cheat-sheet with `⌘/` (outside the SQL editor, where it toggles a comment) or with the button in Settings.

| Area | Action | macOS | Windows / Linux |
|---|---|---|---|
| Global | New query tab | `⌘T` | `Ctrl+T` |
| Global | Close tab | `⌘W` | `Ctrl+W` |
| Global | Quick open object | `⌘P` | `Ctrl+P` |
| Global | Keyboard shortcuts | `⌘/` | `Ctrl+/` |
| Grid | Apply pending changes | `⌘S` | `Ctrl+S` |
| Grid | Refresh | `⌘R` / `F5` | `Ctrl+R` / `F5` |
| Grid | Discard changes | `⌘⇧Z` | `Ctrl+Shift+Z` |
| Grid | Add row | `⌘I` | `Ctrl+I` |
| Grid | Delete rows | `⌘⌫` | `Ctrl+Delete` |
| Grid | Copy as INSERT | `⌘⇧C` | `Ctrl+Shift+C` |
| Tree | Refresh | `F5` / `⌘R` | `F5` / `Ctrl+R` |
| Tree | Open | `Enter` | `Enter` |
| Editor | Run statement / selection | `⌘↵` | `Ctrl+Enter` |
| Editor | Run all | `⌘⇧↵` | `Ctrl+Shift+Enter` |
| Editor | Format SQL | `⌘⇧F` | `Ctrl+Shift+F` |
| Editor | Save query | `⌘S` | `Ctrl+S` |
| Editor | Toggle comment | `⌘/` | `Ctrl+/` |

Source of truth: [`ui/src/lib/shortcuts.ts`](ui/src/lib/shortcuts.ts).

### Languages and theme

Vietnamese and English (`ui/src/i18n/{vi,en}.json`). The default follows the system; change it in **Settings**, no restart needed. Light and dark themes follow the system.

## Security

- **Secrets never leave Rust.** The webview never receives a saved password; password fields only send what you just typed. Errors are returned as codes and translated in the UI.
- **Encrypted local storage.** `profile.db` is a SQLCipher database (including the `secrets` table). Its random 256-bit key is kept in the OS keychain or wrapped by your master password (age). `app.json` contains no secrets.
- **Encrypted exports only.** `.ncprofile` files use age with a passphrase of 12+ characters.
- **Logs and history are redacted** for known password patterns.
- **Tight webview:** strict CSP, minimal Tauri capabilities, no remote content.
- **No telemetry, no auto-update.**
- Dependencies are checked with `cargo deny` and `pnpm audit`.

## Testing

```sh
cargo test --workspace                          # unit + fake-driver tests, no Docker
cargo test --workspace --features integration   # real MySQL / PostgreSQL / SSH in Docker
pnpm -C ui test                                 # i18n key check + Vitest
pnpm -C ui e2e                                  # WebdriverIO + tauri-driver (Linux / Windows CI)
```

- Integration tests start containers (MySQL 5.7 and 8.0, PostgreSQL 12 and 16, an OpenSSH server, a MySQL 5.7 TLS image). Build the test-only images first with `scripts/build-test-images.sh`.
- To run the MySQL integration tests against an existing server instead, set `NC_TEST_MYSQL_URL` (for example `mysql://user:pass@127.0.0.1:3306`) in your shell only. Never commit it.

### Results

| Suite | Result | Source |
|---|---|---|
| `cargo test --workspace -q` | **543 passed**, 0 failed, 2 ignored | Run on 2026-12-13, commit `face7d1`, macOS |
| `pnpm -C ui test` | **169 tests passed** in 41 files; i18n check: 626 keys in both languages | Run on 2026-12-13, commit `face7d1` |
| Integration (Docker), MySQL 5.7 and 8.0 | 58 passed (`nc-driver-mysql` integration suite, both versions) | Recorded in the task 21 report, commit `ea47509` (2026-12-13); counts have grown since |
| Integration (Docker), PostgreSQL 12 and 16 | 46 passed (`nc-driver-postgres` integration suite, both versions) | Same report and commit |
| MySQL 5.7 TLS tests | Added in `3f04e91` (`mysql57-tls` image: handshake failure and Prefer-fallback cases); passing at that commit | Task 14 report |
| SSH tunnel integration | 15 passed, 1 ignored | Task 13 report |
| Coverage of `nc-core`, `nc-secrets`, `nc-profile` | **96.97 % lines** (gate: 80 %) | `cargo llvm-cov`, task 26 report (up to commit `b9b0784`); not re-run since |
| E2E (`ui/e2e`) | **Not run yet** | See below |

The integration and coverage rows are the latest *recorded* numbers from the development reports (kept locally, not part of the repository), not from a fresh run; they are dated by the commit they came from. The E2E specs (`ui/e2e`, WebdriverIO + tauri-driver) only run in CI on Linux and Windows, because tauri-driver has no macOS support, and they have **not run yet**. macOS is checked by hand with [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md).

## Project structure

| Path | Purpose |
|---|---|
| `crates/nc-core` | Driver traits, value model, SQL classifier and splitter, redaction, `FakeDriver` |
| `crates/nc-driver-mysql` | MySQL / MariaDB driver |
| `crates/nc-driver-postgres` | PostgreSQL driver |
| `crates/nc-profile` | Encrypted profile database (SQLCipher), migrations, export / import |
| `crates/nc-secrets` | Key vaults (OS keychain, master password) and the secret store |
| `crates/nc-tunnel` | SSH tunnel and known-hosts handling |
| `crates/nc-testkit` | Test helpers and Docker images (sshd, MySQL 5.7 TLS) |
| `src-tauri` | The desktop app (`nc-app`): Tauri commands, query engine, logging |
| `ui` | React + TypeScript frontend (Vite, CodeMirror, glide-data-grid, i18next) and E2E specs |
| `scripts` | Test image builder, 1M-row seed SQL, RDS CA update |
| `docs` | Spec, plan, install guide, acceptance checklist |

## Documentation

- Design spec (Vietnamese): [docs/superpowers/specs/2026-12-12-navichicken-design.md](docs/superpowers/specs/2026-12-12-navichicken-design.md)
- Phase 1 plan: [docs/superpowers/plans/2026-12-12-navichicken-phase-1.md](docs/superpowers/plans/2026-12-12-navichicken-phase-1.md)
- Install guide: [docs/INSTALL.md](docs/INSTALL.md)
- Acceptance checklist: [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md)

## Roadmap

- **Phase 1** (done on this branch): foundation, MySQL and PostgreSQL.
- **Phase 2:** Redis and MongoDB (key browser, console, document views, find / aggregate editors).
- **Phase 3:** table designer, DDL editors, data import / export (CSV, JSON, SQL, xlsx), SQL dump and large file execution, users and privileges.
- **Phase 4:** schema compare with a generated sync script.
- **Phase 5:** clone database and data transfer (same engine first, cross-engine as 5b).
- **Later:** RDS IAM login, SSH jump host, Redis Sentinel, data compare, ER diagrams, more datasources, auto-update.

## License

MIT License, see [LICENSE](LICENSE).
