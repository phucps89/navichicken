# Phase 2 follow-ups

Work deferred during Phase 2 (Redis and MongoDB support) that is still open at the end of
the phase. Fixed items are not listed here. Every Critical and Important finding of the final
review was fixed, and so is everything in this list that would lose data, leak a secret or
bypass a safety gate. What is left is hardening, edge sizes, UX, wording and test gaps.

Each bullet gives the problem, where it is, what the user sees, and a suggested fix. Tags:
`safety` (a safety or secret concern, low risk), `ux`, `perf`, `edge` (rare input or
topology), `wording`, `test`, `docs`.

The README's "Known limits (Phase 2)" section lists the limits users should know about.
They are not repeated here.

## Must verify before v0.2.0

- **First CI run.** CI has never run on this branch. That includes the E2E specs in `ui/e2e`
  (profiles, SQL, `redis.e2e.ts` on Linux only, `mongo.e2e.ts` on Linux and Windows), the
  serialized Redis and Mongo integration steps, and the bindings drift check. Fix whatever
  fails, then record the passing run in `docs/acceptance/phase-2.md`. That file says the specs
  have not run yet.
- **Manual acceptance checklist.** Run `docs/acceptance/phase-2.md` by hand on macOS,
  Windows and Linux, using the packaged builds (`.dmg` / `.msi` / `.AppImage` / `.deb`), not
  debug builds. macOS has no tauri-driver, and Windows CI has no Redis.
- **Blank white window after a disconnect (not reproduced).** No component that throws was
  found: jsdom, WebKit and Chrome all kept the app rendered on every disconnect path. Error
  boundaries (`ui/src/app/ErrorBoundary.tsx`) now contain a render error and log it with the
  component stack. If the white window comes back, capture the webview devtools console
  (`tauri dev`, right-click → Inspect) and the app log. That will name the component.
- **`primaryauth` on a real Valkey.** History redaction masks `CONFIG SET primaryauth`
  (`crates/nc-core/src/redact.rs`, `CONFIG_SECRET_PARAM_NAMES`). This comes from Valkey 8's
  config table and was never checked against a running Valkey. Check the name, and look for any
  other credential aliases Valkey has.
- **Full integration suites after the last fixes.** The last full run of the Redis suite
  passed 39/39. The Mongo suite last passed 32/33, and the one failure was the known
  `PortNotExposed` fixture flake (see Tests and flakes). Run both suites once more with
  `--test-threads=1` on the release candidate.

## Redis driver (`crates/nc-driver-redis`)

- `safety` **A typed edit that times out says "did not respond in time" and nothing more.**
  `src/errors.rs` (`TimedOut` → `db.timeout`). The write may well have run. Add
  `outcome=unknown`, as the console's `run.timeout` does.
- `ux` **A console line sent on an already-closed console over-warns.** `src/console.rs`
  (`lost()` sends `outcome=unknown`). The UI says "whether it took effect is unknown" for a line
  that never left the client. Send `outcome=not_sent` when the console was already dead before
  the send.
- `edge` **Cluster topology queries can disagree during a failover.** `src/browse.rs`
  (`CLUSTER NODES` and `CLUSTER SLOTS` each go to a random node). A primary missing from SLOTS
  falls back to `ip:port`, which fails loudly (`ClusterConnectionNotFound`) on a cluster that
  announces hostnames. Route both queries to the same node.
- `edge` **Clusters that announce empty, NULL or wildcard endpoints still fail.**
  (`cluster-preferred-endpoint-type unknown-endpoint`.) Browse and the overview fail with a
  connection error. Support it, or add a one-line limit to the README's Known limits.
- `edge` **ASK redirects during live slot migration are not followed** (`src/connect.rs`).
  The command fails after 5 tries with `db.server_error` (prefix `ASK`). Follow `ASK` with
  `ASKING`.
