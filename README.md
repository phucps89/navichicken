English | [Tiếng Việt](README.vi.md)

# Navichicken

Navichicken is a fast, safe desktop database client for **MySQL**, **PostgreSQL** (including AWS RDS), **Redis** and **MongoDB**, built with **Rust** and **Tauri 2**. It runs on macOS, Windows and Linux. It is made for daily work with several databases at once, and for sharing connection profiles with teammates without ever exposing a password. Secrets stay in the Rust backend, the local profile database is encrypted, and production connections have guard rails against destructive mistakes.

> Status: Phase 1 (MySQL + PostgreSQL foundation) and Phase 2 (Redis + MongoDB) are implemented on branch `feat/phase-2`; Phase 3a (schema management) is implemented on `feat/phase-3a`, with its [acceptance checklist](docs/acceptance/phase-3a.md) still to run. Version 0.1.0; `v0.2.0` is tagged once the [Phase 2 acceptance checklist](docs/acceptance/phase-2.md) passes on all three platforms.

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

## Features (Phase 2)

- **Redis** (6 and 7): standalone, TLS (`rediss://`), ACL user and password, database index, SSH tunnel; Redis Cluster directly (never through SSH).
  - **Key browser:** keys are read with `SCAN` only (one page per click, pattern and type filter), shown as a tree split on a separator (`:` by default, set per connection). The app never sends `KEYS`.
  - **Viewers and editors** for string (text, JSON, hex), hash, list, set, sorted set and stream (with consumer groups); TTL (view, set, remove), rename, delete, new key. Big values are read in windows and previews, never all at once.
  - **Console** with history (Up / Down), `MULTI` transactions and Stop; server panel with `INFO`, clients and slow log.
- **MongoDB** (5 to 8): `mongodb://` and `mongodb+srv://` URIs or the form, TLS, `authSource`, replica set, SSH tunnel (one server, `directConnection`).
  - **Explorer:** databases, collections, views, time-series collections and indexes.
  - **Collection tab:** filter / projection / sort / skip / limit, count, pages of 500 documents as a table or a JSON tree; insert, edit (a whole document as shell JSON, or one field in the table, keeping its BSON type) and delete documents, each reviewed before it runs.
  - **Query tab:** `find` and `aggregate` (pipeline as a JSON array, with stage snippets), `explain` (query plan or execution statistics).
  - **Indexes:** create (keys, name, unique, sparse, TTL) and drop. **Export** results to Extended JSON or CSV.
  - No JavaScript shell (no mongosh): every operation goes through structured JSON editors, so writes can always be classified.
- **Same safety rules** as SQL: read-only connections are enforced in the app and again in the driver (Redis write commands, Mongo writes and `$out` / `$merge`), Prod asks before every write, `FLUSHDB` / `FLUSHALL` always ask, `FLUSHALL` on Prod asks for the connection name.
- Passwords pasted inside `redis://`, `rediss://`, `mongodb://` or `mongodb+srv://` URIs go to the encrypted secret store, like SQL passwords; console lines with secrets (`AUTH`, `CONFIG SET requirepass`, …) are masked in history.

## Features (Phase 3a)

- **Table designer** (MySQL, PostgreSQL): columns, primary key, indexes, foreign keys, checks and table options, for new and existing tables. Every statement is previewed with its impact (instant, in place, rewrites, locks) and a data-loss flag before anything runs.
- **Views, routines and triggers:** an editor with templates for new objects, and editing of existing ones.
- **Databases and schemas:** create and drop, change a MySQL database's character set, rename and drop tables from the explorer.

## Screenshot

The screenshot is captured from the running app (macOS, dev build, isolated data directory, no real data).

![New profile dialog: choose the system keychain or a master password](docs/screenshots/new-profile.png)
*Creating a profile: protect the profile key with the system keychain or with a master password.*

## Install

### Option A: download a release

Get the installer from the repository's **Releases** page (built by `.github/workflows/release.yml` when a `v*` tag is pushed):

| OS | File |
|---|---|
| macOS 13.3 or later (Apple Silicon and Intel) | `Navichicken_<version>_universal.dmg` |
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