- `edge` **A slot-owning primary with `noaddr` is silently skipped** (`src/browse.rs`).
  Only a degraded cluster has one. Report it as an error rather than skipping it.
- `edge` **A primary added in the middle of a scan and sorting before the current node is
  never visited** (`src/browse.rs`). Each page also costs one extra `CLUSTER NODES`. Cache the
  topology per scan and detect a change in it.
- `edge` **A hash field over 64 MiB is refused even for a preview** (`src/browse.rs`,
  `HashField` against `KV_FULL_VALUE_MAX`). The user gets `run.cell_too_large` instead of a
  preview. Preview it the way the fake does.
- `edge` **One key whose `TYPE` fails during a migration fails the whole cluster page**
  (`src/browse.rs`). Skip or mark that key instead.
- `ux` **`is_denied` treats every `db.server_error` as "denied"** (`src/browse.rs`). Real
  `CONFIG` or `MEMORY` errors are hidden behind the 16-database fallback. Match the
  NOPERM/denied error kinds only.
- `perf` **Smaller costs in browsing.** The per-database browser map grows for every database
  asked, including a failing `SELECT`. Window items are cut on the client after the full
  transfer. `key_info` is 5 sequential round trips. Pipeline the round trips, and request
  windows the server can cut.
- `edge` **Gaps in typed writes** (`src/write.rs`). Create does not validate the TTL. Empty
  argument lists send commands with the wrong arity. A stream Create with ~4000+ fields hits
  Lua's `unpack` limit. Refuse these up front with a clear error.
- `perf` **A cluster delete sends one `UNLINK` per key** (`src/write.rs`). It is slow on many
  keys, and on failure it loses count of how far it got (`UNLINK` is idempotent, so a retry is
  safe). Group the keys by slot.
- `safety` **Console secret masking in error text is approximate** (`src/console.rs`,
  `Secrets`). Short secrets over-mask, which garbles error text. A secret containing a newline
  is not masked. A mistyped keyword (`AUHT s3cret`) is not recognised. The scan costs time on
  big arguments. Move `Secrets` out of `console.rs` and mask by argument position.
- `edge` **Cluster console liveness has gaps** (`src/console.rs`). The console stays open
  after `ClusterConnectionNotFound`. `is_alive` has no time bound. `on_node(None)` may pick a
  failed primary. A response timeout closes the console during a blocking command. Bound
  `is_alive` with a timeout and re-resolve the node.
- `perf` **Small console nits.** `parse_db_index` accepts values above 2^31−1 (harmless).
  Opening a console costs one extra `CONFIG GET`. The connect-with-timeout block for clusters
  is duplicated.

## MongoDB driver (`crates/nc-driver-mongo`)

- `wording` **A failed guarded replace reads like SQL.** `edit.affected_rows_mismatch` /
  `edit.missing_key` (`src/write.rs`, `en.json`/`vi.json`) say "Statement 1 changed 0 rows …
  Everything was rolled back". For Mongo, nothing was written and nothing was rolled back.
  Use Mongo text, such as "The document changed since it was loaded; nothing was saved".
- `ux` **A sub-document shaped like a type wrapper is shown and edited as that type.**
  `{v: {"$numberDecimal": "5"}}` appears as a Decimal128. An in-place cell edit then turns the
  Object into a Decimal128. Mark cells of documents that fail `round_trips` read-only. This
  needs a per-row flag, which changes the IPC contract.
- `edge` **`authSource` is lost when the user name is only in the form.** With no user info in
  the URI, the mongodb crate drops the URI's and the SRV TXT `authSource`, and auth falls back
  to `admin`. Only a URI typed in the form's URI mode is affected (import moves `authSource`
  into the options). It fails loudly with an auth error. The workaround is the Auth source
  field. Copy `authSource` into the options when the URI has no user info.
- `ux` **A partial `insert_many` failure does not say how many documents were inserted**
  (`src/write.rs`). The ordered insert stops at document k, and only the error is shown. Report
  k−1 inserted.
- `safety` **An `unreachable!` sits in a safety path** (`src/guard.rs:28`). It truly cannot be
  reached, but return an `app.internal` error instead of panicking.
- `perf` **`check_editable` formats and parses the document twice** (`src/write.rs`,
  `round_trips` and then `back`). Near 16 MiB this doubles CPU and memory per replace. Reuse
  one parse. SetFields also adds one `find_one` per cell edit.
- `edge` **A guarded replace over ~8 MiB fails with the raw server error** (`src/write.rs`).
  The limit is in the README. Map it to a clear code, and add a test.
- `edge` **Small Mongo driver gaps.** The cancel path returns `Err` when `$currentOp`/`killOp`
  fails even though the flag is set. Errors after a cancel are reported as `query_canceled`. The
  flag is not checked before the final partial flush. When the Prefer-plaintext retry fails, the
  TLS attempt's error is dropped. Validation does not percent-decode URI query keys. Test
  Connection succeeds for an anonymous client on a server that requires auth. Plaintext
  detection relies on the tokio-rustls text "tls handshake eof".
- `edge` **Shell-JSON edge cases** (`src/shell_json.rs`). Some valid JSON with unusual line
  terminators is rejected (loudly, with line and column). An integer literal beyond i64
  silently becomes a lossy Double (mongosh does the same). Non-canonical NaN bits are not kept.
  Document these, or keep the integer as Decimal128.
- `edge` **Repeated paths and field-path errors in writes** (`src/write.rs`). A repeated path
  in `SetFields` silently keeps the last value (the UI never sends one). A bad field path shows
  "JSON text not valid". `DeleteByIds` with duplicate ids warns falsely.
- `edge` **The canonical id is ambiguous for an `_id` sub-document `{"$oid": hex}`**
  (`src/write.rs`, `parse_id`). It parses as an ObjectId, so a delete could target an
  ObjectId twin. That is very rare, and deletes always confirm with the ids listed. Regex
  options are reordered on read (harmless).

## Core and profile (`crates/nc-core`, `crates/nc-profile`)

- `safety` **`PUBLISH` / `SPUBLISH` count as reads** (`nc-core/src/kv/commands.rs`,
  `READ_COMMANDS`). A read-only console (Prod read-only too) may publish. That is not a
  dataset write, but consumers react to it (job triggers, cache invalidation). Count them as
  writes.
- `ux` **`-0.0` renders as `0`** (`nc-core/src/value.rs`, `to_display_string`). Copy and
  CSV lose the sign. This changed from Phase 1. Keep the sign.
- `edge` **A delete preview lists every key** (`nc-core/src/kv.rs`, `KvOp::preview` Delete).
  For 10k keys that is about 2 MB of confirmation text. Cap it and show "… and N more".
- `edge` **One unknown `language` value fails the whole history search**
  (`nc-profile/src/repo/history.rs`, `from_db`). Only a row written by a newer build has one.
  Skip such a row or default it.
- `edge` **Importing history ignores the language when de-duplicating**
  (`nc-profile/src/repo/history.rs`, `insert_if_absent_on`). A collision needs the same text,
  connection and microsecond timestamp. Add `language` to the check.
- `safety` **Redaction leaves some invalid ACL rules unmasked**
  (`nc-core/src/redact.rs`). A selector or a spaced rule (`> pass`), and a rule whose quoted
  text starts with whitespace (`" >pass"`), are left as they are. Redis rejects these lines as
  invalid rules, so nothing is set. Mask any token that contains `>`/`<` after optional
  whitespace.
- `safety` **`?pwd=` / `?password%20=` are not stripped from a Mongo URI**
  (`nc-core/src/config.rs`). Mongo validation refuses unknown options, so such a URI is never
  saved, and log redaction still masks `pwd=`. Add both forms to the refusal list.