Create one with **New connection**. Pick the kind (MySQL, PostgreSQL, Redis or MongoDB), or paste a URI (`mysql://`, `postgres://`, `redis://`, `rediss://`, `mongodb://`, `mongodb+srv://`): the kind follows its scheme. Then:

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

### Table designer

Open it from the tree: **Design table** on a table, or **New table** on a database (MySQL), a schema (PostgreSQL) or a **Tables** group. Edit in the sub-tabs, then **Preview & apply**: the **DDL preview** lists the statements in the order they run. Only those statements run; if they no longer match what was previewed, nothing runs and you preview again. **Open in editor** copies them to a query tab. A rename is sent as a rename, never as drop and create.

- **Impact labels:** *Instant*, *In place (online)*, *Rewrites the table*, *Locks the table*, plus a red *May lose data*. They are predictions from the engine and server version.
- **What is blocked by default.** On PostgreSQL a statement that rewrites or locks the table is not run, in any environment, until you choose **Run with lock**. On MySQL `ALTER TABLE` asks the server to run online (`ALGORITHM=INSTANT`, or `INPLACE, LOCK=NONE`), so the server refuses instead of locking; you are then offered **Run again with lock**. Adding a foreign key to a MySQL table that has rows needs **Run with lock** up front. The choice covers the next apply only: while it is on, the designer says so and offers **Back to safe**, and any apply outcome, reload or restart sets it back to safe.
- **Lock waits** give up after 5 s (**Settings → DDL lock timeout**, 1 to 600 s) and report that the table is busy.
- **Partial apply.** MySQL commits each statement: the run stops at the first error, the table is read again and the preview shows only what is left. PostgreSQL runs the statements in one transaction and rolls it back on error; `CREATE INDEX CONCURRENTLY` and constraint validation run after it, so their failure leaves the earlier changes applied (the half-built index or unvalidated constraint is removed). If the connection is lost and the outcome is unknown, reload before applying again.
- **Concurrent change.** If the table changed on the server since you opened it, nothing runs. **Reload** reads it again and puts your pending changes on top (a pending rename stays a rename); what cannot be merged is listed for you to decide.
- **Drafts** are autosaved every 3 seconds and restored after a restart. Closing the tab discards its draft.
- **Confirmations:** every DDL statement on Prod; drops and data-loss statements in every environment; on Prod, dropping a table, database or schema asks you to type its name. Read-only connections run no DDL.
- **Foreign keys on MySQL** need an index that starts with their columns. The designer does not add it for you: add it in **Indexes**, or the design is refused.
- **Limits:** only the open table is edited (changing a column that another table's foreign key references is refused); PostgreSQL cannot reorder columns; generated columns, partitioning and attributes the designer cannot reproduce are read-only, or the change is refused.

### Views, routines, triggers

Use **New…** on a Views, Procedures, Functions or Triggers group (a template opens), **Edit** on an object, **Drop** to remove one. **Apply** first previews the statements. No `DELIMITER` is needed. In edit mode the object cannot be renamed. If the object changed on the server since you opened it, nothing runs; **Reload** replaces your text with the server's (it asks first).

- **MySQL views** use `CREATE OR REPLACE`. **MySQL routines and triggers** have no replace, so they are dropped and created again: privileges granted on the routine are lost, and calls or writes in between do not see it.
  - A routine is first created under a temporary name (then dropped); if that fails, the original is not touched.
  - The `DEFINER` is kept as written. If your user may not set it, nothing is dropped.
  - If the new definition fails after the drop, the app runs the original definition again. If it cannot, or the outcome is unknown, the tab keeps the original definition, across restarts, until you dismiss it, and **Apply** stays off meanwhile. Closing such a tab asks first.
- **PostgreSQL** uses `CREATE OR REPLACE` where it can (triggers from version 14, else drop and create in one transaction). Overloaded functions are listed separately, with their arguments. Changing the arguments drops the old overload and creates a new one. `BEGIN ATOMIC` bodies cannot be edited.

### Redis

- **Connection:** mode Standalone or Cluster, database index (a cluster has only database 0), ACL user and password, TLS, key separator. A Redis Cluster is reached directly: it cannot go through an SSH tunnel (the nodes answer with their internal addresses), and the form says so.
- **Browser:** open a database (`db0 (n)` under the connection) to get its tab with three views: **Keys**, **Console** and **Server**. Type a pattern (glob, `*` by default), pick a type if you want, and press **Scan**: each press reads one more page with `SCAN`, so browsing a database with millions of keys never blocks the server. Keys are grouped in folders by the separator. Keys that are not valid text are shown escaped (`"\xff\x00k"`) and kept byte for byte.
- **Viewers:** a string as text, JSON or hex; a hash or set in pages of 100 with a pattern filter; a sorted set by rank windows of 100, ascending or descending (scores stay exact strings); a list by index windows of 100 (jump to an index, push to head or tail, edit, remove); a stream newest first, with its consumer groups. Values over 64 KiB arrive as previews with their full length; **Load full** reads one completely (up to 64 MiB). Each item is edited in a dialog, as text or as escaped bytes.
- **Key actions:** set or remove the TTL, rename, delete, **New key** (any type, with its first values and an optional TTL). **Deleting a key in the browser always asks for confirmation**, in every environment.
- **Console:** one command per line, Enter runs it, Up / Down recall earlier lines (stored redacted in the profile history). `MULTI` / `EXEC` work; the prompt shows the open transaction. **Stop** abandons a running command (Redis has no server-side cancel; the console's own connection is dropped and a new one opens for the next line). The console refuses `KEYS` (use the browser), `MONITOR`, `SUBSCRIBE` and `AUTH`. Console `DEL` and `UNLINK` are ordinary writes: they are blocked on a read-only connection and confirmed only on Prod, unlike the browser's Delete.
- **Server:** `INFO` (with a field filter), the client list and the slow log; on a cluster, pick the node.

### MongoDB

- **Connection:** paste a `mongodb://` or `mongodb+srv://` URI, or fill in the form (host, port, user, `authSource`, replica set, `directConnection`, TLS). A URI with several hosts or extra options is kept as a URI (without its password). Through an SSH tunnel MongoDB reaches one server only, so `directConnection=true` is always set there.
- **SRV fallback:** some networks (zero-trust clients, corporate DNS) cannot answer the SRV lookup of `mongodb+srv://`. The connection then fails with "The mongodb+srv:// address could not be resolved" and the form suggests the fallback: a `mongodb://` URI with the host list, `tls=true` and the `replicaSet` (see [docs/INSTALL.md](docs/INSTALL.md)).
- **Collection tab:** double-click a collection (or **Open data**). The query bar takes a filter, projection and sort in shell JSON (`{status: "paid"}`, `ObjectId("…")`, `ISODate("…")`), skip and limit; **Count** counts the filter's matches. Results come in pages of 500, as a table or a JSON tree.
- **Editing:** **Insert** takes one document or an array; **Edit** opens the selected document as shell JSON; double-clicking a cell edits that one field and keeps its BSON type (Int32 stays Int32, Decimal128 stays Decimal128). Every write is shown as the operation it will run (`insertMany`, `replaceOne`, `updateOne`, `deleteMany`) before **Save**; **Delete** always asks for confirmation. A document changed by someone else since it was loaded is not overwritten: the page is read again.
- **Query tab:** **New query here** on a collection. Switch between **Find** and **Aggregate** (pipeline as a JSON array of stages, `$` offers stage snippets). `⌘↵` / `Ctrl+Enter` runs, **Cancel** stops it on the server (`killOp`). **Explain** shows the winning plan (query plan or execution statistics).
- **Indexes:** the collection tab's **Indexes** view lists them; create one (keys, name, unique, sparse, TTL) or drop one.
- **Export:** **Export** writes the result to JSON (canonical Extended JSON, lossless) or CSV.

### Known limits (Phase 2)

- Export from a **collection tab** covers the page shown (at most 500 documents). To export more, run the find in a **query tab** and export there.
- A document larger than about **8 MiB** cannot be replaced from the **Edit** dialog (the guarded replace carries the document twice and the server refuses it); editing single fields in the table still works.

### Production safety

| Mechanism | Behavior |
|---|---|
| Environment color | Prod is red, Staging orange, Dev green, in the tab, status bar, editor header and tree. The window title shows `[PROD]`. |
| Read-only | Writes are blocked by the client classifier and also by the server session (`READ ONLY` transaction / `default_transaction_read_only`). |
| Dangerous statements | `DROP`, `TRUNCATE`, `DELETE` / `UPDATE` without `WHERE` always ask for confirmation, showing the statement and connection name. |
| Prod connections | Every write or DDL statement asks for confirmation; the most destructive ones require **typing the object name**. |
| Redis | Read-only blocks every write command, also when queued in `MULTI`, inside `EVAL` / `FCALL`, or unknown (an unknown command counts as a write). `FLUSHDB` / `FLUSHALL` always ask; on Prod, `FLUSHALL` asks for the **connection name**. Deleting keys from the browser always asks. |
| MongoDB | Read-only blocks inserts, updates, deletes, index changes and pipelines with `$out` / `$merge` (anywhere in the pipeline), in the app and again in the driver. Deleting documents always asks. |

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
| Grid | Find in data | `⌘F` | `Ctrl+F` |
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
cargo test --workspace --features integration   # real MySQL / PostgreSQL / Redis / MongoDB / SSH in Docker
pnpm -C ui test                                 # i18n key check + Vitest
pnpm -C ui e2e                                  # WebdriverIO + tauri-driver (Linux / Windows CI)
```

- Integration tests start containers (MySQL 5.7 and 8.0, PostgreSQL 12 and 16, Redis 7.2 and 6.2, a three-node Redis Cluster, MongoDB 7.0 and 5.0, an OpenSSH server, a MySQL 5.7 TLS image). Build the test-only images first with `scripts/build-test-images.sh`. The Redis and MongoDB suites are run with `-- --test-threads=1`.
- The E2E specs (`ui/e2e`) cover profiles, SQL query and edit, Redis (hash edit, console, read-only block) and MongoDB (insert, aggregate, edit). Point them at throwaway servers with `NC_E2E_MYSQL_URI`, `NC_E2E_POSTGRES_URI`, `NC_E2E_REDIS_URI` and `NC_E2E_MONGO_URI` (see `ui/e2e/env.ts`).
- The designer spec (`ui/e2e/designer.e2e.ts`) creates a table with a foreign key and renames a column on MySQL and PostgreSQL. The app's own integration tests (`cargo test -p nc-app --features integration -- --test-threads=1`) include the DDL suite.
- To run the MySQL integration tests against an existing server instead, set `NC_TEST_MYSQL_URL` (for example `mysql://user:pass@127.0.0.1:3306`) in your shell only. Never commit it.

### Results

| Suite | Result | Source |
|---|---|---|
| `cargo test --workspace -q` | **853 passed**, 0 failed, 2 ignored | Run on 2026-12-14, commit `f22e10c` + the Phase 2 docs/E2E change, macOS |
| `pnpm -C ui test` | **455 tests passed** in 80 files; i18n check: 1107 keys in both languages | Run on 2026-12-14, same tree |
| Integration (Docker), Redis 7.2 / 6.2 / Cluster | 39 passed (`nc-driver-redis --test redis`, `--test-threads=1`); 2 of them passed only on a rerun after a Docker Desktop port-mapping error | Run on 2026-12-14, same tree, macOS |
| Integration (Docker), MongoDB 7.0 / 5.0 | 32 passed (`nc-driver-mongo --test mongo`, `--test-threads=1`); 1 passed only on a rerun after the same Docker error | Run on 2026-12-14, same tree, macOS |
| Integration (Docker), MySQL 5.7 and 8.0 | 58 passed (`nc-driver-mysql` integration suite, both versions) | Recorded in the task 21 report, commit `ea47509` (2026-12-13); counts have grown since |
| Integration (Docker), PostgreSQL 12 and 16 | 46 passed (`nc-driver-postgres` integration suite, both versions) | Same report and commit |
| MySQL 5.7 TLS tests | Added in `3f04e91` (`mysql57-tls` image: handshake failure and Prefer-fallback cases); passing at that commit | Task 14 report |
| SSH tunnel integration | 15 passed, 1 ignored | Task 13 report |
| Coverage of `nc-core`, `nc-secrets`, `nc-profile` | **96.97 % lines** (gate: 80 %) | `cargo llvm-cov`, task 26 report (up to commit `b9b0784`); not re-run since |
| E2E (`ui/e2e`) | **Not run yet** | See below |

The MySQL, PostgreSQL, TLS, SSH and coverage rows are the latest *recorded* numbers from the development reports (kept locally, not part of the repository), not from a fresh run; they are dated by the commit they came from. The E2E specs (`ui/e2e`, WebdriverIO + tauri-driver) only run in CI on Linux and Windows, because tauri-driver has no macOS support, and they have **not run yet** (the Redis spec runs on Linux only). macOS is checked by hand with [docs/acceptance/phase-1.md](docs/acceptance/phase-1.md) and [docs/acceptance/phase-2.md](docs/acceptance/phase-2.md).

## Project structure

| Path | Purpose |
|---|---|
| `crates/nc-core` | Driver traits, value model, SQL classifier and splitter, redaction, `FakeDriver` |
| `crates/nc-driver-mysql` | MySQL / MariaDB driver |
| `crates/nc-driver-postgres` | PostgreSQL driver |
| `crates/nc-driver-redis` | Redis driver (standalone and cluster, key browser, console) |
| `crates/nc-driver-mongo` | MongoDB driver (find, aggregate, explain, writes, indexes) |
| `crates/nc-profile` | Encrypted profile database (SQLCipher), migrations, export / import |
| `crates/nc-secrets` | Key vaults (OS keychain, master password) and the secret store |
| `crates/nc-tunnel` | SSH tunnel and known-hosts handling |
| `crates/nc-testkit` | Test helpers and Docker images (sshd, MySQL 5.7 TLS, Redis Cluster) |
| `src-tauri` | The desktop app (`nc-app`): Tauri commands, query engine, logging |
| `ui` | React + TypeScript frontend (Vite, CodeMirror, glide-data-grid, i18next) and E2E specs |
| `scripts` | Test image builder, 1M-row seed SQL, RDS CA update |
| `docs` | Spec, plan, install guide, acceptance checklist |

## Documentation

- Design spec (Vietnamese): [docs/superpowers/specs/2026-12-12-navichicken-design.md](docs/superpowers/specs/2026-12-12-navichicken-design.md)
- Phase 1 plan: [docs/superpowers/plans/2026-12-12-navichicken-phase-1.md](docs/superpowers/plans/2026-12-12-navichicken-phase-1.md)
- Phase 2 plan: [docs/superpowers/plans/2026-12-13-navichicken-phase-2.md](docs/superpowers/plans/2026-12-13-navichicken-phase-2.md)
- Phase 3a design (Vietnamese) and plan: [design](docs/superpowers/specs/2026-12-15-navichicken-phase-3a-design.md), [plan](docs/superpowers/plans/2026-12-15-navichicken-phase-3a.md)
- Install guide: [docs/INSTALL.md](docs/INSTALL.md)
- Acceptance checklists: [Phase 1](docs/acceptance/phase-1.md), [Phase 2](docs/acceptance/phase-2.md), [Phase 3a](docs/acceptance/phase-3a.md)

## Roadmap

- **Phase 1** (done): foundation, MySQL and PostgreSQL.
- **Phase 2** (done on this branch, acceptance pending): Redis and MongoDB (key browser, console, document views, find / aggregate editors).
- **Phase 3a** (implemented, acceptance pending): table designer, view / routine / trigger editors, database and schema management.
- **Phase 3b:** data import / export (CSV, JSON, SQL, xlsx), SQL dump and large file execution; users and privileges later.
- **Phase 4:** schema compare with a generated sync script.
- **Phase 5:** clone database and data transfer (same engine first, cross-engine as 5b).
- **Later:** RDS IAM login, SSH jump host, Redis Sentinel, a MongoDB shell (only if writes can still be classified), data compare, ER diagrams, more datasources, auto-update.

## License

MIT License, see [LICENSE](LICENSE).