- `ux` **Redaction over-masks a SQL line that starts with `config SET`**
  (`nc-core/src/redact.rs`). For example, `UPDATE\nconfig SET value = 'on', b = 1` has the
  table name at the start of line 2. That line is recorded as `config SET '***'`. Nothing
  leaks. Fail closed only when the raw arguments contain `\`, `pass` or `auth`.
- `edge` **Contradictory TLS options are ORed** (`src-tauri/src/commands/uri.rs`,
  `nc-core/src/config.rs`). With `tlsInsecure=true&tlsInsecure=false`, or `tlsInsecure`
  together with `tlsAllowInvalidCertificates=false`, the app picks Require where the driver
  would verify or reject. The connection is still encrypted. Refuse contradictory repeats.
- `wording` **The text for `config.uri_secret_param_unsupported` says "use the TLS fields
  instead"** (`en.json`/`vi.json`). That does not fit `AWS_SESSION_TOKEN` or `proxyPassword`.
  Give each param its own sentence.
- `docs` **The shared TLS mode-table doc still describes Prefer in Postgres terms**
  (`nc-core/src/tls.rs`). Reword it for every driver. The Postgres crate also lost its unit
  test of the wrapper with a client identity. Restore that test.

## App engine and commands (`src-tauri`)

- `ux` **Confirmations can livelock** (`engine/run.rs`, `engine/sessions.rs`). The Redis
  console, the key browser and Mongo writes share one pending-token slot per connection. Two
  different gated operations waiting at once keep taking each other's token. The user gets out
  by cancelling one. Keep a small map of tokens per purpose, or the last N tokens.
- `safety` **One console line can run after its connection closed**
  (`engine/redis.rs`, `redis_console_run` around `console.prepare()`). The "still in the map"
  check passes, then `close()` stops the console. `prepare()` reopens it on the closed
  connection and runs one gated line under the old config. Check the map (or a `closed` flag on
  the stopper) again after `prepare()`.
- `ux` **No Rust code ever sends `outcome="not_sent"`.** The SQL drivers
  (`nc-driver-mysql/src/session.rs`, `nc-driver-postgres/src/session.rs`) and
  `EditorSession::ensure_alive` (`engine/sessions.rs`) send `connection_lost` without it. The
  UI then says "outcome unknown" for statements that surely never ran (the safe side). Send it
  where the statement never left the client.
- `edge` **An open still in progress can finish under the old safety settings**
  (`commands/connections.rs` `apply_saved`, `commands/session.rs`). The same race exists for a
  profile import that closes changed connections. If the user saves Dev→Prod while that
  connection is still connecting, the open completes as Dev without read-only. After
  `engine.open` inserts, compare the inserted config with the stored one and close on a safety
  mismatch. Or bump a config generation that `open` checks.
- `ux` **Closing for new safety settings drops transactions and consoles with only an
  informational notice** (`connections.form.safety_open_notice`). Say in the notice that open
  transactions are rolled back and that consoles close. Have the backend return whether it
  closed the connection, instead of the UI deriving that from the form
  (`ConnectionForm.tsx`, `safetyChangedWhileOpen`).
- `perf` **`mongo_explain` and `mongo_count` have no query timeout and cannot be cancelled**
  (`engine/mongo.rs`). An `executionStats` explain runs the whole query. Give them the query
  timeout and an op id.
- `docs` **Stale doc: `ConfirmItem.type_name`** (`engine/run.rs`). It still describes only SQL
  drops, not FLUSHALL, and the text flows into `bindings.ts`.
- `safety` **The confirmation token is deterministic** (`engine/run.rs`). The token is single
  use and bound to the payload. Only the same operation pending again matches an old one. Add a
  random nonce per issue as hardening.
- `perf` **Memory and size nits.**
  - `safety_gate` copies every SQL statement (big scripts are held twice).
  - Results owned by a connection are not released on the concurrent-open replace path
    (`engine/sessions.rs`).
  - Full loads are capped by raw bytes, not serialized size (`fetch_cell`,
    `KV_FULL_VALUE_MAX`): 64 MiB raw can become ~85 MiB of base64 in one IPC reply.
  - Mongo page building is CPU-heavy on async workers.
- `edge` **Mongo engine nits** (`engine/mongo.rs`).
  - A cancel during the synchronous parse window is lost (a second cancel works). Add a
    pending-cancel token.
  - The view check (`listCollections`) is unbounded and lists the whole database per page.
  - CSV `relaxed()` does not recurse into an all-`$`-key sub-document that is not a wrapper.
- `edge` **Console stop and reopen nits** (`engine/redis.rs`, `engine/sessions.rs`). Stop does
  not abort a hanging reopen (bounded by the connect timeout). A console can keep a replaced
  `OpenConnection` on the concurrent-open path.
- `edge` **Deleting a connection while it is opening can leave it live under the deleted id**
  (`commands/connections.rs`). The same race exists for a manual close. It is closed at the next
  profile switch.
- `edge` **Bad base64 in a `KvBytes` argument fails in Tauri argument parsing**
  (`commands/redis.rs`). The UI gets a plain string, not `{ code, params, detail }`. Only a UI
  bug can send bad base64. Take the field as a string and decode it in the command.

## UI: Redis (`ui/src/features/redis`)

- `ux` **"New key" ignores `ready`** (`KeyBrowser.tsx`). On a cluster it can send db ≠ 0
  before the overview loads, and the backend refuses with `config.redis_cluster_single_db`.
  Disable it like Scan.
- `perf` **`bytesId` throws once per non-UTF-8 key** (`bytes.ts`, fatal `TextDecoder`).
  That is ~200k exceptions per tree rebuild on a binary keyspace. Check validity without
  throwing.
- `ux` **Small key browser issues.**
  - Focus may fall to `body` after cancelling a confirmation over Rename.
  - A page still in flight can bring back a deleted key (it then shows "no longer exists").
  - Some invisible characters (Zs, combining marks, variation selectors, private use) still
    look plain; ZWJ/ZWNJ keys are shown escaped, which is noisy.
  - There is no test of the folder aria-label.
- `ux` **Viewer nits.**
  - The HexView height clamps past ~26 MiB.
  - The stream id form `ms-*` works on Redis 7 only.
  - Consumer group names are shown raw.
  - A refetch silently replaces the draft.
  - `loadFull` has no pending state.
  - Reload value skips `keyInfo`.
  - The JSON view says "invalid JSON" for a value whose head is gated.
  - `ItemText` computes `needsEscape` on every render.
- `ux` **Console nits** (`Console.tsx`).
  - A secret line stays raw in the echo and in recall for the session (never persisted;
    history redacts).
  - Stop just after a reply, or while opening, can leave the prompt stale until the next reply.
  - Notices count toward `MAX_ENTRIES`.
  - `connection_lost` and `run.timeout` add no notice to the transcript.
  - There is no StrictMode test.
- `wording` **The `redis.command_refused` hint fits only `KEYS`** ("Use the key browser to
  find keys" is also shown for MONITOR, AUTH and the like). Give each command its own hint.

## UI: MongoDB (`ui/src/features/mongo`)

- `ux` **JSON tree document nodes are keyed by `row.id`** (`JsonTree.tsx`). Ids repeat in
  `$unwind` or aggregate output. That causes React key collisions, and open state mixes between
  documents. Key by index plus id.
- `ux` **A limit of 0 gives an empty result without a hint.** mongosh reads `limit(0)` as "no
  limit". Add a QueryBar note, or refuse 0.
- `ux` **Cell inputs accept values that change silently.** A Double cell accepts `1e400` →
  Infinity and `1e-400` → 0. On V8/WebView2 a Date cell accepts `2024-02-30` → 03-01. Both show
  in the review preview before saving. Refuse them at input.
- `ux` **Query tab nits** (`MongoQueryTab.tsx`, 554 lines; split out `useEditorRuns`).
  - After a picker change, the shown result is not labelled with its collection (Insert goes to
    that result's collection, and the preview names it).
  - Reloading after a write adds a duplicate history entry.
  - A reload at an offset flashes page 0.
  - Run is enabled but does nothing while a page is being read.
  - Cancel does nothing while the confirm dialog is open.
  - A late explain shows the old namespace's plan without naming it.
  - `isView` is wrong while the collection list is loading or has failed.
  - The "read-only `$merge`" test uses a writable Dev connection.
- `ux` **Writes from disconnected dialogs** (`DocGrid.tsx`, `DocumentDialog.tsx:220`,
  `IndexManager.tsx:207`). Grid-cell edit dialogs sit outside the disabled fieldset and send
  without a usable check. `onRun` is captured before the JSON-check await. The backend refuses
  with `connection_not_open`, and the error is shown. Disable them while the connection is
  closed.
- `ux` **After a reopen, a Mongo page shows `run.result_not_found` until Run is pressed.**
  Re-run automatically, or show an empty state with Run.
- `wording` **A few vi labels stay English** (`mongo.editor.find/aggregate/collection/database`,
  `mongo.json.document` "Document {{n}}", `mongo.result.range`, `redis.server.*`). This follows
  the Phase 1 habit of keeping technical terms, but "Document", "Database" and "Collection" have
  ordinary Vietnamese forms.

## UI shell (`ui/src/app`, `ui/src/features/*`)

- `ux` **"Reload app view" after a crash discards recent work** (`ErrorBoundary.tsx`,
  `features/sql-editor/useAutosaveTabs.ts`). The remount cancels the pending save and restores
  the saved tabs. That loses the last ≤3 s of edits and closes Redis, table and DDL tabs. While
  the fallback is shown, the close and exit flush listeners are unmounted. Skip the restore when
  the profile is unchanged (or flush first), and keep the flush listeners outside the boundary.
- `safety` **The boundary logs `error.message` unfiltered** (`ErrorBoundary.tsx`). It goes to
  the devtools console only, never to a file. Run it through the same redaction.
- `ux` **Tab drag has no pointer capture and no keyboard alternative** (`useTabDrag.ts`).
  Releasing the button outside the window leaves the drag armed. Call `setPointerCapture` on
  pointerdown, and add ⌘⇧←/→ to reorder.
- `ux` **Grid find hides pending edits** (`features/grid/ResultGrid.tsx`). A match's
  background replaces the edited yellow. Blend the colours, or draw the match as a border.
- `ux` **Grid find shows a stale error while a new search is pending** (`useGridFind.ts`).
  It also scans again on every new page. The float formatter in the Rust `find_in_results` is
  ~9× slower than it could be.
- `ux` **Gated dialogs can outlive their context** (`features/safety/useGatedCall.ts`). The
  queue survives a profile switch, and when `GatedCallHost` unmounts, pending promises never
  settle. Answer every queued confirm with `false` on a profile change and on unmount.
- `perf` **The explorer filter calls `list_databases` on Redis and Mongo connections**
  (`features/explorer/search.ts`, `loadForSearch`). The call is sure to fail and is swallowed.
  Skip non-SQL paradigms.
- `ux` **A dropped transaction gets no message** (`features/sql-editor/SqlEditorTab.tsx`).
  When the tunnel goes down, the session is released and the badge silently flips to
  Autocommit. Show "the open transaction was lost".
- `edge` **Autosave deletes tab rows it cannot read** (`features/sql-editor/autosave.ts`,
  `fromEditorTabs`). Garbled rows and tab kinds from a newer build (after a downgrade) are lost
  at the next save. Keep unknown rows.
- `wording` **The read-only message still says "statement"**
  (`errors.safety.read_only_blocked`). It is shown for Redis and Mongo operations too.
- `ux` **Connection form gaps** (`ConnectionForm`, `RedisOptions`, `MongoOptions`).
  - The Redis key separator accepts empty or >8 characters.
  - A whitespace-only `authSource`/`replicaSet` can be saved.
  - Turning SSH off leaves `directConnection=true`, so saving an SRV or multi-host URI fails
    with `invalid_option`.
  - There is no hint for Mongo + SSH + SRV/multi-host, or for Redis Cluster + URI `/N`.
  - Errors are not linked through `aria-describedby`.
  - The rename notice compares the saved name, not the opened one.
  The driver refuses the invalid cases on save. Validate them in the form.
- `ux` **Disconnected-state nits.** View-only toggles (Text/JSON/Hex of a loaded value) are
  disabled too. While the list loads, the bar reads `“” is not open` (`ConnectionClosed.tsx`).
  `fieldset disabled` does not cover canvas grid interactions or CodeMirror, so a read
  started while disconnected fails with its error shown.
- `ux` **Small leftovers from earlier tasks.** A duplicate `copy` key, the Indexes count after
  expanding, icons and locale details.

## CI, E2E and docs

- `docs` **README results table says Redis Cluster ran on macOS** (`README.md:220`). The
  cluster fixture is `#[cfg(target_os = "linux")]`. Change it to say Linux only.
- `docs` **`NC_E2E_MONGO_URI` must be a single-host `mongodb://` URI.** This is not documented
  in `ui/e2e/env.ts` or the README.
- `test` **The CI Mongo ping loop gives up silently after 60 s** (`.github/workflows/ci.yml`,
  the "Create the E2E Mongo collection" step). The next mongosh call then fails with a less
  clear error. Add `|| { echo "mongod not up" >&2; exit 1; }` after the loop.
- `test` **The real Tauri binary cannot be smoke-run by an agent or CI without touching the
  OS keychain.** `probe_os_vault()` runs at startup (`src-tauri/src/state.rs:36`,
  `nc-secrets/src/os_vault.rs:60`), and no switch turns it off. Add an env switch (for example
  `NC_DISABLE_OS_VAULT=1`) so a passphrase-only profile can start the real app.

## Tests and flakes

- `test` **Mongo integration `PortNotExposed` fixture flake** (`nc-testkit`). It failed 1 of 33
  in the last full run. Retry the port lookup, or wait for the port to be published.
- `test` **`nc-testkit` `host_port` flakes when Docker publishes ports slowly**
  (`redis_overview_on_6_2`). Two Redis tests passed only on a rerun after a Docker Desktop
  port-mapping error. Add a bounded retry in `host_port`.
- `test` **`HostKeyDialog` UI test flake** (known, unrelated to Phase 2 code).
- `test` **`userEvent` does not reach Radix sub-tab triggers or the console input in
  `ui/src/app/disconnect.test.tsx`.** `fireEvent` is used there instead, and the cause is
  unknown.
- `test` **Coverage gaps worth closing.**
  - A FLUSHALL name test that can detect removal of the name replacement.
  - A console A token used on console B, and a token replayed before a reopen.
  - A token presented while the gate is Allow or Blocked, a second `NeedsConfirmation`
    replacing the first, and a token for connection A used on connection B.
  - A Mongo 16 MiB document and a Mongo 5.0 write test.
  - `$lookup` with `pipeline: null`.
  - A guarded replace with nested `$` keys, regex, code and decimal.
  - Mongo SSH off, an empty Redis separator, and a kind switch away from a unix socket in the
    connection form.
- `test` **FakeKv `XADD` with a rejected id leaves an empty stream key**
  (`nc-testkit/src/fake_kv.rs`). That file is ~1.3k lines; split the console part out.
- `test` **The fake's `list_indexes` on a missing collection returns `[_id_]`, but a real
  server returns `[]`** (`nc-testkit`).
