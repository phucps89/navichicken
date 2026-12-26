# Navichicken Phase 3a (SQL structure management) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let a developer/DBA change the **structure** of MySQL and PostgreSQL databases from the app, including tables that hold data on Prod, without hand-writing `ALTER TABLE`, without silently locking a table and without losing data: a table designer (columns, PK, indexes, FKs, checks, table options) with a labelled DDL preview, view/routine/trigger editors with templates, database/schema dialogs, and drop/rename table from the explorer.

**Architecture:** Drivers read a table into the normalized `SchemaModel` (`nc-core`, spec §7.3) whose elements carry stable ids; the UI edits a copy; the new crate `nc-diff` compares original ↔ draft into an ordered `SchemaDiff` (renames by id, safe order) and rebases drafts after a reload; each SQL dialect renders the diff into `DdlStatement`s labelled `Impact` + `DataLoss` for its server version; the app engine checks the fingerprint, applies the lock policy, runs the statements through the Phase 2 safety gate (`gated`) and executes them (MySQL one by one, stop on first error; PostgreSQL in transactions with `lock_timeout`). `nc-diff`, `load_model` and `render_changes` are the shared foundation Phase 4 (compare) and Phase 5 (clone) reuse.

**Tech Stack:** Phase 1/2 stack unchanged. New crate `nc-diff` (depends on `nc-core` only). `sha2` 0.10 added to `nc-core` (fingerprints). `insta` as dev-dependency of both SQL drivers (DDL snapshots). No new frontend dependency.

**Spec:** `docs/superpowers/specs/2026-12-15-navichicken-phase-3a-design.md` (cited "design §N"; it is the scope and every decision in it is binding), with the main spec `docs/superpowers/specs/2026-12-12-navichicken-design.md` (cited "spec §N"; read §5–§7, §10, §13, §16 and the version list in §6.3). The Phase 2 plan `docs/superpowers/plans/2026-12-13-navichicken-phase-2.md` shows the conventions this plan assumes (three-place command registration, bindings regeneration, `gated`, autosave).

**Pre-flight amendments** (scan `.superpowers/sdd/2026-12-15-navichicken-phase-3a/preflight.md`, rulings in `progress.md`; each ruling is written into the task it binds and tagged `(Fnn)`): F01 → T13, T14, T21 · F02 → T22 · F03 → T9 (usage notes in T10, T11, T14) · F04 → T10 · F05 → T2, T10 · F06 → T7, T8, T9, T10 · F07 → Global Constraints, T5, T6 · F08 → T14 · F09 → T5, T10 · F10 → T1, T5, T6, T8, T9, T10, T11, T12, T13, T14 · F11 → T4 · F12 → T1 · F13 → T10 · F14 → T4, T6, T8, T9, T11, T12, T13, T14, T21 (Files) · F15 → T22 · F16 → T1, T9 · F17 → T14, T21 · F18 → T5, T6 · F19 → T19 · F20 → T19 · F21 → T1, T5, T9, T12 · F22 → T10 · F23 → T11, T14 · F24 → T8, T21 · F25 → T13, T14, T21 · F26 → T16 · F27 → T12 · F28 → T10 · F29 → T9, T11. Files a ruling adds to a task's Files list are in scope for that task; reviewers do not flag them as Extra (F14).

## Global Constraints

- Platforms: macOS, Windows, Linux; CI build + unit test + lint on all three (spec §17).
- Servers (spec §6.3): MySQL 5.7 / 8.0 / 8.4, MariaDB 10.6+ best-effort (same syntax when the server supports it, unit tests only), PostgreSQL 12–17. Integration tests (design §9): MySQL **5.7 + 8.0**, PostgreSQL **12 + 16**.
- Protection level B (design §4): every DDL statement in a preview carries an `Impact` (`Instant` / `InPlace` / `Rewrite` / `Locking`), a separate `data_loss` flag and an en/vi explanation.
- MySQL: every `ALTER TABLE` in `LockMode::Safe` carries `ALGORITHM=INSTANT` when the operation supports INSTANT on that server version, else `ALGORITHM=INPLACE, LOCK=NONE`: the clause is chosen by the driver's per-operation server-support prediction, **not** derived from the `Impact` label (MySQL 5.7 never `INSTANT`; F07); the apply session runs `SET SESSION lock_wait_timeout = 5` and then removes `NO_BACKSLASH_ESCAPES` from its `sql_mode`, keeping the other modes (`SET SESSION sql_mode = TRIM(…)`, Task 5). A refused clause gives `ddl.algorithm_unsupported` and the "Run again with lock" choice, which renders **without** `ALGORITHM`/`LOCK` and goes through the safety gate as a new DDL. Adding an FK to a MySQL table with rows always takes the lock path (`ALGORITHM=COPY`, needs the opt-in). The app never sets `foreign_key_checks`.
- PostgreSQL: the apply session runs `SET lock_timeout = '5s'` and `SET statement_timeout` from the connection's query timeout (`'<n>s'`, or `0` when none); a lock wait past it gives `ddl.table_busy`. New indexes on a table with rows use `CREATE [UNIQUE] INDEX CONCURRENTLY` outside the transaction. **(Task 9 ruling)** A statement whose lock blocks no reader or writer (`CREATE` / `DROP INDEX CONCURRENTLY`, `VALIDATE CONSTRAINT`: `DdlStatement::no_lock_timeout`) runs with `SET lock_timeout = 0` for that statement only, restored afterwards, bounded by the query timeout. Statements labelled `Rewrite` or `Locking` are **blocked in every environment** (`ddl.lock_required`) until the user picks "Run with lock".
- Lock timeout: default **5 s**, one profile setting `ddl.lock_timeout_secs` for both engines, range 1–600.
- Transactions: PostgreSQL statements without `CONCURRENTLY`/`VALIDATE` run in one transaction (rollback on error); MySQL runs statements one by one, stops at the first error, reports which ran, and the UI reloads, merges the draft and previews again from scratch (executed statements are gone from the list).
- Safety gate (spec §10, Phase 2 `gated`): every DDL on Prod confirms; every `DROP` confirms in every environment and on Prod `DROP TABLE` / `DROP DATABASE` / `DROP SCHEMA` need the name typed back; a `data_loss` statement confirms in **every** environment with a red warning; a read-only connection blocks all DDL.
- Anti-goals (design §2) are hard rules: nothing runs that the preview did not show (apply re-renders and must hash to the previewed statements, `ddl.preview_stale`); a rename is never drop + create; the fingerprint check refuses to overwrite a concurrent server change (`ddl.fingerprint_mismatch`); drafts are autosaved (3 s, `profile.db`) and survive restart; attributes the designer does not model are preserved or the change is refused (`ddl.unsupported_attribute`).
- Fingerprint = SHA-256 of the normalized table model without ids, current `AUTO_INCREMENT` value and row-presence flag.
- The designer edits only the open table. Changing a column or key that another table's FK references (type change, drop, PK change) is refused with the referencing tables listed (`ddl.referenced_by_other_table`).
- PostgreSQL has no column reordering: ↑/↓ exist for MySQL only (`AFTER` / `FIRST`); for PostgreSQL the UI shows why.
- Every new IPC command is registered in `src-tauri/src/bindings.rs`, `src-tauri/build.rs` (`COMMANDS`) and `src-tauri/capabilities/default.json`; `ui/src/ipc/bindings.ts` is regenerated with `cargo test -p nc-app -- --ignored export_bindings` in the same commit, with the minimal UI fix so `pnpm -C ui typecheck` passes.
- IPC errors are `{ code, params, detail }`; every new code lives in `nc_core::codes` with a doc comment naming its `params`, and `errors.<code>` exists in `ui/src/i18n/en.json` and `vi.json` (`src-tauri/tests/error_codes_translated.rs`). Every `explain_key` is a constant in `nc_core::ddl::explain` translated as `ddl.explain.<key>` (`src-tauri/tests/explain_keys_translated.rs`).
- i18n `en` + `vi` with the same key set (`pnpm -C ui check-i18n`); no hard-coded display strings in JSX.
- UI gate before every UI commit: `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run`.
- Integration tests: behind `--features integration` (Docker), run with `-- --test-threads=1`; images: stock `mysql:5.7`, `mysql:8.0`, `postgres:12`, `postgres:16` (no new test image; see Task 4 note on disk).
- `nc-diff` depends only on `nc-core` (spec §5); `nc-core` and `nc-diff` ≥ **80%** line coverage; `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --check`, `tsc --noEmit`, ESLint clean.
- Drivers never log SQL text or model contents.

## Review Focus

1. **Identifiers that need quoting** (`order`, `tên khách`, a name with a backtick, a double quote, a dot or trailing space, PG mixed case `"OrderItems"`) in every rendered statement, in the object-header parser and in drop/rename: quoted with the dialect's `quote_ident`, never spliced raw. Tests: Task 5 `render_quotes_weird_identifiers_mysql`, Task 8 `render_quotes_weird_identifiers_pg`, Task 12 `header_parses_quoted_and_qualified_names`.
2. **Defaults that round-trip** (`'it''s'`, `'C:\path'`, `''`, `CURRENT_TIMESTAMP(3)`, MySQL 8.0.13 expression default `(uuid())`, MariaDB quoted `'x'` / `current_timestamp()`, PG `'x'::text`, `nextval('t_id_seq'::regclass)`): load → no false diff; render → server stores the same → reload equal. Tests: Task 4 `normalize_defaults_across_versions`, Task 7 `pg_normalize_defaults_strip_casts`, Task 5 `render_default_literals_escape`, Task 10 `design_defaults_roundtrip_without_false_diff` (integration).
3. **Attributes the designer does not model** (column collation, `ON UPDATE CURRENT_TIMESTAMP`, generated column, invisible column, SRID, partitioned table, PG partial or expression index): an unrelated change never touches them; a change that must re-emit a column definition keeps them or is refused with `ddl.unsupported_attribute`. Tests: Task 5 `modify_column_keeps_collation_on_update_and_comment`, `redefinition_with_unsupported_attribute_is_refused`, Task 10 `unrelated_change_preserves_generated_and_partition` (integration).
4. **A failed `CREATE INDEX CONCURRENTLY` and mixed PG segments** (unique index on duplicate data; a transactional FK after a concurrent index): no `INVALID` index is left behind, statements run in diff order across transaction segments, and the report says what ran. Tests: Task 9 `segments_split_around_non_transactional`, Task 8 `concurrent_index_carries_cleanup`, Task 10 `pg_failed_concurrent_index_leaves_no_invalid_index` (integration).
5. **A restored draft whose table changed or vanished while the app was closed**: on reopen the tab reloads and merges (pending rename stays a rename, conflicts listed); a dropped table shows a notice with "Close" and "Keep as new table", never a crash or a silent empty draft. Tests: Task 3 `merge_when_server_dropped_edited_column_reports_conflict`, Task 19 `restored_design_tab_merges_on_open`, `restored_design_tab_for_dropped_table_shows_notice`.

---

## File Structure

```
navichicken/
├── Cargo.toml                                     # + member crates/nc-diff
├── crates/
│   ├── nc-core/src/
│   │   ├── model.rs        (new)                  # SchemaModel, Table/Column/…, ElementId, SchemaDiff, ValidationIssue,
│   │   │                                          # MergeConflict, ModelScope, table_fingerprint
│   │   ├── ddl.rs          (new)                  # ServerVersion, Impact, DdlStatement, DdlOptions, LockMode, DdlFailure,
│   │   │                                          # DesignCapabilities, ChangeSummary, explain keys; ObjectOp, DatabaseOptions (T11);
│   │   │                                          # ObjectHeader (T12); ObjectEdit, ObjectStep, ObjectPlan (T13)
│   │   ├── driver.rs                              # SchemaIntrospector / SqlDialect hooks (default = db.not_implemented)
│   │   ├── schema.rs                              # ObjectRef.signature (T12)
│   │   ├── sql/classify.rs                        # DangerReason::DataLoss
│   │   └── error.rs                               # Phase 3a codes
│   ├── nc-diff/            (new)                  # diff.rs, order.rs, validate.rs, merge.rs
│   ├── nc-driver-mysql/src/
│   │   ├── model.rs        (new)                  # load_model + normalization
│   │   ├── ddl.rs          (new)                  # render: tables, columns, options; impact; setup; failure mapping
│   │   ├── ddl/keys.rs     (new)                  # render: PK, indexes, FKs, checks; engine validation
│   │   ├── objects.rs      (new)                  # database/drop/rename ops (T11), header (T12), apply plans (T13)
│   │   └── snapshots/                             # insta
│   ├── nc-driver-postgres/src/{model,ddl,objects}.rs (new), introspect.rs (overloads, T12)
│   ├── nc-testkit/src/fake_driver.rs              # with_model / with_rendered (T9)
│   └── nc-profile/src/repo/{settings,tabs}.rs     # ddl.lock_timeout_secs (T9); tab kinds table_design / object_edit (T15)
├── src-tauri/
│   ├── build.rs, capabilities/default.json, src/bindings.rs   # 17 new commands
│   ├── src/commands/ddl.rs  (new)                 # thin Tauri commands
│   ├── src/engine/ddl.rs, ddl/tests.rs (new)      # ddl gate, settings, executor
│   ├── src/engine/table_design.rs, table_design/tests.rs (new)
│   ├── src/engine/objects.rs, objects/tests.rs (new)          # database/schema/table ops, object DDL apply
│   ├── src/engine/run.rs                          # ConfirmItem.ddl, gated_with
│   └── tests/{ddl_integration.rs, explain_keys_translated.rs} (new)
├── ui/src/
│   ├── app/{tabsStore,TabsHost,tabActions,SettingsDialog}.ts(x)
│   ├── features/sql-editor/autosave.ts
│   ├── features/safety/ConfirmDialog.tsx          # data_loss reason, ddl badges
│   ├── features/table-design/ (new)               # designTabState, designModel, typeSuggestions, queries, TableDesignTab,
│   │                                              # ColumnsGrid, IndexesPanel, ForeignKeysPanel, ChecksPanel, OptionsPanel,
│   │                                              # ConvertCharsetDialog, SummaryBar, PreviewPanel, ConflictsPanel
│   ├── features/object-editor/ (new)              # objectEditState, objectTemplates, ObjectEditorTab, queries
│   ├── features/explorer/{ObjectTree.tsx, schemaActions.ts, dialogs/*.tsx}
│   └── i18n/{en,vi}.json
├── ui/e2e/designer.e2e.ts, ui/e2e/helpers.ts, ui/src/test/e2eXpath.ts
└── docs/acceptance/phase-3a.md, README.md, README.vi.md
```

---

## Milestone A: Core model and diff (no database, no UI)

### Task 1: `nc-core` schema model, DDL types, fingerprint, driver hooks, error codes

**Files:**
- Create: `crates/nc-core/src/{model,ddl}.rs`, `src-tauri/tests/explain_keys_translated.rs`
- Modify: `crates/nc-core/src/{lib,driver,error,safety}.rs`, `crates/nc-core/src/sql/classify.rs`, `crates/nc-core/Cargo.toml` (`sha2 = "0.10"`; `[dev-dependencies]` `tokio = { workspace = true, features = ["macros", "rt"] }` for `hooks_default_to_not_implemented`, F12), `ui/src/i18n/{en,vi}.json`, `ui/src/ipc/bindings.ts` (regenerated), `ui/src/features/safety/{ConfirmDialog.tsx,ConfirmDialog.test.tsx}`
- Test: `#[cfg(test)]` modules in `model.rs`, `ddl.rs`, `safety.rs`

**Interfaces:**
- Consumes: `TableRef`, `ServerInfo`, `NcError`, `evaluate`, `DangerReason::confirm_name` (Phase 1).
- Produces (IPC-facing types derive `Serialize`, `Deserialize`, `Clone`, `PartialEq` and `#[cfg_attr(feature = "specta", derive(specta::Type))]`, `rename_all = "snake_case"`):
  - `model.rs`:
    - `ElementId(String)` (`#[serde(transparent)]`), `ElementId::new() -> ElementId` (uuid v4, simple form). Ids are assigned fresh by every `load_model`; they mean something only inside one design session.
    - `SchemaModel { tables: Vec<Table>, views: Vec<View>, routines: Vec<Routine>, triggers: Vec<Trigger>, sequences: Vec<Sequence>, custom_types: Vec<CustomType>, defaults: ModelDefaults }`; `ModelDefaults { charset: Option<String>, collation: Option<String> }` (MySQL database defaults); `ModelScope { database: String, schema: Option<String>, tables: Option<Vec<String>> }` (`None` = every table). `View { id, name: TableRef, definition: String }`, `Routine { id, kind: ObjectKind, name: TableRef, signature: Option<String>, definition: String }`, `Trigger { id, name: String, table: TableRef, definition: String }`, `Sequence { id, name: TableRef, definition: String }`, `CustomType { id, name: TableRef, definition: String }` are declared for Phase 4; 3a's `load_model` fills `tables` and `defaults` only **(plan decision: YAGNI, design §8 says 3a only reads them)**.
    - `Table { id, table: TableRef, columns: Vec<Column>, primary_key: Option<PrimaryKey>, indexes: Vec<Index>, foreign_keys: Vec<ForeignKey>, checks: Vec<Check>, options: TableOptions, referenced_by: Vec<InboundForeignKey>, has_rows: Option<bool>, unsupported: Vec<String> }`.
    - `Column { id, name: String, data_type: String /*normalized*/, nullable: bool, default: Option<ColumnDefault>, auto_increment: bool, identity: Option<IdentityKind>, comment: Option<String>, charset: Option<String>, collation: Option<String>, generated: Option<GeneratedColumn>, on_update: Option<String>, unsupported: Vec<String> }`; `ColumnDefault::{Literal { value: String }, Expression { sql: String }}` (tag `kind`); `IdentityKind::{Always, ByDefault}`; `GeneratedColumn { expression: String, stored: bool }`. `charset`/`collation` are set only when they differ from the table default; `charset`, `collation`, `generated`, `on_update` are read-only in the designer and re-emitted by renderers; `unsupported` names attributes no renderer can reproduce (e.g. `"srid"`, `"invisible"`).
    - `PrimaryKey { id, name: Option<String>, columns: Vec<String>, unsupported: Vec<String> }`; `Index { id, name: String, parts: Vec<IndexPart>, unique: bool, method: Option<String>, is_constraint: bool, predicate: Option<String>, unsupported: Vec<String> }`; `IndexPart { column: Option<String>, expression: Option<String>, length: Option<u32>, descending: bool }`; `ForeignKey { id, name: String, columns: Vec<String>, ref_table: TableRef, ref_columns: Vec<String>, on_delete: FkAction, on_update: FkAction, unsupported: Vec<String> }`; `FkAction::{NoAction, Restrict, Cascade, SetNull, SetDefault}`; `Check { id, name: String, expression: String, unsupported: Vec<String> }`. The three constraint `unsupported` lists are `#[serde(default)]` and name attributes no renderer can reproduce (PG PK `"include"`, `"deferrable"`, `"initially_deferred"`; PG FK `"deferrable"`, `"initially_deferred"`, `"match_full"`, `"match_partial"`; MySQL check `"not_enforced"`, PG check `"no_inherit"`): filled by Tasks 4/7, enforced by Task 3, and part of the fingerprint like every other field **(Task-1-review I1)**; `TableOptions { engine: Option<String>, charset: Option<String>, collation: Option<String>, comment: Option<String>, auto_increment: Option<u64>, tablespace: Option<String>, partition: Option<String> /*read-only*/ }`; `InboundForeignKey { name: String, table: TableRef, columns: Vec<String>, ref_columns: Vec<String> }`.
    - `ColumnPosition::{First, After { column: String }, Last}`; `TableOption::{Engine { engine: String }, DefaultCharset { charset: String, collation: Option<String> }, Comment { comment: Option<String> }, AutoIncrement { value: u64 }, Tablespace { tablespace: String }}`.
    - `TableChange::{AddColumn { column: Column, position: ColumnPosition }, DropColumn { column: Column }, RenameColumn { from: String, column: Column }, AlterColumn { from: Column, to: Column, position: Option<ColumnPosition> }, AddPrimaryKey { key: PrimaryKey }, DropPrimaryKey { key: PrimaryKey }, ReplacePrimaryKey { from: PrimaryKey, to: PrimaryKey }, AddIndex { index: Index }, DropIndex { index: Index }, RenameIndex { from: String, index: Index }, AddForeignKey { fk: ForeignKey }, DropForeignKey { fk: ForeignKey }, AddCheck { check: Check }, DropCheck { check: Check }, SetOption { option: TableOption }, ConvertCharset { charset: String, collation: Option<String>, affected_columns: Vec<String> }}`.
    - `SchemaChange::{CreateTable { table: Table }, DropTable { table: TableRef }, RenameTable { from: TableRef, to: String }, AlterTable { table: TableRef, has_rows: Option<bool>, change: TableChange }}`; `SchemaDiff { changes: Vec<SchemaChange>, tables: Vec<Table> }` (`is_empty()` looks at `changes` only; `tables`, `#[serde(default)]`, is the model as loaded of every existing table the changes alter, from which renderers take the facts that decide how a change runs, Task-5 ruling). One `TableChange` renders to one statement or a fixed pair **(plan decision: per-statement labels and per-statement stop-on-error over merged `ALTER`s)**.
    - `ValidationIssue { element: Option<ElementId>, field: Option<String>, code: String, params: BTreeMap<String, String> }` (`code` is an error code below; `field` ∈ `name`, `data_type`, `default`, `columns`, `ref_columns`, `expression`, `option`).
    - `ElementKind::{Column, PrimaryKey, Index, ForeignKey, Check, Options}`; `ConflictReason::{RemovedOnServer, ChangedOnServer { field: String, draft_value: String }, NameTakenOnServer}`; `MergeConflict { kind: ElementKind, id: ElementId, name: String, reason: ConflictReason }`.
    - `pub fn table_fingerprint(t: &Table) -> String`: SHA-256 hex over the canonical JSON of `t` with every id emptied, `options.auto_increment = None`, `has_rows = None`, and `indexes`, `foreign_keys`, `checks`, `referenced_by` sorted by name (column order kept). Inbound FKs are included **(plan decision: a new FK pointing at this table changes what may be edited)**.
  - `ddl.rs`:
    - `SqlProduct::{MySql, MariaDb, Postgres}`; `ServerVersion { product: SqlProduct, major: u16, minor: u16, patch: u16 }`; `ServerVersion::parse(info: &ServerInfo) -> NcResult<ServerVersion>` (`db.server_error`, `reason = version` when unreadable); `ServerVersion::at_least(&self, major: u16, minor: u16, patch: u16) -> bool`.
    - `Impact::{Instant, InPlace, Rewrite, Locking}` (serde `instant`, `in_place`, `rewrite`, `locking`).
    - `DdlStatement { sql: String, impact: Impact, data_loss: bool, explain_key: String, params: BTreeMap<String, String>, transactional: bool, requires_lock: bool, cleanup_on_failure: Option<String>, changes: Vec<u32> }` with builder `DdlStatement::new(sql, impact, explain_key)` (`transactional = true`, others false) and `.data_loss()`, `.non_transactional()`, `.requires_lock()`, `.param(k, v)`, `.cleanup(sql)`. `requires_lock`: refused unless `LockMode::AllowLocking`; `cleanup_on_failure`: best-effort SQL the executor runs when this statement fails (PG concurrent index) **(plan decision: two fields added to design §8's struct, which leaves the detail to the builder)**. `changes` **(Task 8 fix round 1, `#[serde(default)]`)**: the indices into the rendered `SchemaDiff::changes` of the change(s) the statement carries out (a MySQL group lists every member; a change may give several statements, a Postgres one in and after the transaction); set by both renderers, empty for statements not rendered from a diff. `no_lock_timeout: bool` **(Task 9 ruling, `#[serde(default)]`, builder `.no_lock_timeout()`)**: the statement's lock blocks neither reads nor writes but may wait long for it (PG `CREATE` / `DROP INDEX CONCURRENTLY` and `VALIDATE CONSTRAINT` wait for every older transaction in the database); set by the PG renderer, the executor runs it with `lock_timeout = 0`.
    - `LockMode::{Safe, AllowLocking}` (`Default = Safe`); `DdlOptions { server: ServerVersion, lock_mode: LockMode, lock_timeout_secs: u32, statement_timeout_secs: Option<u32> }`; `pub const DEFAULT_LOCK_TIMEOUT_SECS: u32 = 5`; `pub const LOCK_TIMEOUT_RANGE: RangeInclusive<u32> = 1..=600`.
    - `DdlFailure::{AlgorithmUnsupported, LockTimeout, Other}`.
    - `CharsetChoice { charset: String, collation: Option<String> }`.
    - `DesignCapabilities { reorder_columns: bool, checks: bool, mysql_table_options: bool, tablespace: bool }`, `DesignCapabilities::for_server(v: &ServerVersion) -> Self` (checks: MySQL ≥ 8.0.16, MariaDB, PG; reorder and MySQL options: MySQL/MariaDB; tablespace: PG).
    - `ChangeSummary { statements: u32, rewrite: u32, locking: u32, data_loss: u32, requires_lock: u32 }`, `ChangeSummary::of(s: &[DdlStatement]) -> Self`.
    - `pub mod explain { pub const …: &str }`: one constant per statement kind, added by the tasks that render them.
  - `driver.rs` hooks (defaults keep FakeDriver, Redis and Mongo compiling): `SchemaIntrospector::load_model(&self, scope: &ModelScope) -> NcResult<SchemaModel>` (default `db.not_implemented`, `params.what = "load_model"`); `SqlDialect::normalize_type(&self, data_type: &str, server: &ServerVersion) -> String` (default: trimmed input); `SqlDialect::validate_design(&self, draft: &Table, diff: &SchemaDiff, server: &ServerVersion) -> Vec<ValidationIssue>` (default empty); `SqlDialect::render_changes(&self, diff: &SchemaDiff, opts: &DdlOptions) -> NcResult<Vec<DdlStatement>>` (default `db.not_implemented`); `SqlDialect::ddl_session_setup(&self, opts: &DdlOptions) -> Vec<String>` (default empty); `SqlDialect::ddl_failure(&self, e: &NcError) -> DdlFailure` (default `Other`).
  - `DangerReason::DataLoss { object: String }` (`confirm_name()` → `None`: confirm in every environment, never typed).
  - New codes in `nc_core::codes` (the whole Phase 3a catalog, so later tasks never touch it), each with its params in a doc comment: `ddl.no_changes`; `ddl.validation_failed {count}`; `ddl.name_required {kind}`; `ddl.duplicate_name {kind, name}`; `ddl.no_columns`; `ddl.unknown_column {kind, name, column}`; `ddl.invalid_type {column, data_type}`; `ddl.auto_increment_needs_key {column}`; `ddl.fk_column_count {foreign_key}`; `ddl.fk_type_mismatch {foreign_key, column, ref_column}`; `ddl.referenced_by_other_table {column, tables}`; `ddl.read_only_element {kind, name}`; `ddl.unsupported_attribute {column, attribute}`; `ddl.reorder_unsupported`; `ddl.check_unsupported {version}`; `ddl.table_exists {table}`; `ddl.fingerprint_mismatch {table}`; `ddl.preview_stale`; `ddl.lock_required` (no params: `GatedOutcome::Blocked` carries only a code; the UI lists the `requires_lock` statements from the preview, and the `errors.ddl.lock_required` text has no `{{count}}`, F16); `ddl.algorithm_unsupported {statement}`; `ddl.table_busy {statement, secs}`; `ddl.concurrent_index_failed {index}`; `ddl.object_header_unrecognized`; `ddl.object_kind_mismatch {expected, found}`; `ddl.object_renamed {expected, found}`; `ddl.definer_not_allowed {definer}`; `ddl.probe_failed {object}`; `ddl.recreate_failed {object}`; `settings.invalid_lock_timeout {min, max}`. `kind` params take `column | index | foreign_key | check | primary_key | table`.
  - `explain_keys_translated.rs`: every string constant in `pub mod explain { .. }` of `crates/nc-core/src/ddl.rs` has `ddl.explain.<key>` in both i18n files (same source-reading approach as `error_codes_translated.rs`).
  - UI: regenerate bindings; `confirmReasonText` handles `data_loss` (`safety.confirm.reason.data_loss`, en/vi, red text) ; `ddl.impact.{instant,in_place,rewrite,locking}` and `ddl.data_loss` keys added for later tasks.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn server_version_parses_products() {
      let v = |p: &str, s: &str| ServerVersion::parse(&ServerInfo { product: p.into(), version: s.into() }).unwrap();
      assert_eq!(v("MySQL", "8.0.36"), ServerVersion { product: SqlProduct::MySql, major: 8, minor: 0, patch: 36 });
      assert_eq!(v("MySQL", "5.7.44-log").minor, 7);
      assert_eq!(v("MariaDB", "5.5.5-10.11.6-MariaDB-1:10.11.6+maria~ubu2204").major, 10);
      assert_eq!(v("PostgreSQL", "16.4 (Debian 16.4-1.pgdg120+1)"), ServerVersion { product: SqlProduct::Postgres, major: 16, minor: 4, patch: 0 });
      assert!(v("MySQL", "8.0.12").at_least(8, 0, 12) && !v("MySQL", "8.0.11").at_least(8, 0, 12));
  }
  #[test] fn fingerprint_ignores_ids_auto_increment_and_rows() // same table with new ids, auto_increment Some(1)→Some(900), has_rows Some(true)→None: equal; column type change: different; index order swapped: equal; column order swapped: different
  #[test] fn fingerprint_includes_inbound_foreign_keys()
  #[test] fn fingerprint_includes_constraint_unsupported_attributes() // (Task-1-review I1) PK ["include"], FK ["deferrable"], check ["not_enforced"] each change the fingerprint; FK order still ignored
  #[test] fn constraint_unsupported_defaults_to_empty()               // (Task-1-review I1) JSON without the field deserializes to []
  #[test] fn change_summary_counts() // [Instant, Rewrite+data_loss, Locking+requires_lock] → {statements:3, rewrite:1, locking:1, data_loss:1, requires_lock:1}
  #[test] fn design_capabilities_by_version() // MySQL 5.7.44 checks=false reorder=true; 8.0.16 checks=true; PG 12 reorder=false tablespace=true
  #[test] fn impact_and_column_default_serde() // Impact::InPlace → "in_place"; ColumnDefault::Literal{value:"a"} → {"kind":"literal","value":"a"}
  #[test] fn data_loss_confirms_everywhere_and_blocks_read_only() {
      let k = StatementKind::Dangerous(DangerReason::DataLoss { object: "shop.orders".into() });
      for env in [Dev, Staging, Prod, Other] { assert!(matches!(evaluate(&k, env, false), SafetyDecision::Confirm { .. })); }
      assert!(matches!(evaluate(&k, Prod, true), SafetyDecision::Block { .. }));
  }
  #[tokio::test] async fn hooks_default_to_not_implemented() // minimal test introspector/dialect in driver.rs tests (like `NoWarnings`): load_model → "db.not_implemented"; render_changes → same; ddl_failure → Other
  ```
  UI (vitest): `confirmReasonText_covers_data_loss` in `ConfirmDialog.test.tsx`.
- [ ] **Step 2:** Run `cargo test -p nc-core`. Expected: FAIL (types missing).
- [ ] **Step 3:** Implement the types, hooks, codes (with en/vi `errors.*` text) and `DataLoss`; write `explain_keys_translated.rs` (at Task 1 it asserts that the `pub mod explain { .. }` block exists and that every key in it is translated; the key set is empty until Task 5, which adds the non-empty assertion: accepted, F21). Regenerate bindings; update `confirmReasonText`.
- [ ] **Step 4:** Run `cargo test -p nc-core -p nc-app && pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (the full UI gate, because this task stages `ui/`, F10). Expected: PASS (`error_codes_translated` included).
- [ ] **Step 5:** Commit: `git add crates/nc-core src-tauri/tests ui/src Cargo.lock && git commit -m "feat(core): schema model, ddl statement types and phase 3a error codes"`

### Task 2: `nc-diff`: table diff with stable ids and safe ordering

**Files:**
- Create: `crates/nc-diff/{Cargo.toml,src/lib.rs,src/diff.rs,src/order.rs}`
- Modify: `Cargo.toml` (workspace member)
- Test: `#[cfg(test)]` modules in `diff.rs`, `order.rs`

**Interfaces:**
- Consumes: Task 1 `Table`, `SchemaDiff`, `SchemaChange`, `TableChange`, `ColumnPosition`, `TableOption`, `CharsetChoice`.
- Produces:
  - `pub fn diff_table(original: Option<&Table>, draft: &Table, convert: Option<&CharsetChoice>) -> SchemaDiff`, ordered by `order_changes`. `original = None`: `CreateTable` (columns, PK, checks; no secondary indexes, no FKs) followed by one `AddIndex` per index and one `AddForeignKey` per FK; the new table's `has_rows` is `Some(false)`. `SchemaDiff.tables` is `[original]` when the original is altered, else empty.
  - Matching is by `ElementId` only: same id + other name → `RenameColumn` / `RenameIndex` (never drop + add); an id only in `original` → drop; only in `draft` → add. Columns, PK, index parts, FK columns and the CHECK list are compared after mapping original column names through the rename map, so renaming a column does not change its index, FK or PK. A changed index, FK or check (same id) → drop + add (index renamed and changed → `DropIndex` old + `AddIndex` new). PK: both present and different → `ReplacePrimaryKey`. Column order: a column whose predecessor changed gets `position` (`First` / `After`) in its `AlterColumn` (an otherwise unchanged column gets an `AlterColumn` with `from == to` except position). Options: one `SetOption` per changed option; `auto_increment` only when the draft value differs from the original. `convert` → `ConvertCharset` with `affected_columns` = columns whose `collation` is set.
  - `pub fn order_changes(changes: Vec<SchemaChange>) -> Vec<SchemaChange>` (stable within a phase): 1 `DropForeignKey` → 2 `DropCheck`, `DropIndex`, `DropPrimaryKey` → 3 `DropColumn` → 4 `RenameColumn`, `RenameIndex` → 5 `AlterColumn`, `SetOption`, `ConvertCharset` → 6 `AddColumn` (draft order) → 7 `ReplacePrimaryKey`, `AddPrimaryKey`, `AddIndex`, `AddCheck` → 8 `AddForeignKey`. `CreateTable` first, `RenameTable` / `DropTable` alone. Reused by Phase 4.
    - Foreign key backing (Task 6): when the draft replaces every index or primary key that backs a foreign key it keeps, the drops and the add of the next backing key share a change group; when that touches the primary key, the group holds the whole key change, including the `DropColumn`s of columns the old key loses (MySQL applies one statement at once). Because the group sits at its last member, it also takes every change of the table that could not run before it (Task-6 re-review 2, N3): when it touches the primary key, an `AlterColumn` of a column of the old or new key (not an `AUTO_INCREMENT` toggle, unless it turns it off and makes the column nullable); an `AddColumn` / `RenameColumn` / `AddIndex` / `RenameIndex` into a name a member frees; the `AddColumn` of an `AUTO_INCREMENT` column a member key starts with (before positions are set); an `AlterColumn` of a column a member renames and an `AddIndex` on a column a member adds or renames to. Any other rename of a key column runs before the group, in a statement of its own: InnoDB refuses to rename a foreign key's column in the statement that drops its index (1553, Task-6 fix round 4). A pulled `AlterColumn` that also moves the column leaves the move in place (as `from == to`); positions outside the group that name a column the group adds or renames to are rewritten so the final order holds.
    - Released key column (Task-6 fix round 4; Task 2 used to order it before the key, giving 1171): an `AlterColumn` that makes nullable a column the old primary key holds and the new one does not shares a group with the `ReplacePrimaryKey`, its move split off as above; an `AUTO_INCREMENT` toggle joins when it turns it off, and `order_changes` leaves a toggle already in a group where it is.
    - A group is one statement. Its members are listed each as the earlier ones leave the table, so a column may have several (a rename and then its new definition, renames through a temporary name); a MySQL renderer writes one clause per column and index (Task 6). Drafts that touch no such backing and release no key column keep the rules below unchanged.
    - `auto_increment` exceptions (MySQL error 1075: an `AUTO_INCREMENT` column must always be the first part of a key; F05): an `AlterColumn` whose `to.auto_increment` is true and `from.auto_increment` false is placed immediately **after** the `AddPrimaryKey` / `ReplacePrimaryKey` / `AddIndex` whose first part is that column (when the diff has one); an `AlterColumn` whose `from.auto_increment` is true and `to.auto_increment` false is placed immediately **before** the `DropPrimaryKey` / `ReplacePrimaryKey` / `DropIndex` whose first part was that column. All other changes keep the phase order.
  - `crates/nc-diff/Cargo.toml`: deps `nc-core` only (+ `uuid` dev for test ids); feature `specta = ["nc-core/specta"]`.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn rename_is_rename_not_drop_add() {
      let (orig, mut draft) = orders(); // id, customer_id int, note
      draft.columns[1].name = "customer".into();
      assert_eq!(kinds(&diff_table(Some(&orig), &draft, None)), ["RenameColumn"]);
  }
  #[test] fn rename_keeps_index_fk_and_pk_unchanged()     // index (customer_id) + FK on customer_id; rename → exactly one change
  #[test] fn drop_and_add_with_same_name_are_two_changes()  // delete column "note" (id A), add new "note" (id B) → DropColumn then AddColumn
  #[test] fn changed_index_is_drop_then_add()
  #[test] fn pk_change_is_replace()
  #[test] fn reorder_sets_position_after_and_first()       // move note before customer_id → AlterColumn{position: After{column:"id"}}
  #[test] fn new_table_creates_then_indexes_then_fks()     // kinds == ["CreateTable","AddIndex","AddForeignKey"]; CreateTable.table.foreign_keys empty
  #[test] fn auto_increment_only_when_draft_changed()
  #[test] fn convert_lists_columns_with_own_collation()    // affected_columns == ["name"]
  #[test] fn order_puts_fk_drops_first_and_fk_adds_last()  // shuffled input of every kind → phase order 1..8
  #[test] fn identical_tables_have_empty_diff()
  #[test] fn order_auto_increment_on_after_its_new_key()   // no PK; draft makes id auto_increment + PK(id) → kinds == ["AddPrimaryKey","AlterColumn"] (F05)
  #[test] fn order_auto_increment_off_before_its_key_drop() // PK(id) auto_increment; draft drops PK and auto_increment → kinds == ["AlterColumn","DropPrimaryKey"] (F05)
  ```
- [ ] **Step 2:** Run `cargo test -p nc-diff`. Expected: FAIL (crate empty).
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-diff`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add Cargo.toml Cargo.lock crates/nc-diff && git commit -m "feat(diff): table diff with stable ids and safe change order"`

### Task 3: `nc-diff`: generic validation and draft merge

**Files:**
- Create: `crates/nc-diff/src/{validate,merge}.rs`
- Modify: `crates/nc-diff/src/lib.rs`, `.github/workflows/ci.yml` (coverage step: `cargo llvm-cov -p nc-core -p nc-secrets -p nc-profile -p nc-diff --fail-under-lines 80`)

**Interfaces:**
- Consumes: Task 1 model types and codes; Task 2 `diff_table`.
- Produces:
  - `pub fn validate_table(draft: &Table, original: Option<&Table>, referenced: &[Table], flavor: SqlFlavor) -> Vec<ValidationIssue>`, engine-neutral rules (names compared case-insensitively for `SqlFlavor::MySql`, exactly for Postgres): empty table/column/index/FK/check name → `ddl.name_required`; no columns → `ddl.no_columns`; duplicate names per kind → `ddl.duplicate_name`; PK/index/FK column not in the draft → `ddl.unknown_column`; an `auto_increment` column that is not the first part of the PK or of an index → `ddl.auto_increment_needs_key`; FK column count ≠ referenced count → `ddl.fk_column_count`; FK column `data_type` ≠ referenced column's (from `referenced`, or the draft itself for a self-reference) → `ddl.fk_type_mismatch`; a column listed in `original.referenced_by` that the draft drops or retypes, or a PK/unique index such an FK relies on that the draft drops or changes → `ddl.referenced_by_other_table` with `tables` = comma-joined qualified names; a change to a generated column, an index with `predicate` or `unsupported`, or `options.partition` → `ddl.read_only_element`. A primary key, foreign key or check whose `original` element has a non-empty `unsupported` list and whose draft element (same id) differs from it in any field (a rename included: an FK or check rename is drop + add, a PK change is `ReplacePrimaryKey`, so every such change recreates the constraint without the attribute) → `ddl.read_only_element { kind: "primary_key" | "foreign_key" | "check", name }` with `element = Some(id)` (`name` = the PK's name, or `PRIMARY KEY` when unnamed); keeping it unchanged or dropping it is allowed **(Task-1-review I1)**. Renaming a referenced column is allowed (both servers update the FK).
  - `pub struct MergeOutcome { pub original: Table, pub draft: Table, pub conflicts: Vec<MergeConflict> }`; `pub fn merge_draft(original: &Table, draft: &Table, fresh: &Table, applied: Option<&[SchemaChange]>) -> MergeOutcome` (design §5). `applied` **(Task-3-rereview N1)** is the record of what ran: the `SchemaChange`s of a diff of this draft whose statements succeeded, in the order they ran (`Some(&[])` = nothing ran, `None` = unknown, e.g. a draft autosaved before the record existed). With a record, `original` is first replayed with those changes (`rebase`: adds, drops, renames — a column rename also renames the keys' columns —, alters and moves, keys, options), and everything below runs against that replayed table, so a change recorded as run is never offered again, for every element kind (a rename that ran, even one step of a `__nc_tmp_<n>` cycle; the drop of a changed index / FK / check whose add failed; …). Without a record, a pending cycle of renames (a swap) among columns, indexes, FKs or checks whose server definitions are identical and which the draft only renames stays pending with a new `ConflictReason::SwapMayHaveRun` on each member (columns too: positions cannot prove a swap has not run — a draft that also reorders the columns, or a colleague who moves them back, leaves the original layout; a swap the positions show as run is adopted and no longer pending; **Task-3-rereview-2 I1**) (the server looks the same whether it ran or not; the user keeps or drops it, Task 19). Per element kind,
    1. give each `fresh` element an id **(Task-3-review C1/I1)**: first the whole table — if `fresh` is structurally identical to the draft (ignoring ids, the `AUTO_INCREMENT` value and `has_rows`) and not to the original, the draft fully ran: `fresh` under the draft's ids is both `original` and `draft` of the outcome, nothing pending, no conflicts; if it is identical to the original, nothing ran (the original's ids, the draft replayed unchanged). Per kind likewise (same elements as the original → its ids; as the draft → the draft's; columns must also be in the same order). Otherwise per element, each id used once: (a) a `fresh` element equal to the `original` element of the same name keeps the original's id (its pending change has not run, so a pending swap or rename survives a reopen) — for a column only when it is also in that column's place, its rank among the columns both sides know by name (a rename never moves a column), so a column swap that ran before a later statement failed is not offered again **(Task-3-rereview N1)**; (b) else the id of a draft element with the same name **and** definition (the change ran); (c) else the id of a draft element of the same name that renames an original element, only when every field of the `fresh` element equals the original's or the draft's value (the rename ran, a later edit did not — MySQL partial apply); once a column has the draft's new `data_type`, different from the original's, its charset and collation may differ from both, when the draft left them alone (a type without a charset drops them; **Task-5-rereview**). Only without an applied log (with one, the renames that ran are known), and only when the original's old name was given up: it is gone from the server, names an element already known to be another one, or is taken by a draft rename that gave up its own name in turn (chains, swaps). Otherwise it is not adopted and the draft element gets `RemovedOnServer` as below; (d) else the id of the `original` element with the same name; (e) else a new id (added on the server). The primary key matches whatever its name;
    2. `MergeOutcome.original` = `fresh` with those ids; `MergeOutcome.draft` = that table with the draft's intent replayed: field-level three-way per element (field equal in original and fresh → draft's value; equal in fresh and draft → keep; all three differ → fresh's value and `ChangedOnServer { field, draft_value }`); an element dropped in the draft is dropped unless the server changed it (then kept and `ChangedOnServer`); an element the server removed: silently gone if the draft left it unchanged, else `RemovedOnServer`; a draft-new element is added unless its name is now taken by a server element (`NameTakenOnServer`, the draft element is kept with its name); a pending rename into a name an element added on the server now has also gets `NameTakenOnServer` and stays pending **(Task-3-review C1)**.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn validate_reports_duplicates_case_insensitive_on_mysql() // "ID" + "id": MySql → ddl.duplicate_name{kind:"column",name:"id"}; Postgres → none
  #[test] fn validate_auto_increment_needs_key()
  #[test] fn validate_fk_type_mismatch_against_referenced() // orders.customer_id int → customers.id bigint → ddl.fk_type_mismatch{foreign_key:"fk_c",column:"customer_id",ref_column:"id"}
  #[test] fn validate_refuses_retype_of_referenced_column() // referenced_by [shop.order_items(order_id)→id]; draft retypes id → ddl.referenced_by_other_table{column:"id",tables:"shop.order_items"}
  #[test] fn validate_allows_rename_of_referenced_column()
  #[test] fn validate_generated_column_is_read_only()
  #[test] fn validate_pk_with_unsupported_attribute_is_read_only()    // (Task-1-review I1) original PK unsupported ["include"], draft adds a column to it → [ddl.read_only_element{kind:"primary_key",name:"orders_pkey"}], element = Some(pk.id); unchanged PK → no issue; PK dropped → no issue
  #[test] fn validate_fk_with_unsupported_attribute_is_read_only()    // (Task-1-review I1) FK fk_c unsupported ["deferrable"]: on_delete Cascade→Restrict → ddl.read_only_element{kind:"foreign_key",name:"fk_c"}; renamed to fk_customer → same issue (name = draft name); dropped → no issue
  #[test] fn validate_check_with_unsupported_attribute_is_read_only() // (Task-1-review I1) check ck_qty unsupported ["not_enforced"], expression changed → ddl.read_only_element{kind:"check",name:"ck_qty"}; a check without unsupported changed the same way → no issue
  #[test] fn merge_keeps_pending_rename_as_rename() {
      // draft renames customer_id → customer; fresh = original + column "note" added by someone else
      let m = merge_draft(&orig, &draft, &fresh, None);
      assert!(m.conflicts.is_empty());
      assert_eq!(kinds(&diff_table(Some(&m.original), &m.draft, None)), ["RenameColumn"]);
      assert!(m.draft.columns.iter().any(|c| c.name == "note"));
  }
  #[test] fn merge_adopts_already_applied_changes() // fresh already has "customer" (rename ran, MySQL stopped later) → diff has only the remaining AddIndex
  #[test] fn merge_three_way_fields()                // draft changed comment, server changed type → both kept, no conflict; both changed type → ChangedOnServer{field:"data_type", draft_value:"bigint"}, draft takes server value
  #[test] fn merge_when_server_dropped_edited_column_reports_conflict() // RemovedOnServer
  #[test] fn merge_new_element_name_taken_on_server()  // NameTakenOnServer
  // (Task-3-review C1/I1): merge_keeps_a_same_type_swap_on_reopen, merge_keeps_an_index_swap_on_reopen (3 renames still in the diff),
  // merge_keeps_rename_to_old_plus_a_new_column_of_the_old_name, merge_colleague_column_with_the_rename_target_is_a_conflict (NameTakenOnServer),
  // merge_does_not_adopt_an_unrelated_column_under_the_new_name (RemovedOnServer), merge_adopts_an_applied_rename_whose_retype_did_not_run,
  // merge_reopen_after_a_full_apply_has_no_pending_changes, merge_reopen_when_nothing_ran_returns_the_draft
  // (Task-3-rereview N1): merge_column_swap_that_ran_before_a_failure_is_not_offered_again (no log: swap ran + AddIndex / retype / AddColumn
  //   failed → only that change pending; swap ran + colleague column → empty; swap not run (colleague column inserted, or an earlier drop ran) → RenameColumn×3),
  // merge_with_a_log_never_offers_a_column_change_again (3 renames ran → [AddIndex]; only the `__nc_tmp_1` step ran → the 2 remaining renames;
  //   drop + rename + alter + add ran → [AddIndex]), merge_with_a_log_never_offers_an_index_change_again (index swap ran → [AddColumn];
  //   changed index whose drop ran → [AddIndex], RemovedOnServer without the log), merge_with_a_log_never_offers_a_foreign_key_change_again,
  // merge_with_a_log_never_offers_a_check_change_again (drop ran → AddForeignKey / AddCheck pending; identical-key swap ran → empty),
  // merge_keeps_an_index_swap_on_reopen (no log → RenameIndex×3 + SwapMayHaveRun on both; Some(&[]) → no conflict),
  // merge_foreign_key_and_check_swaps_without_a_log_need_confirmation (SwapMayHaveRun ×2 each, swap still pending; different definitions → no conflict)
  // (Task-3-rereview-2 I1): merge_column_swap_with_a_reorder_that_ran_needs_confirmation (no log → SwapMayHaveRun on each member, still pending;
  //   with the log → [AddIndex]), merge_column_swap_moved_back_by_a_colleague_needs_confirmation (no log → SwapMayHaveRun ×2),
  // merge_keeps_a_same_type_swap_on_reopen (no log → RenameColumn×3 + SwapMayHaveRun ×2; Some(&[]) → RenameColumn×3, no conflict)
  ```
- [ ] **Step 2:** Run `cargo test -p nc-diff`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p nc-diff && cargo llvm-cov -p nc-diff --fail-under-lines 80`. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-diff .github/workflows/ci.yml && git commit -m "feat(diff): design validation and draft merge after reload"`

---

## Milestone B: MySQL

### Task 4: MySQL `load_model` and normalization

**Files:**
- Create: `crates/nc-driver-mysql/src/model.rs`
- Modify: `crates/nc-driver-mysql/src/{lib,introspect,dialect,connect}.rs` (`connect.rs:290` constructs `MySqlIntrospector`, F11), `crates/nc-driver-mysql/tests/mysql.rs`

**Interfaces:**
- Consumes: Task 1 model types, `ServerVersion`, `ModelScope`, `SqlDialect::normalize_type`.
- Produces:
  - `MySqlIntrospector::load_model` reads `information_schema` (`SCHEMATA` defaults, `TABLES`: engine, collation, comment, `AUTO_INCREMENT`, `CREATE_OPTIONS` (`partitioned` → `options.partition` text from `SHOW CREATE TABLE`); `COLUMNS` incl. `EXTRA`, `GENERATION_EXPRESSION`, `SRS_ID` on 8.0; `STATISTICS` incl. `SUB_PART`, `COLLATION`, `INDEX_TYPE`, `EXPRESSION` (8.0.13+), `IS_VISIBLE` (8.0); `TABLE_CONSTRAINTS` + `KEY_COLUMN_USAGE` + `REFERENTIAL_CONSTRAINTS` (FKs, and inbound FKs into `referenced_by`); `CHECK_CONSTRAINTS` (MySQL ≥ 8.0.16, MariaDB); on MySQL ≥ 8.0.16 `TABLE_CONSTRAINTS.ENFORCED = 'NO'` → `Check.unsupported = ["not_enforced"]` (MariaDB has no `NOT ENFORCED`) **(Task-1-review I1)**) with bound parameters only, plus `SELECT 1 FROM <table> LIMIT 1` for `has_rows`. `scope.tables = None` reads every base table. The server version comes from the connection: `MySqlIntrospector::new(pool, connect_timeout, server: Option<ServerVersion>)`, where `connect.rs` passes `ServerVersion::parse(&server_info).ok()` (and the `introspect.rs` test constructor passes a parsed version). An unreadable version never fails the connection: it fails only `load_model` (and the DDL paths that need the version) with `db.server_error {reason: "version"}` (F11).
  - Pure normalization functions in `model.rs` (unit-tested with captured rows, no server): `pub(crate) fn normalize_mysql_type(t: &str) -> String` (lowercase; integer display widths dropped except `tinyint(1)`; `integer` → `int`, `bool`/`boolean` → `tinyint(1)`, `utf8` → `utf8mb3` in charset/collation names); `pub(crate) fn normalize_default(raw: Option<&str>, extra: &str, data_type: &str, product: SqlProduct) -> Option<ColumnDefault>` (MySQL unquoted literal, MariaDB quoted literal and `NULL` text, `DEFAULT_GENERATED` / `CURRENT_TIMESTAMP[(n)]` / `current_timestamp()` → `Expression { sql: "CURRENT_TIMESTAMP[(n)]" }`, 8.0.13 expression defaults keep their parentheses); `EXTRA` `on update …` → `on_update`, `VIRTUAL GENERATED` / `STORED GENERATED` → `generated`, `INVISIBLE` → `unsupported: ["invisible"]`, `SRS_ID` not null → `"srid"`; index with an expression part or invisible → `unsupported`.
  - `MySqlDialect::normalize_type` = `normalize_mysql_type`.
  - Integration test helper in `tests/mysql.rs`: `fn assert_model_eq(a: &Table, b: &Table)` (compares `table_fingerprint`).
  - Disk note: `mysql:5.7` (amd64 only, emulated on Apple Silicon, ≈ 0.5 GB) is already required by the Phase 1 matrix but is not pulled on the dev machine; pull it before running the `v5_7` module (`postgres:12`, `postgres:16`, `mysql:8.0` are present). `mysql:8.4` (≈ 0.8 GB) is **not** needed: 8.4 behaviour is covered by unit fixtures.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn normalize_types_across_versions() {
      for (raw, want) in [("int(11)", "int"), ("INT", "int"), ("integer", "int"), ("bigint(20) unsigned", "bigint unsigned"),
                          ("tinyint(1)", "tinyint(1)"), ("boolean", "tinyint(1)"), ("varchar(255)", "varchar(255)"), ("decimal(10,2)", "decimal(10,2)")] {
          assert_eq!(normalize_mysql_type(raw), want, "{raw}");
      }
  }
  #[test] fn normalize_defaults_across_versions() {
      let lit = |v: &str| Some(ColumnDefault::Literal { value: v.into() });
      assert_eq!(normalize_default(Some("it's"), "", "varchar(10)", SqlProduct::MySql), lit("it's"));
      assert_eq!(normalize_default(Some("'it''s'"), "", "varchar(10)", SqlProduct::MariaDb), lit("it's"));
      assert_eq!(normalize_default(Some("NULL"), "", "varchar(10)", SqlProduct::MariaDb), None);
      assert_eq!(normalize_default(Some("CURRENT_TIMESTAMP(3)"), "DEFAULT_GENERATED", "datetime(3)", SqlProduct::MySql),
                 Some(ColumnDefault::Expression { sql: "CURRENT_TIMESTAMP(3)".into() }));
      assert_eq!(normalize_default(Some("current_timestamp()"), "", "timestamp", SqlProduct::MariaDb),
                 Some(ColumnDefault::Expression { sql: "CURRENT_TIMESTAMP".into() }));
      assert_eq!(normalize_default(Some("uuid()"), "DEFAULT_GENERATED", "char(36)", SqlProduct::MySql),
                 Some(ColumnDefault::Expression { sql: "(uuid())".into() }));
  }
  #[test] fn extra_maps_on_update_generated_invisible()
  #[test] fn charset_utf8_is_utf8mb3()                 // 5.7 "utf8_general_ci" and 8.0.30 "utf8mb3_general_ci" normalize equal
  // integration, versions! all: [...]
  async fn mysql_load_model_reads_everything(v: &str)  // table with PK, unique + prefix index, FK to customers, CHECK (8.0 only), comment,
                                                       // own-collation column, ON UPDATE column, generated column, inbound FK from order_items;
                                                       // every field asserted; has_rows Some(false) then Some(true) after INSERT
  async fn mysql_load_model_same_fingerprint_on_reload(v: &str)
  // integration, 8.0 only (5.7 parses CHECK but has no CHECK_CONSTRAINTS)
  async fn mysql_load_model_marks_not_enforced_check(v: &str) // (Task-1-review I1) CHECK (qty > 0) NOT ENFORCED → checks[0].unsupported == ["not_enforced"]; an enforced check → []
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mysql model::` then `cargo test -p nc-driver-mysql --features integration --test mysql load_model -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both again. Expected: PASS on 5.7 and 8.0.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mysql && git commit -m "feat(mysql): load normalized table model"`

### Task 5: MySQL `render_changes`: tables, columns, options, impact, `ALGORITHM`/`LOCK`

**Files:**
- Create: `crates/nc-driver-mysql/src/ddl.rs` (entry point: session setup, failures, groups, `CREATE TABLE`), `crates/nc-driver-mysql/src/ddl/{columns,online,table,types,validate,tests}.rs` (SQL of column and option changes; clause and label prediction; the table followed through the diff; type parsing and narrowing; `validate_design`; tests), `crates/nc-driver-mysql/src/ddl/snapshots/*.snap`
- Modify: `crates/nc-driver-mysql/src/{lib,dialect}.rs`, `crates/nc-driver-mysql/Cargo.toml` (dev `insta`, `nc-diff`), `crates/nc-driver-mysql/tests/mysql.rs` (round-trip), `crates/nc-core/src/ddl.rs` (`explain` constants `mysql_*`), `ui/src/i18n/{en,vi}.json` (`ddl.explain.mysql_*`), `src-tauri/tests/explain_keys_translated.rs` (now also asserts the key set is non-empty, `assert!(!keys.is_empty())`, like `error_codes_translated`'s `>= 45`; F21)

**Interfaces:**
- Consumes: Task 1 `SchemaDiff`, `DdlStatement`, `DdlOptions`, `LockMode`, `ServerVersion`; Task 4 `normalize_mysql_type`; `MySqlDialect::quote_ident` / `qualified` / `render_literal`.
- Produces `MySqlDialect::render_changes` for `CreateTable`, `DropTable`, `RenameTable` and the column/option `TableChange`s (keys in Task 6), one statement per change, or per change group (below; Task-2-review I3). Clause rule: `LockMode::Safe` appends `, ALGORITHM=INSTANT` when the operation supports INSTANT on this server, else `, ALGORITHM=INPLACE, LOCK=NONE` (also for predicted `Rewrite`/`Locking`: the server is the guard, design §4); `LockMode::AllowLocking` appends nothing (sole exception: Task 6's `AddForeignKey` keeps `ALGORITHM=COPY` in both modes, F18). The clause comes from per-operation server support (the "Clause (`Safe`)" column), and the `Impact` label is a separate prediction: an Instant label does not imply `ALGORITHM=INSTANT` (F07; the Global Constraints MySQL line reads the same). MySQL statements are `transactional = false`. Impact table (MySQL; MariaDB 10.6+ follows the 8.0.29 rows):

  | Change | Server | SQL shape (`ALTER TABLE \`db\`.\`t\` …`) | Clause (`Safe`) | Impact | data_loss |
  |---|---|---|---|---|---|
  | AddColumn last | ≥ 8.0.12 | `ADD COLUMN …` | INSTANT | Instant | – |
  | AddColumn not last | ≥ 8.0.29 / < 8.0.29 | `ADD COLUMN … AFTER \`x\`` | INSTANT / INPLACE | Instant / Rewrite | – |
  | AddColumn | 5.7 | `ADD COLUMN …` | INPLACE | Rewrite | – |
  | AddColumn VIRTUAL generated, last | ≥ 8.0.12 / older | `ADD COLUMN …` | INSTANT / INPLACE | Instant | – |
  | AddColumn with `AUTO_INCREMENT`, STORED generated, or with a `DEFAULT (expr)` | any | `ADD COLUMN …` | INPLACE (refused, 1845/1846) | Locking | – |
  | DropColumn | ≥ 8.0.29 / older | `DROP COLUMN \`c\`` | INSTANT / INPLACE | Instant / Rewrite | ✓ |
  | RenameColumn | ≥ 8.0.28 / 8.0.0–8.0.27 / 5.7 | `RENAME COLUMN \`a\` TO \`b\`` / same / `CHANGE COLUMN \`a\` \`b\` <full definition>` | INSTANT / INPLACE / INPLACE | Instant / InPlace / InPlace (5.7 STORED generated: Locking) | – |
  | AlterColumn default only | ≥ 8.0.12 / 5.7 | `ALTER COLUMN \`c\` SET DEFAULT …`; no default: `SET DEFAULT NULL` when nullable (`DROP DEFAULT` would leave no default at all), else `DROP DEFAULT`; `MODIFY COLUMN …` for `CURRENT_TIMESTAMP` (a syntax error in `SET DEFAULT`) and for no default on a nullable text/blob/json/geometry column (error 1101) | INSTANT / INPLACE | Instant | – |
  | AlterColumn `ON UPDATE` only; `enum`/`set` labels appended at the end, same storage size | ≥ 8.0.12 / older | `MODIFY COLUMN …` | INSTANT / INPLACE | Instant | – |
  | AlterColumn comment only, or varchar/varbinary growth within the same length-byte class | any | `MODIFY COLUMN <full definition>` | INPLACE | InPlace (comment of a STORED generated column before 8.0.28: Locking) | – |
  | AlterColumn nullable → NOT NULL / NOT NULL → nullable | any | `MODIFY COLUMN …` | INPLACE | Rewrite | ✓ / – |
  | AlterColumn type change (other, including `enum`/`set` labels removed, renamed, reordered, inserted, or past a storage size) | any | `MODIFY COLUMN …` | INPLACE (refused) | Locking | ✓ when narrowing or incompatible; label removed, renamed or reordered ✓ |
  | AlterColumn charset / collation / generated expression; type, nullability or position of a generated column | any | `MODIFY COLUMN …` | INPLACE (refused, except on 8.0 for the collation of a column without an index) | Locking | charset ✓, generated ✓ |
  | AlterColumn `AUTO_INCREMENT` on / off | any | `MODIFY COLUMN …` | INPLACE (refused) | Locking | on ✓ (a row holding 0 gets a new number) / – |
  | AlterColumn position | any | `MODIFY COLUMN … FIRST` / `AFTER` | INPLACE | Rewrite | – |
  | SetOption DefaultCharset | any | `DEFAULT CHARSET=… COLLATE=…` | INPLACE | Instant | – |
  | SetOption Comment / AutoIncrement | any | `COMMENT='…'` / `AUTO_INCREMENT=n` | INPLACE | Instant | – |
  | SetOption Engine (nc-diff emits it only for another engine) | any | `ENGINE=…` | INPLACE (refused) | Locking | ✓ when the target does not keep rows (`BLACKHOLE`, `MEMORY`, unknown) |
  | ConvertCharset | any | `CONVERT TO CHARACTER SET … COLLATE …`; `params.columns` = affected columns | INPLACE (refused, except on 8.0 for utf8mb3 → utf8mb4 or another collation when no converted column is indexed) | Locking | ✓ |
  | CreateTable / RenameTable / DropTable | any | `CREATE TABLE …` / `RENAME TABLE a TO b` / `DROP TABLE` | none | Instant | DropTable ✓ |

  INSTANT renders `, ALGORITHM=INSTANT`; INPLACE renders `, ALGORITHM=INPLACE, LOCK=NONE`.

  Every row was probed on real 5.7.44, 8.0.28 and 8.0.46 servers (8.0.11, 8.4 and MariaDB follow the documentation). Where the server refuses `ALGORITHM=INPLACE, LOCK=NONE`, the clause stays (the server is the guard) and the label is Locking. The table above is for an ordinary InnoDB table; the next one for the others.

  - **Table facts (Task-5 ruling).** The renderer looks the table up in `SchemaDiff.tables` and follows it through the changes before each statement (renames, engine, charset, columns, indexes). A statement depends on earlier changes only, so the first changes of a diff render to the first statements. Where INSTANT is refused but INPLACE works, the clause is INPLACE; where `INPLACE, LOCK=NONE` is refused, the label is Locking and the explanation names the table property. A table missing from `tables` gets INPLACE and Locking throughout. Probed on 5.7.44, 8.0.28 and 8.0.46:

  | Table | Differs from an ordinary one |
  |---|---|
  | `FULLTEXT` index | adding or dropping a (non-virtual) column, nullability, position: Locking. Metadata changes as usual |
  | `SPATIAL` index | adding or dropping a column stays INSTANT where the version has it; every rebuild (nullability, position, an older version's add or drop): Locking |
  | `ROW_FORMAT=COMPRESSED` or `KEY_BLOCK_SIZE` | adding or dropping a column: INPLACE / Rewrite, never INSTANT |
  | virtual column | a change that gives a virtual column another place in the column order (add, drop or move before it) is refused in place: Locking, unless it runs INSTANT (add or drop, ≥ 8.0.29). Adding a virtual column before one: Locking everywhere |
  | index on an expression (8.0) | has a hidden virtual column after all others: adding a virtual column is Locking, and so is adding or dropping a column where INSTANT is not available |
  | partitioned | 5.7: adding or dropping a virtual column is Locking |
  | not InnoDB | ≥ 8.0.28: rename, default, comment, appended labels and table comment as usual, the rest Locking; older: all Locking |

  - Varchar growth uses the column's charset, else the table's; with neither known, the length-byte class must match for every charset.
  - Not visible in the model, so a Safe statement may be refused against the prediction: a full-text index dropped earlier (InnoDB keeps its hidden column), and 64 instant column changes already made (error 4092, mapped to `AlgorithmUnsupported`): without the clause both rebuild in place. Also a nullable → NOT NULL change when the server is not in strict mode (error 1846; the session setup keeps the server's modes): labelled Rewrite, but without the clause the table is copied under a lock.
  - Renaming a column a foreign key points at (`referenced_by`, or a self-reference) never runs INSTANT (8.0: error 1846): INPLACE / InPlace. The followed table keeps its foreign keys up to date through renames, drops and adds.
  - `CHARACTER SET` / `COLLATE` are written, and compared for the label and data_loss, only for types that have a charset (char, varchar, text family, enum, set). Types are read with their aliases resolved (`normalize_mysql_type`). A retyped text column keeps both in the draft. `merge_draft` needs no separate step for that: once the server column has the draft's id, the field-by-field merge takes the server's charset and collation, which the draft left alone. Only a column renamed **and** retyped needs the rule in Task 3, step 1 (c). The UI needs no step of its own.

  - **Change groups (Task-2-review I3).** Consecutive `SchemaChange::AlterTable` entries with the same `group: Some(n)` (nc-diff sets them; they are adjacent and on one table) render as **one** `ALTER TABLE \`db\`.\`t\` <clause>, <clause>, …` statement, member clauses in diff order. The reason is MySQL error 1075: an `AUTO_INCREMENT` column must be keyed at the end of every statement. In 3a a group is a new `AUTO_INCREMENT` column + the `AddPrimaryKey`/`ReplacePrimaryKey`/`AddIndex` that keys it, the `DropIndex` + `AddIndex` of a changed index that keys such a column, or (Task 6) the drops of the last keys that back a foreign key the draft keeps + the add of the next one, with the new primary key when the group touches the primary key. The statement's:
    - impact is the strongest member's (`Instant` < `InPlace` < `Rewrite` < `Locking`);
    - `data_loss` and `requires_lock` are the OR of the members';
    - `explain_key` and `params` never contradict the label: those of the member with the strongest impact, among those the first with `data_loss`, else the earliest in diff order (Task 6 ruling; was the last member's). When that member loses nothing but a weaker one loses data in columns and the statement is Locking, the explanation is `mysql_locking_with_data_loss {columns}` (rebuilt under a lock, writes wait, the data of those columns is lost); `data_loss` stays the OR of all members, so the red warning shows either way;
    - `Safe` clause is the weakest member's: `ALGORITHM=INSTANT` only when every member supports INSTANT on this server, otherwise `ALGORITHM=INPLACE, LOCK=NONE`; each member is then labelled as it runs in place (an added column is Rewrite, not Instant).

    `AllowLocking` appends nothing, as for single changes. A group member is never also rendered alone.

  - Column definition order: type, `CHARACTER SET`/`COLLATE` (when set), `GENERATED ALWAYS AS (…) VIRTUAL|STORED`, `NULL`/`NOT NULL`, `DEFAULT`, `ON UPDATE`, `AUTO_INCREMENT`, `COMMENT`. A change that must re-emit a column with a non-empty `unsupported` is not rendered: `validate_design` reports `ddl.unsupported_attribute {column, attribute}` (render returns `ddl.validation_failed` if called anyway).
  - `MySqlDialect::validate_design`: `ddl.invalid_type` when `normalize_mysql_type` yields a type outside the MySQL type list (`typeSuggestions` mirror: integer family, decimal/float/double, bit, char/varchar/binary/varbinary, text/blob families, enum/set, date/time/datetime/timestamp/year, json, geometry family) or has anything after the type, plus `ddl.unsupported_attribute`. Only columns the diff writes out are checked. `ddl.unsupported_attribute` also covers what would not survive rendering, by `attribute`:
    - `default`: anything but one parenthesized group, one constant (number with sign, `'…'`, `b'…'`, `x'…'`, `0x…`, with an optional charset introducer), `NULL`/`TRUE`/`FALSE`, the current time (`CURRENT_TIMESTAMP[(n)]`, `NOW([n])` and synonyms) or, on MariaDB, one function call or one column name in backticks. A `"…"` with a backslash is refused as well (it ends elsewhere under `ANSI_QUOTES`). What follows a default would be read as column attributes (`0 NOT NULL`, `1 UNIQUE`) under a label that does not know them.
    - `on_update`: anything but the current time; `generated`: not one closed expression (a list, `;`, a comment, also `--` before any control character).
    - `identity`; `nullability` on MariaDB, when a generated column is or becomes NOT NULL, or stops being so (MariaDB has no such clause, the change would be lost).
    - `timestamp_without_default`: a `TIMESTAMP NOT NULL` left without default on MySQL < 8.0.2 and MariaDB < 10.10, where the server adds `ON UPDATE CURRENT_TIMESTAMP` on its own and later UPDATEs overwrite the stored times. Checked on every path that writes the column, `ALTER COLUMN … DROP DEFAULT` included. Other changes of the table leave such a column alone (probed).
  - Character sets: the model says `utf8mb3` / `utf8mb3_*`; MySQL before 8.0.30 and MariaDB before 10.6 get `utf8` / `utf8_*`.
  - `MySqlDialect::ddl_session_setup(opts)` = `SET SESSION lock_wait_timeout = <opts.lock_timeout_secs>`, then `SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','))`: model expressions and `enum` labels, and rendered comments, use backslash escapes.
  - `MySqlDialect::ddl_failure`: `db.server_error` with `server_code` 1845, 1846 or 4092 → `AlgorithmUnsupported`; 1205 → `LockTimeout`.
  - `fn is_narrowing(from: &str, to: &str) -> bool` (varchar/char length down, decimal precision/scale down, integer family down, text → varchar, `enum`/`set` labels that are not all kept in order, any family change except int→bigint-style widening and varchar→text).

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn mysql_impact_table() // one case per table row above, for 5.7.44 / 8.0.11 / 8.0.28 / 8.0.36 / 8.4.3 / MariaDB 10.11: (clause per server version, sql suffix, impact, data_loss); e.g. SET DEFAULT on 5.7.44 ends ", ALGORITHM=INPLACE, LOCK=NONE" with Impact::Instant (F07)
  #[test] fn session_setup_sets_lock_wait_timeout_and_backslash_escapes() {
      assert_eq!(MySqlDialect.ddl_session_setup(&opts(v8_0_36(), 5)), ["SET SESSION lock_wait_timeout = 5", "SET SESSION sql_mode = TRIM(…)"]);
  }
  #[test] fn allow_locking_drops_algorithm_and_lock() // every statement of Task 5's change kinds: no "ALGORITHM=" and no "LOCK=" (key changes are Task 6's; F18)
  #[test] fn rename_column_57_uses_change_column_with_full_definition()
  #[test] fn modify_column_keeps_collation_on_update_and_comment()
  #[test] fn redefinition_with_unsupported_attribute_is_refused() // column unsupported ["invisible"], type change → ddl.unsupported_attribute{column:"c",attribute:"invisible"}; comment-only change on another column → fine
  #[test] fn render_default_literals_escape()        // via render_literal, which never uses backslash escapes (F09): Literal "it's" → "DEFAULT 'it''s'";
                                                     // Literal "C:\path" → "DEFAULT _utf8mb4 X'433A5C70617468'"; Literal "" → "DEFAULT ''"; Expression kept verbatim
  #[test] fn render_quotes_weird_identifiers_mysql() // `order`, `tên khách`, `a``b` in table/column names in every statement kind
  #[test] fn ddl_failure_maps_1845_1846_1205()
  #[test] fn change_group_renders_as_one_alter_table() // two column changes sharing group Some(1) (e.g. AddColumn + AlterColumn type) → exactly one statement "ALTER TABLE `shop`.`orders` ADD COLUMN …, MODIFY COLUMN …, ALGORITHM=INPLACE, LOCK=NONE", impact = the stronger member's, data_loss = OR; an ungrouped change next to it stays its own statement (Task-2-review I3)
  #[test] fn enum_and_set_labels()                  // appended → Instant; 255→256, set 8→9 → Locking; removed/renamed/reordered → data_loss
  // integration (5.7 + 8.0): CREATE and ALTERs run on the server, load_model equals the draft, and the server accepts the Safe clause exactly when the label is not Locking
  async fn mysql_render_columns_roundtrip(v: &str)
  async fn mysql_render_labels_per_table_kind(v: &str) // the same for 17 designer edits of full-text, spatial, compressed, virtual-column, expression-index, partitioned, foreign-key parent and MyISAM tables
  #[test] fn mysql_impact_per_table()               // the probe results per table kind
  #[test] fn a_table_missing_from_the_diff_is_expected_to_lock()
  #[test] fn renaming_a_referenced_column_runs_in_place()
  #[test] fn charset_is_only_written_for_text_types()
  #[test] fn loaded_defaults_are_accepted()         // every form normalize_default gives, MariaDB's included
  #[test] fn nullability_of_a_generated_column_is_refused_on_mariadb()
  async fn mysql_render_retyped_text_column(v: &str) // and merge_draft leaves nothing pending
  async fn mysql_render_timestamp_without_default(v: &str) // 5.7 refuses, stored times survive an UPDATE
  #[test] fn the_first_changes_render_to_the_first_statements()
  #[test] fn render_snapshots_mysql_57_80_84()       // insta: one diff with every change kind, per version
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mysql ddl::`. Expected: FAIL.
- [ ] **Step 3:** Implement; add each `explain` constant and its `ddl.explain.*` en/vi text.
- [ ] **Step 4:** Run `INSTA_UPDATE=always cargo test -p nc-driver-mysql ddl::`, read every written `src/snapshots/*.snap` (cargo-insta is not installed; the env var writes them), then `INSTA_UPDATE=no cargo test -p nc-driver-mysql ddl:: && cargo test -p nc-app --test explain_keys_translated`, then the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mysql crates/nc-core/src/ddl.rs src-tauri/tests/explain_keys_translated.rs ui/src/i18n && git commit -m "feat(mysql): render column and table changes with impact labels"`

### Task 6: MySQL `render_changes`: primary key, indexes, foreign keys, checks

**Files:**
- Create: `crates/nc-driver-mysql/src/ddl/keys.rs`, `crates/nc-driver-mysql/src/ddl/tests/keys.rs` (key tests in a file of their own, a child of `ddl/tests.rs`) and its snapshots
- Modify: `crates/nc-driver-mysql/src/ddl.rs`, `ddl/{columns,online,table,types,validate,tests}.rs`, `crates/nc-core/src/ddl.rs` (`explain`), `crates/nc-core/src/error.rs` (`ddl.fk_needs_index`, `ddl.fk_index_replaced`, `ddl.change_order`), `crates/nc-diff/src/{diff,lib}.rs` (foreign key index groups, below), `ui/src/i18n/{en,vi}.json`, `crates/nc-driver-mysql/tests/mysql.rs` (`nc-diff` is already a dev-dependency since Task 5)

**Interfaces:**
- Consumes: Task 5 clause rule, `validate_design`, render entry point; `SchemaChange::AlterTable.has_rows`.
- Produces (same clause rule unless stated; the clause comes from server support, not from the Impact label, F07):

  | Change | SQL shape | Clause (`Safe`) | Impact | data_loss / lock |
  |---|---|---|---|---|
  | AddIndex | `ADD [UNIQUE] INDEX \`ix\` (\`a\`, \`b\`(10) DESC)`, `USING BTREE\|HASH` when set | INPLACE | InPlace | – |
  | AddIndex FULLTEXT / SPATIAL / with an expression part | `ADD FULLTEXT\|SPATIAL INDEX …`, `ADD INDEX \`ix\` ((expr))` | INPLACE (refused, 1846: needs at least `LOCK=SHARED`) | Locking | – |
  | DropIndex | `DROP INDEX \`ix\`` | INPLACE | Instant | unique ✓ |
  | RenameIndex | `RENAME INDEX \`a\` TO \`b\`` | INPLACE (INSTANT is refused with 1845, also on 8.0.46) | Instant | – |
  | AddPrimaryKey / ReplacePrimaryKey | `ADD PRIMARY KEY (…)` / `DROP PRIMARY KEY, ADD PRIMARY KEY (…)` (one statement, so an `AUTO_INCREMENT` column always stays keyed) | INPLACE | Rewrite | – |
  | DropPrimaryKey | `DROP PRIMARY KEY` | INPLACE (the server refuses; "Run again with lock") | Locking | – |
  | AddForeignKey, `has_rows != Some(false)` | `ADD CONSTRAINT \`fk\` FOREIGN KEY (…) REFERENCES \`db\`.\`t\` (…) ON DELETE … ON UPDATE …, ALGORITHM=COPY` | COPY in both lock modes (F18) | Locking | `requires_lock` (design §4) |
  | AddForeignKey, empty table | same SQL, `ALGORITHM=COPY` | COPY in both lock modes (F18) | Instant | – |
  | DropForeignKey | `DROP FOREIGN KEY \`fk\`` | INPLACE | Instant | – |
  | AddCheck / DropCheck | `ADD CONSTRAINT \`c\` CHECK (…)` / `DROP CHECK \`c\`` (MariaDB `DROP CONSTRAINT`) | INPLACE / INSTANT | Locking / Instant | – |

  - Probed on 5.7.44, 8.0.28 and 8.0.46 (checks on 8.0 only; expression parts, `USING HASH` and primary key changes with an `AUTO_INCREMENT` column on 5.7.44 and 8.0.46 only, expression parts being 8.0 syntax). `AddIndex`, `DropIndex` (also FULLTEXT, SPATIAL and unique), `DropForeignKey`, `RenameIndex` and the group `DROP INDEX, ADD UNIQUE INDEX` run in place without a rebuild; `AddPrimaryKey` and `ReplacePrimaryKey` rebuild in place (with an `AUTO_INCREMENT` column too); `DropPrimaryKey`, `AddForeignKey` and `AddCheck` are refused in place; `DropCheck` runs INSTANT. On a table that already has a FULLTEXT index, anything that rebuilds it in place (primary key) is refused.
  - Silent differences to handle, since the server gives no error: 5.7 parses `DESC` in a key part and ignores it, and InnoDB stores `USING HASH` as BTREE, so that `load_model` would not equal the draft.
  - Plug in at `Renderer::member` in `ddl/columns.rs` (a key change gives a `Member`: its SQL, `Prediction` and explanation) and `inline_keys` in `ddl.rs` (the key lines of `CREATE TABLE`); both return `db.not_implemented` for keys until then. Predict with `Online` (`ddl/online.rs`): `metadata(InPlace)` for AddIndex, `metadata(Instant)` for DropIndex and DropForeignKey, `definition(None, Instant)` for RenameIndex, `rebuild(false)` for Add/ReplacePrimaryKey, `Prediction::copy()` for what is always refused; they apply the table facts below. `TableState` already follows key changes. `AddForeignKey` needs a third `Clause`, `ALGORITHM=COPY`, kept in both lock modes.
  - Per table kind (probed as in Task 5): with a FULLTEXT or SPATIAL index, primary key changes are Locking; on a table that is not InnoDB every key change but RenameIndex (≥ 8.0.28) is Locking; a group that adds a column and an index runs INPLACE, so on a table with an expression index it is Locking.
  - `validate_design` adds `ddl.check_unsupported {version}` for any check (added, dropped or in `CreateTable`) on MySQL < 8.0.16.
  - **Silent server differences (Task 6 ruling and probes).** What a server takes differently without an error would never load back as the draft, so `validate_design` refuses it with `ddl.unsupported_attribute` (`params.column` = the column, else the element's name, plus `index` / `foreign_key` / `check`): `descending` (a `DESC` part on MySQL 5.7 or MariaDB < 10.8), `using_hash` (`USING HASH` on any engine but MEMORY/NDB; MyISAM too, with only a note on 8.0), `index_type` (an unknown method), `prefix_length` (a prefix ≥ the length of a `CHAR`/`VARCHAR`/`BINARY`/`VARBINARY` column, which the server drops), `primary_key_nullable` (a primary key on a column that is nullable when the key is added: the server makes it NOT NULL, even under `LOCK=NONE`), `engine` (a foreign key on a table that is not InnoDB/NDB: MyISAM ignores it without a warning), `expression` (a key part or check that would leave its parentheses). A draft index with `method: None` is the engine default and renders no `USING`.
  - **The index InnoDB keeps for a foreign key (probed on 5.7.44 and 8.0.46).** InnoDB creates an index named after the constraint (after the first column for a server-named `<table>_ibfk_<n>`) when none backs a new foreign key; refuses to drop the last index that backs one (1553, also for `PRIMARY`); accepts `DROP INDEX a, ADD INDEX b` (or a primary key change with `ADD INDEX`) in one statement when `b` backs it; and drops the index it created, without a word, as soon as another index or the primary key backs the key, also after a restart (an index made by hand is kept; `information_schema` does not tell them apart). Hence: `validate_design` gives `ddl.fk_needs_index {foreign_key, columns}` when a foreign key the diff adds, or one that had an index, has none at the end (columns as the first parts, whole and in order; full-text and spatial do not count), and `ddl.fk_index_replaced {index, foreign_key}` when a key the diff adds backs a foreign key whose index may be the server's own (named as above): the user drops that index in the same draft. `nc-diff::diff_table` groups the drops of the last indexes (or primary key) that back a foreign key the draft keeps with the add of the one that backs it next, so they run as one statement; a group that touches the primary key holds the whole key change: the `DropPrimaryKey`, every `DropColumn` of a column the old key loses, the `AUTO_INCREMENT` column added for the new key, the new primary key and the new index, as one `ALTER TABLE` that the server applies at once (no 1553, 1062 or 1068 part-way; each variant accepted on 8.0.46, in place or, where Safe is refused with 1846, without a clause, labelled Locking). In such a statement `DROP PRIMARY KEY` with `ADD PRIMARY KEY` is a rebuild in place (Rewrite), alone it is Locking (Task-6 re-review ruling). Changes that would fail before such a group join it (Task 2 text; N3). **One statement (Task-6 fix round 4, probed on 5.7.44 and 8.0.46):** MySQL reads the clauses of one `ALTER TABLE` against the table as it was before it: the column or index a `DROP` / `CHANGE` / `MODIFY` / `ALTER COLUMN` / `RENAME COLUMN` / `RENAME INDEX` acts on is named as before the statement, each at most once (1054, 1176 otherwise; a freed name can be taken by another clause, swaps included); `AFTER` names columns by their new names (an added one only after the clause that adds it), key column lists name the result's columns (1072 for an old name); and the result is checked once (1171, 1068). So the renderer writes one clause per column and index: following the names through a group's members, a column's members become `CHANGE COLUMN old new <definition>` when renamed and redefined (or renamed on 5.7), `RENAME COLUMN old TO new` when only renamed, `MODIFY COLUMN` when only redefined, and an index's renames one `RENAME INDEX`; members that name an element twice in a way no clause can (dropped and changed, changed after being added) are refused. `validate_design` follows each statement and refuses one that leaves a foreign key without an index (`ddl.fk_needs_index`), and judges each statement by the table before and after it, not member by member: a column it makes nullable that its resulting primary key still holds (`primary_key_nullable` when the key still holds it at the end, else `ddl.change_order {name}`), a primary key added while one it does not drop exists (`ddl.change_order`), and a foreign key's column renamed in the statement that drops an index or primary key backing it (InnoDB 1553 even when the statement backs it again: `ddl.change_order`; `nc-diff` gives that only for a foreign key's column renamed into a name the group frees). `mysql_render_backing_key_matrix` (5.7 and 8.0) runs ten shapes (seven that replace a foreign key's backing; two that replace the key without dropping a column; the deferred Task 2 key replacement) with ten edits each (a re-added or renamed-into dropped column, also retyped; a key column made nullable, renamed with a comment, swapped with another column, renamed and moved, renamed into the dropped name; a reused index name; an unrelated change), 94 valid drafts on tables with repeated key values: each is refused before anything runs or runs fully as labelled and loads back as drafted; `nc-diff`'s `backing_key_rows_run_in_order` checks the same rows with a simulator that takes a group as one statement. A dropped column that a key still holds is not `INSTANT` (8.0.46 refuses it). Dropping a check is `INSTANT` only on InnoDB; on another engine it is Locking like every key change but a rename (8.0.46: 1845 for `INSTANT` and `INPLACE` on MyISAM, Task-6-review I1).
  - Foreign keys always write `ON DELETE` and `ON UPDATE`: a missing rule reads back as `RESTRICT` on 5.7 and `NO ACTION` on 8.0, while a written `NO ACTION` reads back as `NO ACTION` on both (probed). The referenced table is always `` `db`.`t` ``.
  - Elements with a non-empty `unsupported` list are never written out (`ddl.validation_failed` from `render_changes`); they may be renamed (an index) or dropped. This covers index comments and invisible indexes inside `CreateTable`.
  - `CreateTable` renders PK and checks inline; secondary indexes and FKs arrive as separate changes (Task 2). The exception is an index that keys an `AUTO_INCREMENT` column the PK does not start with: Task 2 leaves it in `CreateTable.table.indexes`, so render every index in `table.indexes` inline (`[UNIQUE] KEY \`ix\` (…)`) (Task-2-review I3).
  - Change groups render as one statement, per Task 5's group rule. Example: `ALTER TABLE … ADD COLUMN \`id\` int NOT NULL AUTO_INCREMENT FIRST, ADD PRIMARY KEY (\`id\`), ALGORITHM=INPLACE, LOCK=NONE` (Locking: the server refuses, adding an `AUTO_INCREMENT` column needs a lock), and `… DROP INDEX \`ix_id\`, ADD UNIQUE INDEX \`ix_id\` (\`id\`), …` (InPlace, data_loss from the unique drop) (Task-2-review I3).

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn mysql_keys_impact_table() // each row above on 5.7 and 8.0: (clause per server version, sql, impact, flags); e.g. DropIndex and DropForeignKey end ", ALGORITHM=INPLACE, LOCK=NONE" (F07)
  #[test] fn fk_on_table_with_rows_requires_lock_and_copy() {
      let s = render(add_fk(has_rows(Some(true))), v8_0_36(), LockMode::Safe);
      assert!(s[0].sql.ends_with(", ALGORITHM=COPY") && s[0].requires_lock && s[0].impact == Impact::Locking);
  }
  #[test] fn fk_keeps_algorithm_copy_under_allow_locking() // has_rows Some(true) and Some(false), LockMode::AllowLocking → sql ends with ", ALGORITHM=COPY", no "LOCK=" (F18)
  #[test] fn replace_primary_key_is_one_statement()
  #[test] fn auto_increment_key_groups_render_as_one_statement() // diff_table-shaped input: AddColumn id(AUTO_INCREMENT)+AddPrimaryKey(id) in group 1 → one statement, Impact::Locking; DropIndex+AddIndex of a changed index keying an AUTO_INCREMENT column in group 1 → one statement; CreateTable with PK (tenant_id, id) + KEY ix_id(id), id AUTO_INCREMENT → KEY inline in CREATE TABLE (Task-2-review I3)
  #[test] fn checks_refused_before_8_0_16()            // 8.0.15 → ddl.check_unsupported{version:"8.0.15"}
  // integration (versions!: 5.7 + 8.0)
  async fn mysql_render_create_with_fk_roundtrip(v: &str)   // render diff_table(None, orders-with-FK) → execute raw → load_model → fingerprint equals the draft's (ids aside; index method None compared as the engine default)
  async fn mysql_render_rename_keeps_data(v: &str)          // 3 rows survive RenameColumn (CHANGE COLUMN on 5.7)
  async fn mysql_render_key_changes(v: &str)                // FK on a table with rows (COPY, requires_lock), its index changed in one statement, fk_needs_index, implicit index replaced, PK that backs a FK replaced with an index, full text, DESC / expression parts and checks (8.0), FK on an empty table
  // and the key edits of `check_key_edits` on every table kind of `mysql_render_labels_per_table_kind`
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mysql ddl::` and `cargo test -p nc-driver-mysql --features integration --test mysql render_ -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both, `cargo test -p nc-app --test explain_keys_translated` and the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-mysql crates/nc-core/src/ddl.rs crates/nc-core/src/error.rs crates/nc-diff/src ui/src/i18n Cargo.lock && git commit -m "feat(mysql): render key, index, foreign key and check changes"`

---

## Milestone C: PostgreSQL

### Task 7: PostgreSQL `load_model` and normalization

**Files:**
- Create: `crates/nc-driver-postgres/src/model.rs`
- Modify: `crates/nc-driver-postgres/src/{lib,introspect,dialect}.rs`, `crates/nc-driver-postgres/tests/postgres.rs`

**Interfaces:**
- Consumes: Task 1 model types; existing `MetadataPools`, `in_schema_scope!`/`is_relation!` patterns.
- Produces:
  - `PgIntrospector::load_model` from `pg_catalog` (bound parameters; per-database pool): columns from `pg_attribute` (`format_type`, `attnotnull`, `pg_get_expr(adbin)`, `attidentity`, `attgenerated`, collation when ≠ the type's default, `col_description`); constraints from `pg_constraint` (`p` → PK, `u` → `Index { is_constraint: true, unique: true }`, `f` → FK with `confdeltype`/`confupdtype`, `c` → check via `pg_get_expr(conbin)` (what `pg_get_constraintdef` prints inside `CHECK (…)`, without suffixes, Task 7 report), `x` → `table.unsupported += "exclusion"`; unmodelled constraint attributes go to the element's `unsupported` list via `pub(crate) fn constraint_unsupported(contype: char, deferrable: bool, deferred: bool, matchtype: char, noinherit: bool, has_include: bool) -> Vec<String>`: `condeferrable` → `"deferrable"`, `condeferred` → `"initially_deferred"` (PK, unique constraint, FK), FK `confmatchtype` `f` → `"match_full"`, `p` → `"match_partial"`, check `connoinherit` → `"no_inherit"`, PK/unique with `pg_index.indnkeyatts < indnatts` → `"include"`; filling `PrimaryKey.unsupported`, `ForeignKey.unsupported`, `Check.unsupported` and, for unique constraints, `Index.unsupported` **(Task-1-review I1)**; an FK or check with `convalidated = false` → `table.unsupported += "not_valid"`, so a leftover `NOT VALID` constraint is never silently adopted as applied, F06); other indexes from `pg_index` (method, parts, `DESC`, expression parts, `indpred` → `predicate`); `obj_description` comment; tablespace; `relkind = 'p'` → `options.partition` (`pg_get_partkeydef`); inheritance → `unsupported += "inheritance"`; **(Task 8 fix round 2)** a partitioned table one of whose partitions, at any depth, has a constraint (`conislocal`) or an index (no parent index) of its own → `unsupported += "partition_objects"`, and a partition's invalid index → `unsupported += "invalid_index"` (both read with `pg_partition_tree`); inbound FKs (`confrelid` = this table) → `referenced_by`; `has_rows` from `SELECT EXISTS (SELECT 1 FROM <table> LIMIT 1)` (without `ONLY`: a partitioned table holds no rows of its own and `ALTER TABLE` reaches inheritance children; `None` when row level security applies to the reading user, Task 7 report).
  - `pub(crate) fn normalize_pg_type(t: &str) -> String`: `int`/`int4` → `integer`, `int8` → `bigint`, `int2` → `smallint`, `varchar(n)` → `character varying(n)`, `char(n)` → `character(n)`, `bool` → `boolean`, `float8` → `double precision`, `float4` → `real`, `timestamptz` → `timestamp with time zone`, `timestamp` → `timestamp without time zone`, `timetz`/`time` likewise, `decimal` → `numeric`; output equals `format_type` for every alias (used for designer input too, Task 10), `numeric(p)` included (`numeric(p,0)`); a schema-qualified user type is kept as typed (Task 10 note). `load_model` reads in a transaction that pins `TimeZone = 'UTC'`, `DateStyle = 'ISO, MDY'`, `IntervalStyle = 'postgres'`, `extra_float_digits = 3` and **(Task 8 pre-review)** `standard_conforming_strings = on` with `SET LOCAL` (gone at `COMMIT`), so defaults and expressions print the same whatever the server or role settings; `search_path` stays as the connection has it. `serial`/`bigserial`/`smallserial` typed in the designer normalize to the integer type and `validate_design` (Task 8) asks for identity instead **(plan decision: identity is the modelled form)**.
  - `pub(crate) fn normalize_pg_default(expr: &str, column_type: &str) -> ColumnDefault` (`column_type` as `format_type` prints it; Task 7 fix round 1): a string literal cast to exactly the column's type, modifiers and array dimensions included (`'x'::character varying(3)` in `character varying(3)`) → `Literal { value: "x" }`; a cast without a modifier to the column's base type (`'x'::character varying` in `character varying(50)`, `'ab'::bpchar` in `character(5)`) or to `text` in a `text` / `character varying` column → `Literal` only when the column's modifier cannot change the value, decided for `character varying(n)` / `character(n)` / `bit(n)` / `bit varying(n)` lengths, `numeric(p,s)` digits and `timestamp(p)` / `time(p)` fractional seconds, never for arrays or other modified types; a plain number in a numeric column that holds it unchanged (an integer in an integer column) → `Literal`; a cast with another modifier (`'abcdef'::character varying(3)` truncates) stays `Expression` (Task 7 fix round 2); a cast to any other type stays `Expression` (`pg_get_expr` hides implicit coercions: `'ab   '::character(5)` in a `text` column trims, `'…'::timestamp without time zone` in a `timestamptz` column is read in the inserting session's time zone); everything else (`now()`, `CURRENT_TIMESTAMP`, `nextval('t_id_seq'::regclass)`) → `Expression` verbatim.
  - `PgDialect::normalize_type` = `normalize_pg_type`.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn pg_normalize_type_aliases() // each alias above → its format_type text
  #[test] fn pg_constraint_unsupported_flags() { // (Task-1-review I1)
      assert_eq!(constraint_unsupported('f', true, true, 'f', false, false), ["deferrable", "initially_deferred", "match_full"]);
      assert_eq!(constraint_unsupported('f', false, false, 'p', false, false), ["match_partial"]);
      assert_eq!(constraint_unsupported('f', false, false, 's', false, false), Vec::<String>::new()); // MATCH SIMPLE is the default
      assert_eq!(constraint_unsupported('p', false, false, ' ', false, true), ["include"]);
      assert_eq!(constraint_unsupported('c', false, false, ' ', true, false), ["no_inherit"]);
  }
  #[test] fn pg_normalize_defaults_strip_casts() {
      assert_eq!(normalize_pg_default("'it''s'::text"), ColumnDefault::Literal { value: "it's".into() });
      assert_eq!(normalize_pg_default("'new'::character varying"), ColumnDefault::Literal { value: "new".into() });
      assert_eq!(normalize_pg_default("nextval('t_id_seq'::regclass)"), ColumnDefault::Expression { sql: "nextval('t_id_seq'::regclass)".into() });
  }
  // integration, versions!(… 16, 12)
  async fn pg_load_model_reads_everything(v: &str) // identity, generated (stored), collated column, unique constraint vs unique index, partial index, FK actions, check, comment, inbound FK, has_rows
  async fn pg_load_model_partitioned_table_is_read_only_partition(v: &str)
  async fn pg_load_model_same_fingerprint_on_reload(v: &str)
  async fn pg_load_model_marks_not_valid_constraint(v: &str) // ADD CONSTRAINT fk … NOT VALID → table.unsupported contains "not_valid" (F06)
  async fn pg_load_model_marks_unmodelled_constraint_attributes(v: &str) // (Task-1-review I1) PK … INCLUDE (note) → primary_key.unsupported == ["include"]; FK … MATCH FULL DEFERRABLE INITIALLY DEFERRED → ["deferrable", "initially_deferred", "match_full"]; CHECK … NO INHERIT → ["no_inherit"]; plain FK/check → []
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-postgres model::` and `cargo test -p nc-driver-postgres --features integration --test postgres load_model -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both. Expected: PASS on 12 and 16.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-postgres && git commit -m "feat(postgres): load normalized table model"`

### Task 8: PostgreSQL `render_changes`: impact, `CONCURRENTLY`, `NOT VALID`, `lock_timeout`

**Files:**
- Create: `crates/nc-driver-postgres/src/ddl.rs` and, split as for MySQL (Task 8 pre-review), `ddl/{alter,expr,sql,state,types,validate}.rs`, `ddl/tests.rs`, `ddl/tests/{text,validate}.rs`, `ddl/snapshots/*.snap`
- Modify: `crates/nc-driver-postgres/src/{lib,dialect}.rs`, `crates/nc-driver-postgres/Cargo.toml` (dev `insta`; dev `nc-diff`, because `pg_render_create_with_fk_roundtrip` calls `diff_table`, F14), `crates/nc-core/src/ddl.rs` (`explain` `pg_*`), `ui/src/i18n/{en,vi}.json`, `crates/nc-driver-postgres/tests/postgres.rs`

**Interfaces:**
- Consumes: Task 1 types; Task 7 `normalize_pg_type`; `PgDialect::quote_ident`/`qualified`/`render_literal`.
- Produces `PgDialect::render_changes` (no `ALGORITHM` concept: `LockMode` only lifts `requires_lock`). "Rows" = `has_rows != Some(false)`. `SchemaDiff.tables` holds the altered table as loaded, for what a change alone does not tell (e.g. whether an index or check depends on a retyped column).

  | Change | SQL shape (`ALTER TABLE "s"."t" …` unless stated) | Impact | flags |
  |---|---|---|---|
  | AddColumn, no default / non-volatile default | `ADD COLUMN "c" type [NOT NULL] [DEFAULT …]` | Instant | – |
  | AddColumn with a default that calls anything but a known stable function (allow-list: `now()`, `lower()`, casts with modifiers, ..; so `random()`, `nextval()`, `gen_random_uuid()`, user functions), an identity, a stored generated column, or a type that is not built in (a domain with a constraint rewrites even without a default, probed) **(Task 8 probes)** | same | Rewrite | `requires_lock` |
  | DropColumn | `DROP COLUMN "c"` | Instant | data_loss |
  | RenameColumn | `RENAME COLUMN "a" TO "b"` | Instant | – |
  | AlterColumn type that keeps the stored values (varchar(n)→varchar(m≥n) or unbounded, varchar→text, text→unbounded varchar, numeric(p,s)→numeric or numeric(p2≥p,s), more fractional digits of timestamp/timestamptz/time, longer varbit; probed: no new `relfilenode`), `COLLATE` written again | `ALTER COLUMN "c" TYPE …` | Instant | – |
  | the same, when a check or an index expression / predicate names the column (checked or rebuilt), when an index on it must be rebuilt (partitioned table, changed collation), on a table with an exclusion constraint, or on a table the diff does not hold **(Task 8 probes)** | same | Locking | `requires_lock` |
  | AlterColumn type, other | `ALTER COLUMN "c" TYPE … [COLLATE …] USING "c"::…` (the cast names the type as the `TYPE` clause does); a column with a default gets `DROP DEFAULT` before and `SET DEFAULT` after (the old default may not cast, probed) | Rewrite | `requires_lock`, data_loss unless a known widening |
  | SET NOT NULL / DROP NOT NULL | `ALTER COLUMN "c" SET NOT NULL` / `DROP NOT NULL` | Locking / Instant | SET: `requires_lock`, data_loss |
  | SET DEFAULT / DROP DEFAULT | `ALTER COLUMN "c" SET DEFAULT …` | Instant | – |
  | Column / table comment | `COMMENT ON COLUMN "s"."t"."c" IS '…'` / `COMMENT ON TABLE …` | Instant | – |
  | AlterColumn position | not rendered: `validate_design` → `ddl.reorder_unsupported` | – | – |
  | AddIndex, rows | `CREATE [UNIQUE] INDEX CONCURRENTLY "ix" ON "s"."t" USING btree ("a" DESC)`; `cleanup = DROP INDEX CONCURRENTLY IF EXISTS "s"."ix"`; `.param("index", "ix")` (unquoted index name, F24) | InPlace | non-transactional |
  | AddIndex, empty table | `CREATE [UNIQUE] INDEX "ix" ON …` | Instant | – |
  | AddIndex `is_constraint`, rows | `CREATE UNIQUE INDEX CONCURRENTLY` (as above), then `ADD CONSTRAINT "ix" UNIQUE USING INDEX "ix"` (Instant, non-transactional, same cleanup, `params.name`); empty: `ADD CONSTRAINT "ix" UNIQUE (…)` (Instant) **(Task 8 ruling)** | – | – |
  | AddIndex, partitioned table with rows (no `CONCURRENTLY`, no `USING INDEX` there, probed) | `CREATE [UNIQUE] INDEX "ix" …` / `ADD CONSTRAINT "ix" UNIQUE (…)` | Locking | `requires_lock` |
  | DropIndex | rows: `DROP INDEX CONCURRENTLY "s"."ix"` (non-transactional, InPlace, cleanup the same with `IF EXISTS`, `params.name`), unless the table is partitioned or a later change of the table could meet the index (a dropped or retyped column, a renamed index, a new primary key): then, and on an empty table, `DROP INDEX "s"."ix"` (Instant); `is_constraint`: `DROP CONSTRAINT "ix"` (Instant) | – | unique: data_loss |
  | RenameIndex | `ALTER INDEX "s"."a" RENAME TO "b"` | Instant | – |
  | Add/Replace PK, rows | `ADD CONSTRAINT "t_pkey" PRIMARY KEY (…)` (replace: `DROP CONSTRAINT`, then add, both transactional) | Locking | `requires_lock` |
  | Add PK, empty / Drop PK | same / `DROP CONSTRAINT "t_pkey"` | Instant | – |
  | AddForeignKey / AddCheck, rows | `ADD CONSTRAINT "fk" FOREIGN KEY (…) REFERENCES "s"."r" (…) ON DELETE … ON UPDATE … NOT VALID` (Instant) + `VALIDATE CONSTRAINT "fk"` (InPlace, non-transactional, `.cleanup("ALTER TABLE \"s\".\"t\" DROP CONSTRAINT IF EXISTS \"fk\"")` so a failed VALIDATE leaves no NOT VALID constraint, F06; no `index` param) | – | – |
  | AddForeignKey / AddCheck, empty | without `NOT VALID`, one statement | Instant | – |
  | AddForeignKey, partitioned table with rows (no `NOT VALID` foreign key there, probed; a check takes `NOT VALID`) | one statement | Locking | `requires_lock` |
  | DropForeignKey / DropCheck | `DROP CONSTRAINT "x"` | Instant | – |
  | SetOption Tablespace | `SET TABLESPACE "ts"` | Rewrite (partitioned table: Instant, only future partitions, probed) | `requires_lock` |
  | CreateTable / RenameTable / DropTable | `CREATE TABLE …` / `ALTER TABLE "s"."a" RENAME TO "b"` / `DROP TABLE "s"."t"` | Instant | DropTable: data_loss |

  - `PgDialect::ddl_session_setup(opts)` = `["SET lock_timeout = '<n>s'", "SET statement_timeout = '<m>s'", "SET TimeZone = 'UTC'", "SET DateStyle = 'ISO, MDY'", "SET IntervalStyle = 'postgres'", "SET extra_float_digits = 3", "SET standard_conforming_strings = on"]`, `statement_timeout = 0` when `statement_timeout_secs` is `None`. The last five are the values Task 7's `load_model` reads under, so a default or expression re-emitted from the model means what it meant when read (Task 7 fix round 1); `standard_conforming_strings` (Task 8 pre-review) because `pg_get_expr` prints `'a\b'` under `on`, which a session with it `off` would read as an escape (covered by `pg_render_backslashes_under_old_string_syntax`). `search_path` is left as the connection gives it, as in `load_model`.
  - `PgDialect::ddl_failure`: SQLSTATE `55P03` → `LockTimeout`.
  - **Order (Task 8 ruling 4).** `render_changes` returns every transactional statement in diff order, then every non-transactional one in diff order, so the executor's `segments` are one transactional segment followed by the others. No transactional statement depends on a later one: a `DROP INDEX` a later change could meet stays transactional (above), and a foreign key to the table's own unique index built concurrently is added after it, non-transactional, with `cleanup = ALTER TABLE … DROP CONSTRAINT IF EXISTS`. Every non-transactional statement carries a cleanup. Each statement names its change in `DdlStatement::changes` (Task 8 fix round 1), so the look-ahead above does not break the mapping of statements to changes. **(Task 8 fix round 1)** One dependency rule (`State::uses`) decides every label and refusal: an index or primary key uses a column it keys on, names in an expression or predicate, or may `INCLUDE` (the model does not list INCLUDE columns); a check one it names; a foreign key its columns. A dropped column any of them uses is refused (`ddl.unknown_column`, or `ddl.unsupported_attribute` `include`); a type change that keeps the values is Locking on a partitioned table when an index keys on or includes the column. On a table with `invalid_index`, a change labelled Rewrite or a type change of a column an index uses is refused (both make the invalid index valid, probed); `not_valid` refuses only re-adding a dropped constraint's name (no rewrite, retype or `SET NOT NULL` validates one, probed). A new key, index or constraint named like another of the table in the same namespace is `ddl.duplicate_name` **(fix round 2, probed)**: indexes, including those behind a primary key or unique constraint, share one (42P07); constraints (primary key, unique, foreign key, check) another (42710); a plain index and a check may share a name. On a partitioned table with `partition_objects`, every type change is Locking and a dropped column is refused (`ddl.unsupported_attribute`); with a partition's invalid index as well, a type change is refused (it would make that index valid, probed). `serial` on an existing column is `ddl.invalid_type` too (it would render nothing). A stored generated column's type change has no `USING` (refused by the server) and is labelled like any other. Labels were checked on 12 and 16 by `pg_render_labels_match_the_server` (relfilenode, rows read in the statement's transaction, a writer with a short `lock_timeout`).
  - Change groups (`AlterTable.group`, set by nc-diff only for MySQL `AUTO_INCREMENT` keys) may render as separate statements, one per member in diff order: Postgres identity needs no key, so groups do not arise from a Postgres load_model (Task-2-review I3).
  - `PgDialect::validate_design`: `ddl.reorder_unsupported`, `ddl.invalid_type` (type list mirror), `serial` family → `ddl.invalid_type` with `data_type` so the UI suggests identity, `ddl.unsupported_attribute` for redefinitions touching `unsupported`.
  - **What Task 7's `load_model` hands over (Task 7 report).** Column `unsupported` names: `storage` (non-default `SET STORAGE`, which `ALTER COLUMN TYPE` resets), `compression` (PG 14+, also reset by `ALTER COLUMN TYPE`), `collation_schema` (a collation its bare name would not find). `Column.collation` is the bare collation name: a type change must re-emit `COLLATE "<name>"`, or the column takes the new type's default collation. Identity sequence options (`START`, `MAXVALUE`, ..) are not in the model and not flagged, since `ALTER COLUMN TYPE` and `SET GENERATED` keep them: an identity kind change must render `ALTER COLUMN "c" SET GENERATED { ALWAYS | BY DEFAULT }`, never `DROP IDENTITY` + `ADD GENERATED`. Index, primary key and unique constraint `unsupported` names beyond the brief: `include` (plain index too), `operator_class`, `collation`, `nulls_order`, `nulls_not_distinct`, `storage_parameters`, `tablespace`, `comment`, `clustered`, `replica_identity`; foreign key `set_columns` (PG 15+ `ON DELETE SET NULL (cols)`) and `comment`; check `comment`. Table `unsupported`: `partition_of`, `inheritance`, `exclusion`, `not_valid`, `invalid_index` (also a partition's), `partition_objects` (Task 8 fix round 2: a partition's own check or index, which a parent type change checks or rebuilds and a dropped column drops, probed). Check expressions, predicates, index expressions, generated expressions and defaults are `pg_get_expr` / `pg_get_indexdef` text in the non-pretty form (`(qty > 0)`).
  - **Enforcing table- and column-level `unsupported` (Ruling, carried from the Task 7 review).** nc-diff makes only primary key, index, foreign key and check elements read-only. `PgDialect::validate_design` must therefore refuse, with `ddl.unsupported_attribute`, re-emitting a column whose `unsupported` is not empty (as MySQL does), and any change that could adopt or lose a table-level entry: `not_valid`, `invalid_index`, `partition_of`, `exclusion`, `inheritance`. Identity kind changes use `SET GENERATED`. (On MySQL, `table.unsupported` is refused for `CreateTable` and also read by the renderer for `AlterTable` impact: `partitioned`, `row_format=compressed`, `key_block_size=`, in `nc-driver-mysql/src/ddl/table.rs`.)

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn pg_impact_table() // one case per row above
  #[test] fn session_setup_sets_lock_and_statement_timeout() {
      assert_eq!(PgDialect.ddl_session_setup(&opts(pg16(), 5, Some(60))), [/* the seven statements above (Task 8 ruling 1, pre-review) */]);
      assert_eq!(PgDialect.ddl_session_setup(&opts(pg16(), 5, None))[1], "SET statement_timeout = 0");
  }
  #[test] fn concurrent_index_carries_cleanup()    // transactional false, cleanup == Some("DROP INDEX CONCURRENTLY IF EXISTS \"public\".\"ix\""), params["index"] == "ix" (F24)
  #[test] fn fk_on_rows_is_not_valid_then_validate()
  #[test] fn validate_constraint_carries_cleanup()  // VALIDATE statement: cleanup == Some("ALTER TABLE \"public\".\"t\" DROP CONSTRAINT IF EXISTS \"fk\""), no params["index"] (F06)
  #[test] fn rewrite_and_locking_require_lock()     // every Rewrite/Locking statement has requires_lock
  #[test] fn render_quotes_weird_identifiers_pg()   // "OrderItems", "tên khách", "a""b"
  #[test] fn ddl_failure_maps_55p03()
  #[test] fn render_snapshots_pg_12_16()
  // integration versions!(16, 12)
  async fn pg_render_create_with_fk_roundtrip(v: &str)
  async fn pg_render_rename_keeps_data(v: &str)
  async fn pg_render_labels_match_the_server(v: &str) // Task 8 ruling 2: every change kind on a table with rows and a partitioned one
  async fn pg_render_backslashes_under_old_string_syntax(v: &str) // role with standard_conforming_strings = off
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-postgres ddl::` and `cargo test -p nc-driver-postgres --features integration --test postgres render_ -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement; explain constants + en/vi.
- [ ] **Step 4:** Run both (snapshots written with `INSTA_UPDATE=always`, read, then rerun with `INSTA_UPDATE=no`), `cargo test -p nc-app --test explain_keys_translated` and the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-driver-postgres crates/nc-core/src/ddl.rs ui/src/i18n Cargo.lock && git commit -m "feat(postgres): render changes with lock policy, concurrent indexes and not valid constraints"`

---

## Milestone D: App engine and commands

### Task 9: App: DDL gate, lock policy, settings and statement executor

**Files:**
- Create: `src-tauri/src/engine/ddl.rs`, `src-tauri/src/engine/ddl/tests.rs`, `src-tauri/src/commands/ddl.rs`
- Modify: `src-tauri/src/engine/{mod,run}.rs`, `src-tauri/src/commands/mod.rs`, `src-tauri/src/bindings.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `crates/nc-profile/src/repo/settings.rs`, `crates/nc-testkit/src/fake_driver.rs`, `ui/src/ipc/bindings.ts` (regenerated), the UI test fixtures that build a `ConfirmItem` and need `ddl: null` (F14): `ui/src/features/safety/{ConfirmDialog,useGatedCall}.test.tsx`, `ui/src/features/sql-editor/SqlEditorTab.test.tsx`, `ui/src/features/redis/{KeyHeader,Console}.test.tsx`, `ui/src/features/mongo/{DocumentDialog,IndexManager,MongoCollectionTab,MongoQueryTab}.test.tsx`, `ui/src/features/table-data/TableDataTab.test.tsx`
- Test: `src-tauri/src/engine/ddl/tests.rs`, `crates/nc-profile/src/repo/tests.rs`, `crates/nc-testkit/tests/fake_driver.rs`

**Interfaces:**
- Consumes: Task 1 `DdlStatement`, `DdlOptions`, `LockMode`, `DdlFailure`, `DangerReason::DataLoss`, `ServerVersion::parse`; Phase 2 `gated`, `Gate`, `confirm_item`, `op_token`, `bounded`, `query_timeout`, `OpenConnection.server`.
- Produces:
  - `ConfirmItem.ddl: Option<DdlItemInfo>` with `DdlItemInfo { impact: Impact, data_loss: bool, explain_key: String, params: BTreeMap<String, String> }` (`None` for SQL scripts, grid edits, Redis, Mongo).
  - `pub(super) fn ddl_gate(statements: &[DdlStatement], flavor: SqlFlavor, lexer: LexerMode, env: Environment, read_only: bool, object: &str) -> Gate`: each `sql` classified with `classify_with`; a `data_loss` statement whose kind is not already `Dangerous` becomes `Dangerous(DataLoss { object })`; items carry `ddl`.
  - `pub(super) async fn gated_with<T, F>(conn: &OpenConnection, purpose: &str, payload: &impl Serialize, gate: Gate, confirm_token: Option<String>, run: F) -> NcResult<GatedOutcome<T>>`; `gated` becomes `gate_kinds` + `gated_with` (behaviour unchanged).
  - `pub(super) fn lock_blocked(statements: &[DdlStatement], mode: LockMode) -> Option<u32>` (count of `requires_lock` statements when `mode == Safe`).
  - `Engine::gated_ddl<T, F>(&self, conn: &OpenConnection, purpose: &str, payload: &impl Serialize, statements: &[DdlStatement], lock_mode: LockMode, lexer: LexerMode, object: &str, confirm_token: Option<String>, run: F) -> NcResult<GatedOutcome<T>>`: `lock_blocked` → `Blocked { code: "ddl.lock_required" }` (no params: `GatedOutcome` stays unchanged and the UI lists the `requires_lock` statements from the preview, F16; nothing runs, no token issued); else `ddl_gate` + `gated_with`. The payload must include every statement's SQL and the lock mode.
  - `pub struct Segment { pub range: Range<usize>, pub transactional: bool }`; `pub(super) fn segments(statements: &[DdlStatement]) -> Vec<Segment>`: consecutive transactional statements form one segment; each non-transactional statement is its own segment; order kept.
  - `#[derive(Serialize, Type)] pub struct DdlApplyReport { pub executed: u32, pub total: u32, pub failure: Option<DdlFailureView>, pub warnings: Vec<IpcError>, pub applied: Option<Vec<SchemaChange>> }` (`applied` **(Task-3-rereview N1)**: the diff changes whose statements all ran, in order, found through `DdlStatement::changes` (Task 8 fix round 1); `execute_ddl` leaves it `Some(vec![])` and `apply_table_changes` (Task 10) fills it; statements of a rolled-back Postgres segment count as not run; **(Task 9 ruling)** `None` when the outcome of a statement is unknown — the connection was lost, or the client timed out, while that statement (or a Postgres `COMMIT`) ran — and the caller keeps it `None`, so the reload takes the no-log merge path; `warnings`: a cleanup that failed, which leaves the server error in `failure`); `DdlFailureView { pub statement_index: u32, pub error: IpcError, pub retry_with_lock: bool, pub original_ddl: Option<String> }`.
  - **Output settings (Task 7 fix round 1).** The apply session must run under the same `TimeZone`, `DateStyle`, `IntervalStyle`, `extra_float_digits` and `standard_conforming_strings` that Postgres `load_model` pins (`ddl_session_setup` returns them, Task 8), and must be a fresh dedicated session, never an editor session where the user may have `SET` them or `search_path`. `search_path` stays as the connection gives it, as in `load_model`.
  - **Postgres order (Task 8).** `render_changes` already puts every transactional statement before every non-transactional one; the executor runs the statements in the order given and never reorders them (a non-transactional statement may depend on the transaction, e.g. `VALIDATE` on its `ADD … NOT VALID`). **Decided (Task 9 ruling; was open after the Task 8 probe):** `CREATE INDEX CONCURRENTLY` waits for every older snapshot in the database, and that wait counts against `lock_timeout` (with 5 s it failed whenever any transaction older than 5 s was open anywhere). A statement with `no_lock_timeout` (set by the PG renderer on `CREATE` / `DROP INDEX CONCURRENTLY` and `VALIDATE CONSTRAINT`, whose `SHARE UPDATE EXCLUSIVE` lock blocks no reader or writer) runs after `SET lock_timeout = 0` and before `SET lock_timeout = '<n>s'` (the restore runs only when something runs after it on the session: the next statement, or the statement's cleanup, which may block writers and so runs under the normal timeout; a failed restore stops the apply before the next statement, with that statement as the failure). It is still bounded by the query timeout. Cost if wrong: it can wait up to the query timeout, holding off other DDL and VACUUM on the table meanwhile.
  - `Engine::execute_ddl(&self, conn: &OpenConnection, database: Option<&str>, statements: &[DdlStatement], opts: &DdlOptions) -> NcResult<DdlApplyReport>`: a dedicated session (`SessionOptions { database, read_only: config.read_only }`), `dialect.ddl_session_setup(opts)` first, then segments in order: a transactional segment of a flavor with transactional DDL (Postgres) runs between `begin`/`commit` and rolls back as a whole on error (`executed` excludes it); other statements run alone. Each statement is bounded by `query_timeout`. First failure stops everything; `ddl_failure` maps it: `AlgorithmUnsupported` → `ddl.algorithm_unsupported {statement}` with `retry_with_lock = true` and the server message as `detail`; `LockTimeout` → `ddl.table_busy {statement, secs}`; a statement with `cleanup_on_failure` runs it best-effort (unless the server error is SQLSTATE `42P07` or **(Task 8 fix round 1)** `42710`, a relation or constraint name already exists: no cleanup, which would drop the other object of that name); it reports `ddl.concurrent_index_failed {index}` only when the statement carries `params.index` (`params.index` from the statement); any other cleanup-bearing failure (e.g. a PG `VALIDATE CONSTRAINT`) keeps the server error, so no new code is needed (F06). **(Task 9)** `ddl.concurrent_index_failed` (whose text says the invalid index was dropped) needs the cleanup to have succeeded and the outcome to be known; a failed cleanup keeps the server error and adds the cleanup's error to `warnings`; an abandoned session (a statement that did not stop when cancelled) runs nothing more, no cleanup and no rollback. `statement` params are 1-based. Setup failure is an `Err`. **(Task 9 ruling) Unknown outcome:** each statement goes through Phase 2 `bounded`, so a client timeout cancels it on the server through the session's canceller (MySQL `KILL QUERY`, Postgres cancel request: the editor's cancel path) before reporting `run.timeout`; a `run.timeout` or `session.connection_lost` on a statement or on the Postgres `COMMIT` sets `applied = None` (a MySQL `ALTER` may still be running or have finished). The dedicated session is never an editor session; it uses the transactional path when its flavor is Postgres.
  - `Engine::ddl_options(&self, ctx: &EngineCtx, conn: &OpenConnection, lock_mode: LockMode) -> NcResult<DdlOptions>` (server from `conn.server`, lock timeout from the profile setting — read through `ctx.profile`, hence **(Task 9)** the `ctx` parameter —, statement timeout from `config.timeouts.query_secs`, `None` when 0 or unset).
  - `ProfileSettingsRepo::ddl_lock_timeout_secs(db) -> NcResult<u32>` (absent → 5) and `set_ddl_lock_timeout_secs(db, secs: u32) -> NcResult<()>` (outside 1–600 → `settings.invalid_lock_timeout {min: 1, max: 600}`).
  - Commands (three places): `get_ddl_settings() -> DdlSettings`, `set_ddl_settings(settings: DdlSettings) -> ()`, `DdlSettings { lock_timeout_secs: u32 }`.
  - `FakeDriver::with_model(table: Table)` (its introspector's `load_model` returns it; `set_model(&self, table)` swaps it mid-test), `with_rendered(statements: Vec<DdlStatement>)` (its dialect's `render_changes` returns them for any non-empty diff), `with_transactional_ddl(on: bool)` (connections opened afterwards speak the Postgres flavor when on, whatever the kind; the executor takes the transactional path for Postgres sessions), `fail_statement(sql: &str, err: NcError)`; `ddl_failure` maps codes `fake.algorithm` / `fake.lock_timeout`. Also (F03): `with_server(product: &str, version: &str)` (its `server_info` returns them instead of `"Fake"`/`"1.0.0"`, which `ServerVersion::parse` rejects; every FakeDriver engine test that reaches `ddl_options` — `execute_ddl`, `preview_*`, `apply_*` in Tasks 9, 10, 11, 14 — builds the fake with e.g. `.with_server("MySQL", "8.0.36")` or `.with_server("PostgreSQL", "16.4")`) and `with_ddl_setup(statements: Vec<String>)` (its dialect's `ddl_session_setup` returns them; default empty).

- [ ] **Step 1: Write failing tests** (FakeDriver)
  ```rust
  #[test] fn segments_split_around_non_transactional() // [T, T, N, T] → [(0..2,true),(2..3,false),(3..4,true)]
  #[test] fn ddl_gate_upgrades_data_loss_and_attaches_info() // "ALTER TABLE t DROP COLUMN c" data_loss in Dev → Confirm, reason data_loss, item.ddl.data_loss
  #[test] fn ddl_gate_drop_table_on_prod_types_name()        // unqualified "DROP TABLE orders" → type_name == Some("orders") (the classifier keeps qualified names; Task 11 covers the qualified case, F29)
  #[tokio::test] async fn lock_required_blocks_before_confirmation() // Prod + requires_lock + Safe → Blocked{code:"ddl.lock_required"}, executed() empty, no token pending
  #[tokio::test] async fn read_only_blocks_ddl()
  #[tokio::test] async fn mysql_like_stops_at_first_error_and_reports() // 3 non-transactional, 2nd fails → executed 1, failure.statement_index 1, 3rd never sent
  #[tokio::test] async fn transactional_segment_rolls_back()           // with_transactional_ddl; 2nd of 2 fails → executed 0, TxEvent::Rollback
  #[tokio::test] async fn algorithm_refusal_offers_retry_with_lock()    // error code ddl.algorithm_unsupported, params.statement "1", retry_with_lock
  #[tokio::test] async fn lock_timeout_maps_to_table_busy()             // params.secs == "5"
  #[tokio::test] async fn failed_statement_runs_its_cleanup()           // statement with params.index "ix": cleanup SQL in executed(); code ddl.concurrent_index_failed, params.index "ix"
  #[tokio::test] async fn failed_cleanup_statement_without_index_keeps_server_error() // cleanup set, no params.index: cleanup SQL in executed(); failure.error.code == the server error's code (F06)
  #[tokio::test] async fn setup_statements_run_first()                  // .with_ddl_setup(vec!["SET fake_lock_timeout = 5".into()]) → executed()[0] == "SET fake_lock_timeout = 5" (F03)
  #[test] fn lock_timeout_setting_defaults_and_bounds()                 // default 5; set 0 → settings.invalid_lock_timeout; set 30 → 30
  // (Task 9 rulings)
  #[tokio::test] async fn cleanup_skipped_when_the_name_exists()        // 42P07 and 42710: cleanup not sent, server error kept
  #[tokio::test] async fn unblocking_statements_run_without_lock_timeout() // SET lock_timeout = 0 / statement / SET lock_timeout = '5s'; restore before a cleanup; failed restore stops
  #[tokio::test] async fn timed_out_statement_is_cancelled_and_outcome_unknown() // query timeout: cancelled (run.timeout), applied None
  #[tokio::test] async fn statement_that_cannot_be_stopped_is_abandoned() // outcome_unknown, no cleanup, nothing after, applied None
  #[tokio::test] async fn lost_connection_makes_outcome_unknown()      // applied None
  ```
  `crates/nc-testkit/tests/fake_driver.rs` (F21): `fake_driver_scripts_ddl_hooks` covers `with_model` + `set_model` (`load_model` returns the swapped table), `with_rendered` (returned for a non-empty diff), `fail_statement`, `with_server` (`server_info` == the given product/version, and `ServerVersion::parse` accepts it) and `with_ddl_setup`.
  Existing `gated` tests, `capability_grants_only_core_dialog_and_app_commands` and `build_rs_lists_every_registered_command` stay green.
- [ ] **Step 2:** Run `cargo test -p nc-app ddl:: && cargo test -p nc-profile`. Expected: FAIL.
- [ ] **Step 3:** Implement; register the two commands; regenerate bindings (`ConfirmItem.ddl` appears; UI fixtures building `ConfirmItem` add `ddl: null`).
- [ ] **Step 4:** Run `cargo test -p nc-app -p nc-profile -p nc-testkit && pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (the full UI gate, because this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add src-tauri crates/nc-profile crates/nc-testkit ui/src && git commit -m "feat(app): ddl safety gate, lock policy and statement executor"`

### Task 10: App: table design commands and integration tests

**Files:**
- Create: `src-tauri/src/engine/table_design.rs`, `src-tauri/src/engine/table_design/tests.rs`, `src-tauri/tests/ddl_integration.rs`
- Modify: `src-tauri/Cargo.toml` (`nc-diff`), `src-tauri/src/engine/mod.rs`, `src-tauri/src/commands/ddl.rs`, `src-tauri/src/bindings.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `crates/nc-driver-{mysql,postgres}/src/lib.rs` (`Capabilities::DDL`, and their existing `driver_info` unit tests, which assert the exact capability set and `!contains(DDL)`, updated to expect `DDL`, F13), `crates/nc-testkit/src/fake_driver.rs` (`with_rendered_when_rows(statements: Vec<DdlStatement>)`: its dialect's `render_changes` returns these instead of the `with_rendered` ones when any `AlterTable.has_rows != Some(false)`, for the F04 test), `ui/src/ipc/bindings.ts`

**Interfaces:**
- Consumes: `nc_diff::{diff_table, validate_table, merge_draft}` (Tasks 2–3); dialect hooks (Tasks 5–8); Task 9 `gated_ddl`, `execute_ddl`, `ddl_options`, `DdlApplyReport`, `TokenHasher`.
- Produces (engine methods `pub`, commands thin, three-place registration):
  - `TableDesign { table: Table, fingerprint: String, server: ServerVersion, capabilities: DesignCapabilities }`.
  - `load_table_model(conn_id, table: TableRef) -> TableDesign` (missing table → `db.object_not_found`).
  - `new_table_design(conn_id, database: String, schema: Option<String>) -> TableDesign`: empty `Table` (no columns, `options` from `SchemaModel.defaults` and engine `InnoDB` on MySQL), `fingerprint = ""`.
  - `DesignRequest { table: TableRef, original: Option<Table>, draft: Table, convert_charset: Option<CharsetChoice>, lock_mode: LockMode }`. For a new table (`original = None`) the table that is checked and created is `draft.table` (the tab's `table` has an empty name until the user types one).
  - `preview_table_changes(conn_id, request: DesignRequest) -> TablePreview` with `TablePreview { statements: Vec<DdlStatement>, issues: Vec<ValidationIssue>, summary: ChangeSummary, server_fingerprint: Option<String>, preview_hash: String }`: normalizes draft types (`normalize_type`) and gives every draft index with `method: None` the engine's default (MySQL: `HASH` on MEMORY, else `BTREE`; Postgres: `btree`, Task 7: `load_model` always reports one, Task 6; `reload_table_design` does the same before `merge_draft`), loads the table and every FK-referenced table (one `load_model` with `tables`). Postgres types typed with a schema (`public.mood`) stay as typed after `normalize_pg_type`, while the server prints them without a schema that is on the search path: compare such a draft type through the server (`SELECT format_type('public.mood'::regtype, NULL)`, with the typmod from the parsed type) or accept a phantom type change for it (Task 7 fix round 1), `validate_table` + `validate_design`, `diff_table`; every `SchemaChange::AlterTable.has_rows` is then set from the table just loaded, never from `request.original` (the fingerprint ignores `has_rows`, so a table that gained rows since the designer opened must still re-render with `CONCURRENTLY` / `NOT VALID` / `requires_lock`; F04); statements are rendered only when there are no issues; `server_fingerprint` = current server table (`None` when it does not exist); `preview_hash` = `TokenHasher` over every statement's SQL and the lock mode.
  - `apply_table_changes(conn_id, request: DesignRequest, expected_fingerprint: String, preview_hash: String, confirm_token: Option<String>) -> GatedOutcome<DdlApplyReport>`, in this order: reload; `expected_fingerprint == ""` and the table exists → `ddl.table_exists`; otherwise fingerprint ≠ → `ddl.fingerprint_mismatch {table}`, and also `ddl.fingerprint_mismatch {table}` when `request.original` is `Some` and `table_fingerprint(original) != expected_fingerprint` (a stale or wrong client original, F28); issues → `ddl.validation_failed {count}`; empty diff → `ddl.no_changes`; re-render (with `has_rows` from the reloaded table, as in preview, F04); hash ≠ `preview_hash` → `ddl.preview_stale`; `gated_ddl` (purpose `"table_design"`, object = qualified table name); `execute_ddl`.
  - `reload_table_design(conn_id, table: TableRef, original: Table, draft: Table, applied: Option<Vec<SchemaChange>>) -> TableDesignReload { design: TableDesign, draft: Table, conflicts: Vec<MergeConflict> }` (`design.table` = `MergeOutcome.original`; `applied` is passed to `merge_draft` unchanged, Task-3-rereview N1).
  - **Applied log (Task-3-rereview N1; Task 8 fix round 1).** Preview and apply render the whole diff once (`render_changes` with the whole `diff.tables`); each statement names the changes it carries out in `DdlStatement::changes` (indices into `diff.changes`), which both renderers set. No prefix renders: a Postgres statement order (transactional first) and its look-ahead (`DROP INDEX` kept in the transaction when a later change meets the index) make prefixes differ from the whole. The statements, and the preview hash, are those of that render. After `execute_ddl`, `apply_table_changes` sets `report.applied` to the changes all of whose statements are among the first `report.executed` (the executor keeps the order, and a rolled-back segment counts as not run); **(Task 9 ruling)** when `execute_ddl` returned `applied: None` (a statement's outcome is unknown: lost connection or client timeout) it stays `None`, and the UI passes `None` to `reload_table_design`: the no-log merge path, as for a restored mid-apply `null`. **(Task 8 fix round 2)** A change no statement names counts as applied; only true no-ops render nothing: on MySQL never (one statement per change or group), on Postgres an `AlterColumn` that changes none of type, collation, identity, nullability, default and comment (`ddl::alter::is_no_op`; `design_issues` refuses every other attribute a draft can change), asserted by `every_statement_names_its_change`. The UI stores it in the autosaved draft (Task 15) and passes it to `reload_table_design`. **(Task-3-rereview-2 I1)** The log is only trustworthy once `apply_table_changes` has returned: while an apply is in flight the autosaved draft holds `applied: null` (unknown), never a stale `[]`, so a quit or crash mid-apply restores `null` and the reload takes the no-log path (`SwapMayHaveRun` for identical-definition swaps).
  - Both SQL drivers advertise `Capabilities::DDL` (the UI shows design menus by the `"ddl"` capability).
  - **Open (Task 6): expressions read back in the server's spelling.** MySQL 8.0 stores a check or an expression key part as it prints it (`qty > 0` reads back as ``(`qty` > 0)``), and nc-diff compares checks as written: after an apply, a check typed otherwise would be dropped and added again at every preview. Before this task starts, decide where the draft takes the server's text for a check that ran (e.g. `reload_table_design` with the applied log); Task 6's tests write checks in the server's form.
  - **Rulings at Task 10.**
    - **Token and execution bound.** `preview_hash` is `TokenHasher` over the JSON of every statement in full (SQL and every label, `changes` included), the lock mode and the target `TableRef`; the `gated_ddl` token payload holds the full statements too. `gated_ddl` and `execute_ddl` get the same statements and lock mode, and `execute_ddl` itself refuses a `requires_lock` statement in `Safe` (`ddl.lock_required`, nothing runs; defence in depth).
    - **Respelled checks (closes the open item above).** When `applied` holds every change of `diff_table(original, draft)` (`has_rows` aside), `reload_table_design` returns the server table as the design and as the draft, without conflicts. A partial apply goes through `merge_draft`: a check the log says ran is replayed and the draft takes the server's text (tested on 8.0). Limit: without a log (`None`) a check that ran respelled comes back pending with `NameTakenOnServer`.
    - **Normalization.** Preview and reload normalize the draft (types, index method `None` → engine default). A Postgres type typed with a schema keeps it: the documented phantom type change, not a `format_type` round trip.
    - **Referenced tables** in another database or schema are loaded with one `load_model` per (database, schema), so validation sees their columns (`design_create_table_with_fk_roundtrip` adds `fk_buyer` to `<db>_other.buyers` / `other.buyers`, first with a type mismatch).
    - **Apply** also answers `ddl.no_changes` when a non-empty diff renders no statement. `report.applied` keeps diff order.
    - **Designer reads are bounded by the DDL lock timeout (fix round 1).** `ModelScope` gains `lock_timeout_secs: Option<u32>` (`#[serde(default)]`; `None` keeps the old behaviour for other callers). The designer's loads (load, preview, apply, reload) pass the profile's `ddl.lock_timeout_secs`. Postgres sets the session `lock_timeout` before its read transaction and resets it at the end (an error closes the connection, `Held`); MySQL adds `lock_wait_timeout` to the reading session's `SET` (the pool resets the session). A lock wait past it makes `has_rows` `None` ("may have rows"; otherwise `None` stays for refusals only) and a structural read `ddl.table_busy {secs}` (no `statement`, `table` when known); `errors.ddl.table_busy` no longer names the statement. Timeouts and lost connections still propagate.
    - **Integration adjustments.** `pg_lock_timeout_reports_table_busy` holds `ACCESS EXCLUSIVE` (the brief's case, the reload's own reads wait too) and then `ACCESS SHARE` (only the ALTER waits); both give `ddl.table_busy {secs: 1}` within 10 s. New `mysql_lock_tables_reports_table_busy` (5.7, 8.0): another session holds `LOCK TABLES t WRITE`, same answer. `design_defaults_roundtrip_without_false_diff` applies with `AllowLocking` on Postgres (a per-row default rewrites) and checks MySQL 8.0 `(uuid())` in a new table (MySQL refuses to add such a column, error 1674); it reloads with `applied = None`, so every default must read back as typed. `mysql_respelled_check_after_apply` (8.0) covers ruling 2; adding a check needs `AllowLocking` there (MySQL copies the rows).

- [ ] **Step 1: Write failing tests**
  - Unit (FakeDriver): `preview_reports_issues_without_statements`; `preview_hash_changes_with_lock_mode`; `apply_refuses_changed_fingerprint` (`set_model` between preview and apply → `ddl.fingerprint_mismatch`, nothing executed); `apply_refuses_stale_preview`; `apply_new_table_refuses_existing_table`; `reload_merges_and_keeps_rename`; `apply_partial_failure_returns_applied_changes` (`fail_statement` on the 2nd of 3 rendered statements → `report.applied` == the first change only; Task-3-rereview N1); `reload_with_applied_log_does_not_reoffer_swap` (draft swaps two same-type columns and adds an index; the swap's statements ran, the index failed; `reload_table_design(…, Some(report.applied))` → preview has only the index statement, no conflict); `apply_on_prod_confirms_then_runs_once`; `apply_repreviews_when_table_gained_rows` (`with_rendered` + `with_rendered_when_rows`; `set_model` with `has_rows` `Some(false)` → `Some(true)` between preview and apply → `ddl.preview_stale`, `executed()` empty; F04); `apply_refuses_original_not_matching_fingerprint` (`request.original` differs from the table `expected_fingerprint` was taken from → `ddl.fingerprint_mismatch`, nothing executed; F28); `apply_unknown_outcome_keeps_applied_none` (`drop_connection_after` during the 2nd statement → `report.applied == None`; Task 9 ruling). Every FakeDriver here is built with `with_server` (Task 9, F03).
  - Integration `src-tauri/tests/ddl_integration.rs` (engine methods called directly, like `data_integration.rs`; one `versions!` macro over MySQL `"5.7"`, `"8.0"` and one over PG `"12"`, `"16"`):
    ```rust
    async fn design_create_table_with_fk_roundtrip(kind, v)      // customers via SQL; orders + FK via new_table_design/preview/apply;
                                                                 // load_table_model → diff_table(Some(&loaded), &loaded_draft_from_ui, None) empty (F22); SHOW CREATE / pg constraint has the FK
    async fn design_rename_column_keeps_data(kind, v)            // 3 rows; statement contains "RENAME COLUMN" (8.0, PG) or "CHANGE COLUMN" (5.7); same 3 values after
    async fn mysql_locking_alter_refused_then_runs_with_lock(v)  // int → bigint on a table with rows: report.failure.error.code == "ddl.algorithm_unsupported",
                                                                 // retry_with_lock, column still int; reload + preview with AllowLocking: no "ALGORITHM="; apply → bigint
    async fn pg_rewrite_blocked_by_default_then_runs_with_lock(v) // Blocked{code:"ddl.lock_required"}, still integer; AllowLocking → Done, bigint
    async fn pg_lock_timeout_reports_table_busy(v)               // set_ddl_lock_timeout_secs(1); other session holds ACCESS EXCLUSIVE; add column →
                                                                 // failure.error.code == "ddl.table_busy", params.secs == "1", returns within 10 s
    async fn design_concurrent_change_detected_and_draft_merged(kind, v) // draft renames customer_id → customer; other session adds column note;
                                                                 // apply → ddl.fingerprint_mismatch; reload_table_design → no conflicts, diff == [RenameColumn];
                                                                 // apply with new fingerprint → columns customer and note exist
    async fn mysql_partial_failure_reports_executed(v)           // add column + unique index over duplicates → executed 1, total 2, report.applied == [AddColumn];
                                                                 // reload/merge with Some(report.applied) → preview has only the index statement
    async fn mysql_swap_then_failure_is_not_reoffered(v)         // (Task-3-rereview N1) swap two varchar(50) columns + unique index over duplicates:
                                                                 // renames run, index fails; reload with report.applied → preview has only the index;
                                                                 // the columns keep their swapped names after applying it
    async fn pg_failed_concurrent_index_leaves_no_invalid_index(v) // unique index over duplicates → ddl.concurrent_index_failed;
                                                                 // SELECT count(*) FROM pg_index WHERE NOT indisvalid == 0
    async fn pg_failed_validate_leaves_no_constraint(v)          // FK over orphan rows (table has rows → NOT VALID + VALIDATE) → failure keeps the server error;
                                                                 // SELECT count(*) FROM pg_constraint WHERE conname = 'fk' == 0 (F06)
    async fn mysql_auto_increment_with_primary_key_order(v)      // table t(id int NOT NULL, x int), no PK; draft: id auto_increment + PK(id), applied with
                                                                 // LockMode::AllowLocking → succeeds (no 1075); then drop PK + auto_increment off → succeeds (F05)
    async fn design_defaults_roundtrip_without_false_diff(kind, v) // Review Focus 2 defaults, incl. 'C:\path' on MySQL 5.7 and 8.0 (rendered as _utf8mb4 X'…', F09): apply, reload → empty diff
    async fn unrelated_change_preserves_generated_and_partition(kind, v) // comment change on another column; generated expr, partition text unchanged
    ```
- [ ] **Step 2:** Run `cargo test -p nc-app table_design` and `cargo test -p nc-app --features integration --test ddl_integration -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement; register the five commands; regenerate bindings.
- [ ] **Step 4:** Run both, `cargo test -p nc-driver-mysql -p nc-driver-postgres --lib` (the updated `driver_info` tests, F13) and the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS on MySQL 5.7/8.0 and PG 12/16.
- [ ] **Step 5:** Commit: `git add src-tauri crates/nc-driver-mysql/src/lib.rs crates/nc-driver-postgres/src/lib.rs crates/nc-testkit Cargo.lock ui/src/ipc/bindings.ts && git commit -m "feat(app): table design load, preview, apply and draft reload"`

### Task 11: Database, schema, drop object and rename table operations

**Files:**
- Create: `crates/nc-driver-mysql/src/objects.rs`, `crates/nc-driver-postgres/src/objects.rs`, `src-tauri/src/engine/objects.rs`, `src-tauri/src/engine/objects/tests.rs`
- Modify: `crates/nc-core/src/{ddl,driver}.rs`, both drivers' `lib.rs`/`dialect.rs`/`introspect.rs`, `src-tauri/src/engine/mod.rs` (`mod objects;`, F14), `src-tauri/src/commands/ddl.rs`, three registration files, `src-tauri/tests/ddl_integration.rs`, `ui/src/i18n/{en,vi}.json` (explain keys), `ui/src/ipc/bindings.ts`

**Interfaces:**
- Consumes: Task 9 `gated_ddl`, `execute_ddl`; Phase 1 classifier (`DROP DATABASE` → `DropDatabase`, `DROP TABLE` → `DropTable`, PG `DROP SCHEMA` → `DropOther{schema}`).
- Produces:
  - `nc_core::ddl::ObjectOp::{CreateDatabase { name: String, charset: Option<String>, collation: Option<String>, owner: Option<String>, encoding: Option<String>, locale: Option<String>, template: Option<String> }, AlterDatabase { name: String, charset: String, collation: Option<String> }, DropDatabase { name: String }, CreateSchema { database: String, name: String }, DropSchema { database: String, name: String, cascade: bool }, DropObject { object: ObjectRef }, RenameTable { table: TableRef, new_name: String }}`.
  - `SqlDialect::render_object_op(&self, op: &ObjectOp, server: &ServerVersion) -> NcResult<Vec<DdlStatement>>` (default `db.not_implemented`). MySQL: `CREATE DATABASE \`x\` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci`; `ALTER DATABASE \`x\` CHARACTER SET … COLLATE …` (explain: only tables created later); `DROP DATABASE \`x\`` (data_loss); `DROP TABLE|VIEW|PROCEDURE|FUNCTION|TRIGGER \`db\`.\`n\``; `RENAME TABLE \`db\`.\`a\` TO \`db\`.\`b\``; schema ops → `db.not_implemented`. PG: `CREATE DATABASE "x" OWNER "r" ENCODING 'UTF8' LC_COLLATE '…' LC_CTYPE '…' TEMPLATE "template0"` (non-transactional; no `ALTER DATABASE` encoding: `AlterDatabase` → `db.not_implemented`); `DROP DATABASE "x"` (non-transactional, data_loss); `CREATE SCHEMA "s"`; `DROP SCHEMA "s"` + ` CASCADE` when asked (data_loss); `DROP FUNCTION|PROCEDURE "s"."f"(<signature>)` (signature from Task 12, plain name until then), `DROP TRIGGER "t" ON "s"."table"`, `DROP VIEW`, `DROP TABLE`; `ALTER TABLE "s"."a" RENAME TO "b"`. All `Impact::Instant`.
  - `DatabaseOptions::{MySql { charsets: Vec<CharsetInfo>, default_charset: String, default_collation: String }, Postgres { roles: Vec<String>, current_user: String, encodings: Vec<String>, templates: Vec<String>, locales: Vec<String> }}`; `CharsetInfo { name: String, default_collation: String, collations: Vec<String> }`; `SchemaIntrospector::database_options(&self) -> NcResult<DatabaseOptions>` (MySQL `information_schema.COLLATIONS` + `@@character_set_server`/`@@collation_server`; PG `pg_roles`, `pg_encoding_to_char`, `pg_database WHERE datistemplate`, `pg_collation`).
  - Commands (three places), each `-> GatedOutcome<DdlApplyReport>` with `confirm_token: Option<String>` except the first: `database_options(conn_id) -> DatabaseOptions`; `create_database(conn_id, op: ObjectOp)` (must be `CreateDatabase`, else `app.internal`); `alter_database(conn_id, name, charset, collation)`; `drop_database(conn_id, name)`; `create_schema(conn_id, database, name)`; `drop_schema(conn_id, database, name, cascade: bool)`; `drop_object(conn_id, object: ObjectRef)`; `rename_table(conn_id, table: TableRef, new_name: String)`. PG database ops run on a session of the connection's default database.
  - **Rulings at Task 11.** (codes `ddl.option_not_offered`, `ddl.system_object` added)
    - **Trust boundary.** `Engine::apply_object_op` checks `CreateDatabase` / `AlterDatabase` against the server's `database_options` before rendering (`DatabaseOptions::check`, exact match; a MySQL collation must belong to the given charset, to any charset without one; an option of the other engine is never offered): `ddl.option_not_offered {option, value}`. Identifiers via `quote_ident`, encoding and locale via `render_literal`; a MySQL charset/collation is a plain word when it is one, else quoted (`ddl::columns::word`). A Postgres `AlterDatabase` passes the check and the renderer refuses it (`db.not_implemented`).
    - **System objects.** The renderers refuse with `ddl.system_object {name}`: MySQL `mysql`, `information_schema`, `performance_schema`, `sys` (case-insensitive; also `AlterDatabase` and any `DropObject` / `RenameTable` in them); Postgres databases `template0`, `template1`, schemas `pg_catalog`, `information_schema`, `pg_toast*` (also objects in those schemas). A `DROP TABLE` that other tables' foreign keys reference is left to the server (integration case per engine: the error comes back in `report.failure`, nothing dropped).
    - **Labels.** `DROP TABLE` is `data_loss` on both engines; `DROP SCHEMA` only with `CASCADE` (without it the server refuses a non-empty schema); views, routines and triggers are not. MySQL statements are `non_transactional`; Postgres `CREATE` / `DROP DATABASE` too, the rest transactional. The MySQL `mysql_rename_table` text (shared with the designer's rename) now says views, triggers and routines naming the table break; no refusal.
    - **Gate and token.** `gated_ddl` with purpose `object_op` and the whole `ObjectOp` as payload, so a confirmation is bound to the target, the statements and the lock mode (`Safe`); `confirmation_cannot_be_replayed_on_another_target`. Database ops run on a session in no database (Postgres: the connection's default one; dropping it gives the server's "cannot drop the currently open database" in `report.failure`), schema and object ops in the database they name.
    - **FakeDriver.** `render_object_op` returns the `with_rendered` statements (`db.not_implemented` when none); `with_database_options` scripts `database_options`.
    - **Postgres `database_options`.** Roles without `pg_*`; encodings but the client-only ones (`SJIS`, `BIG5`, `GBK`, `UHC`, `GB18030`, `JOHAB`, `SHIFT_JIS_2004`; SQL has no server-encoding test); locales are libc collations' `collcollate` plus the current database's `datcollate` / `datctype`. A materialized view (listed as a view) and an overloaded routine get the server's error until Task 12.
    - **Fix round 1 (review I1, promoted M1–M4).**
      - Two `SqlConnection` hooks, defaults no-op. `check_object_op(op)` runs before rendering: MySQL asks `@@lower_case_table_names` only when `op` names a different spelling of `mysql` / `sys`. `release_for_object_op(op)` runs inside the gated future, after confirmation and right before `execute_ddl`: Postgres `MetadataPools::forget` for the database to drop, or the template to copy (`template1` when none is named). The server waits up to 5 s for the closed connections. Other sessions, editor tabs included, are left alone.
      - SQLSTATE 55006 on `DropDatabase` / `CreateDatabase` becomes `ddl.database_in_use {database}` (the server text stays in `detail`). This also covers dropping the connection's own database.
      - New names (Postgres `CREATE DATABASE`, `CREATE SCHEMA` and `RENAME TO`; MySQL `CREATE DATABASE` and `RENAME TABLE`) longer than 63 bytes on Postgres or 64 characters on MySQL give `ddl.name_too_long {name, max}`.
      - Postgres refuses every `pg_*` schema (`pg_temp_N`, `pg_toast_temp_N` included) and `information_schema`.
      - MySQL compares `mysql` and `sys` exactly in the renderer. Another spelling counts only when the server ignores case. `information_schema` and `performance_schema` are refused in any case.
      - The `mysql_drop_view` text warns that views and routines using the view break silently.
      - Integration: `pg_create_database_with_owner_and_encoding` browses the database and `template1` before dropping and copying, and checks that an open session gives `ddl.database_in_use`. `mysql_create_alter_drop_database` creates and drops `MySQL` and a 64-character Vietnamese name, and checks that 65 characters are refused.
    - **Fix round 2 (I1, data sessions).** The engine also closes its own idle table-data session (`DataState` keeps one read-only session per database) for the database to drop or the template to copy, in the same place (after confirmation, right before `execute_ddl`). The app-owned per-database caches are: the Postgres metadata pools (driver, `release_for_object_op`) and the engine's data sessions. Editor sessions are the user's and are left alone; the DDL and grid-edit sessions live for one call only; the MySQL driver's single metadata pool is not per database, and MySQL does not refuse `DROP DATABASE` for idle connections. `pg_create_database_with_owner_and_encoding` reads a table page in the target and in `template1` before the drop and the copy.

- [ ] **Step 1: Write failing tests**
  - Unit (render): `mysql_create_database_with_charset_and_collation`; `pg_create_database_owner_encoding_template_non_transactional`; `pg_drop_schema_cascade_is_data_loss`; `drop_object_renders_per_kind` (both engines, quoted names).
  - Unit (engine, FakeDriver built with `with_server`, Task 9 F03): `drop_database_on_prod_needs_typed_name` (`items[0].type_name == Some("shop")`); `drop_schema_on_prod_needs_typed_name`; `drop_view_confirms_in_dev`; `create_database_blocked_read_only`; `drop_table_on_prod_types_qualified_name` (`DropObject` of table `shop.orders` renders `` DROP TABLE `shop`.`orders` ``; `items[0].type_name == Some("shop.orders")`, the exact text the confirm dialog asks for; classifier unchanged, F29).
  - Integration (MySQL 5.7/8.0, PG 12/16): `mysql_create_alter_drop_database` (on `containers::mysql_container(v)`, never the shared `NC_TEST_MYSQL_URL` server, because it creates other databases, F23; `SHOW CREATE DATABASE` contains `utf8mb4_unicode_ci`, then `latin1`; gone after drop); `pg_create_database_with_owner_and_encoding`; `pg_create_and_drop_schema_cascade`; `drop_and_rename_table` (both engines).
- [ ] **Step 2:** Run `cargo test -p nc-driver-mysql -p nc-driver-postgres objects:: && cargo test -p nc-app objects` and the integration file. Expected: FAIL.
- [ ] **Step 3:** Implement; register the eight commands; regenerate bindings.
- [ ] **Step 4:** Run again plus `cargo test -p nc-app --test explain_keys_translated && pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (the full UI gate, because this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates src-tauri ui/src && git commit -m "feat: database, schema, drop object and rename table operations"`

### Task 12: Object identity: PG overloads, object-header parsing, signatures

**Files:**
- Modify: `crates/nc-core/src/{schema,ddl,driver}.rs`, `crates/nc-driver-postgres/src/{introspect,objects,dialect}.rs`, `crates/nc-driver-mysql/src/{introspect,objects,dialect}.rs` (`dialect.rs` holds `impl SqlDialect`, so `object_header` lands there, F14), `crates/nc-driver-postgres/tests/postgres.rs` (`pg_list_objects_lists_each_overload`, F14), both drivers' `Cargo.toml` (dev `proptest`, F27), `src-tauri/src/commands/explorer.rs` (tests), `ui/src/ipc/bindings.ts`, every UI file that builds an `ObjectRef_Serialize` literal (find them with `pnpm -C ui typecheck` after regenerating; expected in `ui/src/features/explorer/*.test.tsx` and `ui/src/app/*.test.ts`)

**Interfaces:**
- Consumes: `nc_core::sql::lexer` (comments/strings skipped), Task 7 `normalize_pg_type`.
- Produces:
  - `ObjectRef.signature: Option<String>` (`#[serde(default)]`; every existing constructor passes `None`). PG `FUNCTIONS_SQL`/`PROCEDURES_SQL` list **one row per overload** with `pg_get_function_identity_arguments(p.oid)` as `signature`; `object_ddl` with a signature returns that overload only (by `p.oid::regprocedure` match), without one the Phase 1 behaviour (all overloads). MySQL always `None`. Task 11's PG `DropObject` uses the signature.
  - `ObjectHeader { kind: ObjectKind, schema: Option<String>, name: String, signature: Option<Vec<String>>, definer: Option<String>, or_replace: bool, name_span: (usize, usize), table: Option<String> }` (`name_span`: byte range of the possibly qualified name in the statement; `signature`: normalized identity types (PG); `table`: a trigger's table).
  - `SqlDialect::object_header(&self, stmt: &str) -> NcResult<ObjectHeader>` (default `db.not_implemented`; unparseable → `ddl.object_header_unrecognized`). MySQL: `CREATE [OR REPLACE] [ALGORITHM=…] [DEFINER = user@host|CURRENT_USER] [SQL SECURITY …] VIEW|PROCEDURE|FUNCTION|TRIGGER [IF NOT EXISTS] name` (trigger table after `ON`). PG: `CREATE [OR REPLACE] [TEMP|TEMPORARY] [RECURSIVE] VIEW name`, `FUNCTION|PROCEDURE name(args)`, `[CONSTRAINT] TRIGGER name … ON table`.
  - `pub fn pg_signature_types(args: &str) -> Vec<String>` (in `nc-driver-postgres::objects`): splits on top-level commas, drops `OUT` arguments, argument names and `DEFAULT …`/`= …`, keeps `VARIADIC`, normalizes each type with `normalize_pg_type`; applied to both editor text and `ObjectRef.signature`.
  - **Implementation notes (Task 12).**
    - **Overload lookup.** `object_ddl` with a signature sends `"schema"."name"(types)` (quoted names, the `pg_signature_types` types without `VARIADIC`) as a bound value to `to_regprocedure`, plus the `prokind`; a signature that matches nothing (unknown type or schema included) or cannot be read is `db.object_not_found`. Definition text is never matched.
    - **Signature types.** Besides the brief's rules, `pg_signature_types` drops `IN` / `INOUT` (PG 14+ prints `IN` for procedure arguments), drops typmods and keeps one `[]` (a routine's identity has neither: `varchar(10)` = `character varying`, `int[][]` = `integer[]`), and spells `bpchar` `character`. Text it cannot read (unbalanced parentheses, an empty argument, `%TYPE`, any character but names, numbers and `. ( ) , [ ]`) gives the trimmed text as the only item, which no readable list equals. It is re-exported at the crate root (`objects` is private).
    - **`DropObject`.** A Postgres routine with a signature renders `DROP FUNCTION|PROCEDURE "s"."f"(<types>)` from those types (built from the tokens read, never copied text); an unreadable signature is `app.internal`.
    - **Header refusals.** Postgres: materialized and temporary views, catalog-qualified, `U&".."` and over-63-byte names, qualified trigger names, `%TYPE` arguments, a backslash in an argument's string. MySQL: executable comments, `ALGORITHM` / `SQL SECURITY` on a non-view, a backslash in the definer's strings or a `".."` name (the session's `sql_mode` is unknown), a trigger whose name and table name different databases (otherwise the trigger takes its table's database). After the name the next token must be one the grammar allows.
    - **UI.** Explorer row keys, the DDL query key, the search-cache key, the Quick Open key and the DDL tab title include the signature; an overload row and a Quick Open item show `name(arguments)`.
    - **Fix round 1.**
      - Postgres `TEMP` / `TEMPORARY` views are refused (`ddl.object_header_unrecognized`): they go to the session's `pg_temp_N`, which an unqualified name does not resolve to. The designer never edits session-temporary objects.
      - `pg_signature_types` spells types as identity prints them: interval fields dropped (`interval day to second` → `interval`), `nchar` / `national char[acter]` → `character`, `nchar varying` / `national character varying` → `character varying`. A multi-word type outside `double precision`, `character varying`, `bit varying`, `time[stamp] with[out] time zone` is unreadable, and so is an empty type (`(integer)`), so an `ObjectRef.signature` like that never names the zero-argument overload (`DropObject` → `app.internal`, `object_ddl` → `db.object_not_found`).
      - Server guard `pg_signature_types_match_server_identity` (PG 12 / 16): for each alias family the text as written and `pg_get_function_identity_arguments` give the same list. A type qualified with a schema on the search path (`public.d` where the server prints `d`) stays a non-match.
      - The `pg_drop_function` / `pg_drop_procedure` explanation's `name` is `f(<types>)` for one overload.
      - The never-panics proptests also run on `CREATE` + kind + token soup and check the span and name of what they read.

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn header_parses_quoted_and_qualified_names() // MySQL "CREATE DEFINER=`root`@`%` PROCEDURE `shop`.`do it`()" → kind Procedure, schema Some("shop"), name "do it", definer Some("`root`@`%`")
  #[test] fn header_skips_comments_and_or_replace()       // "/* x */ CREATE OR REPLACE VIEW v AS …" → or_replace
  #[test] fn pg_header_reads_signature_and_trigger_table() // "CREATE FUNCTION s.f(a int, OUT b text, VARIADIC c int[]) …" → signature == Some(vec!["integer", "VARIADIC integer[]"])
                                                          // (VARIADIC kept as a prefix, as pg_get_function_identity_arguments prints it);
                                                          // "CREATE TRIGGER trg BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.fn()" → kind Trigger, name "trg", schema Some("s"), table Some("t") (F21)
  #[test] fn pg_signature_types_normalize() {
      assert_eq!(pg_signature_types("a integer, b character varying"), pg_signature_types("int4, varchar"));
      assert_eq!(pg_signature_types("x int DEFAULT 1, OUT y text"), vec!["integer"]);
  }
  #[test] fn header_unrecognized_errors()                // "SELECT 1" → ddl.object_header_unrecognized
  // proptest (spec §16 "proptest cho parser", F27), in both drivers:
  proptest! { #[test] fn header_parser_never_panics(s in ".*") }          // object_header(&s) returns Ok or Err, never panics
  proptest! { #[test] fn header_roundtrips_quoted_names(schema in ".{1,20}", name in ".{1,20}") } // CREATE VIEW <quote_ident(schema)>.<quote_ident(name)> AS SELECT 1 → header schema/name == inputs
  proptest! { #[test] fn pg_signature_types_never_panics(s in ".*") }    // nc-driver-postgres only
  // integration versions!(16, 12)
  async fn pg_list_objects_lists_each_overload(v: &str)  // f(integer) and f(text) → two ObjectRefs, signatures "integer" / "text"; object_ddl of each returns only its own CREATE
  ```
- [ ] **Step 2:** Run `cargo test -p nc-driver-mysql -p nc-driver-postgres objects::` and `cargo test -p nc-driver-postgres --features integration --test postgres overload -- --test-threads=1`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate bindings; add `signature: null` to TS literals.
- [ ] **Step 4:** Run again plus `cargo test -p nc-app && pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (the full UI gate, because this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates src-tauri ui/src Cargo.lock && git commit -m "feat: object identity with postgres overloads and create-header parsing"`

### Task 13: Object apply plans (views, routines, triggers)

**Files:**
- Modify: `crates/nc-core/src/{ddl,driver}.rs`, `crates/nc-core/src/sql/split.rs` (+ its `sql` module re-export; F01), `crates/nc-driver-{mysql,postgres}/src/{objects,introspect,dialect}.rs` (`dialect.rs` holds `impl SqlDialect`, so `plan_object_apply` lands there, F14), `crates/nc-core/src/ddl.rs` (`explain`), `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 12 `object_header`, `pg_signature_types`, `ObjectRef.signature`.
- Produces:
  - Compound-statement-aware splitting for object edits (F01; design §6: the app sends a whole `CREATE PROCEDURE` without the user typing `DELIMITER`, but `split_with` ends MySQL statements only at `;` or a `DELIMITER` directive, and T21 templates and `SHOW CREATE` output have no `DELIMITER`): `pub fn split_object_statements(script: &str, flavor: SqlFlavor, mode: LexerMode) -> Vec<StatementSpan>` in `crates/nc-core/src/sql/split.rs`, next to `split_with`. For MySQL, when a statement starts `CREATE [OR REPLACE] [DEFINER = …] [SQL SECURITY …] PROCEDURE|FUNCTION|TRIGGER|EVENT`, it tracks `BEGIN … END` nesting (plus `CASE … END CASE`, `IF … END IF`, `LOOP … END LOOP`, `REPEAT … END REPEAT`, `WHILE … END WHILE`, labelled blocks `lbl: BEGIN … END lbl`) with the existing lexer (strings and comments skipped), so the routine body stays one statement; statements after it (`COMMENT`, `GRANT`, …) still split at `;`. Text that has `DELIMITER` lines keeps today's `split_with` behaviour. For PostgreSQL it equals `split_with` (dollar quotes already handled).
  - `ObjectEdit { original: Option<ObjectRef>, kind: ObjectKind, database: String, schema: Option<String>, text: String }` (`original = None`: "New…"; IPC type).
  - `ObjectStep::{Run { statement: DdlStatement, recreates: bool }, RequireDefiner { definer: String }, Probe { create: String, drop: String, object: String }}`; `ObjectPlan { steps: Vec<ObjectStep>, recreates: bool, identity: ObjectRef }` (`identity`: the object the plan leaves in place, filled by both drivers in every mode; fix round 5).
  - `SqlDialect::plan_object_apply(&self, edit: &ObjectEdit, statements: &[String], server: &ServerVersion, mode: LexerMode) -> NcResult<ObjectPlan>` (`mode`: the session lexer mode the caller split with) (`statements` = the editor text split by the caller with `split_object_statements` (not `split_with`, F01), so MySQL `DELIMITER` lines are already gone and each routine or trigger body, with or without `DELIMITER`, is one statement). The first statement is the object's `CREATE`; in edit mode its kind must equal `original.kind` (`ddl.object_kind_mismatch {expected, found}`) and its name `original.name` (`ddl.object_renamed {expected, found}`); further statements become `Run` steps in order and must be on the allow-list (`GRANT`, `REVOKE`, `ALTER` of the same object without a rename, PG `COMMENT ON`; anything else is `ddl.object_body_unbalanced`, see the fix-round 3 and 4 notes).
    - MySQL view (edit): `CREATE OR REPLACE VIEW` (inserted when missing).
    - MySQL routine (edit): `Probe { create: text with the name replaced by "<name>__nc_probe_<8 hex>" (same body, same DEFINER), drop: "DROP PROCEDURE|FUNCTION `db`.`<probe>`" }` (`<8 hex>` = `nc_core::ddl::probe_suffix(text: &str) -> String`, the first 8 hex chars of the SHA-256 of the edit text: deterministic, so preview, confirmation and apply carry the same probe SQL in the gate payload, F25), `Run(DROP …, recreates)`, `Run(CREATE …, recreates)`; explain `mysql_routine_recreate` (grants on the routine may be lost).
    - MySQL trigger (edit): `RequireDefiner { definer }` (header's, or `CURRENT_USER`), `Run(DROP TRIGGER …)`, `Run(CREATE TRIGGER …)`; no probe (it would fire on real data).
    - PG view/function/procedure, same signature: `CREATE OR REPLACE …` (inserted when missing). Signature changed: `Run(DROP FUNCTION|PROCEDURE "s"."f"(<original signature>))` + `Run(CREATE …)`, explain `pg_signature_changed`; PG runs both in one transaction.
    - PG trigger: server ≥ 14 → `CREATE OR REPLACE TRIGGER`; older → `DROP TRIGGER "t" ON "s"."table"` + `CREATE TRIGGER` (one transaction).
    - New mode: statements as written. PG new trigger (tab kind `Trigger`): plain `CREATE FUNCTION` statements (not `OR REPLACE`, fix round 5) may come before the `CREATE TRIGGER` (Task 21 template), each a `Run` step of the transaction; `identity` is the trigger.
  - `SchemaIntrospector::definer_allowed(&self, definer: &str) -> NcResult<bool>` (default `Ok(true)`). MySQL: `true` when `CURRENT_USER()` equals the definer (quotes and backticks normalized), or `SHOW GRANTS` holds `SUPER`, `SET_USER_ID`, `SET_ANY_DEFINER` (MySQL 8.2+/8.4) or `ALL PRIVILEGES ON *.*`.
  - **Implementation notes (Task 13).**
    - **Splitter.** Block keywords (`BEGIN`, `IF`, `CASE`, `LOOP`, `REPEAT`, `WHILE`) count only where a statement can start: not after an operator, `(`, `,`, an expression word (`SELECT`, `RETURN`, `WHERE`, `IF`, `WHEN`, `DEFAULT`, ..) or the `THEN` / `ELSE` of a CASE expression. So `IF(..)`, `REPEAT(..)`, `IF [NOT] EXISTS name` and a CASE expression (closed by a plain `END`) open no statement block, while `DECLARE .. HANDLER FOR .. BEGIN`, labels (`lbl:`) and `END lbl` work. An `END` that closes no open block of its kind, or a block still open at the end, leaves the rest of the text as one statement. The merged span reuses `split_with`'s spans (`start` of the first, `end` / `line_end` of the last).
    - **Identity.** `ObjectHeader::check_identity` (nc-core) compares kind, name, the header's schema when it has one (an unqualified name is taken to be in the original's schema / database), and a trigger's table (`ddl.object_renamed`, `expected` / `found` as `s.f` or `trg ON t` for those). Names compare exactly, so a case change is refused, except MySQL routine names, which compare ignoring ASCII case as the server does (fix round 4). `kind` params are lower-case (`procedure`).
    - **Statements added.** `DROP` statements come from the Task 11 `DropObject` renderer (driver quoting, system-object check, PG overload types from tokens); ` OR REPLACE` goes after the first token (`nc_core::ddl::insert_or_replace`); the probe name replaces the header's `name_span`, qualified with the original database. The probe base name is cut to 45 characters so the name fits 64.
    - **MySQL view.** A `DEFINER` other than `CURRENT_USER[()]` adds `RequireDefiner` before `CREATE OR REPLACE VIEW`. `definer_allowed` checked on 8.0: `SHOW GRANTS` is preparable and, for the session, lists the privileges of active roles.
    - **PG.** A constraint trigger is dropped and created on every version (PG 14+ refuses `CREATE OR REPLACE CONSTRAINT TRIGGER`). An original without a signature counts as the same signature (`OR REPLACE`). A `CREATE OR REPLACE` that changes a view's columns or a function's result type is refused by the server inside the transaction: Task 14 shows the server's message (`cannot change name of view column ..`, `cannot change return type of existing function`, with its HINT).
    - **Explain keys.** `mysql_create_object`, `mysql_replace_view`, `mysql_routine_recreate` (DROP and CREATE), `mysql_trigger_recreate` (+ `table`), `mysql_object_statement`, `pg_create_object`, `pg_replace_object`, `pg_signature_changed` (DROP: old `f(types)`, CREATE: new), `pg_trigger_recreate` (+ `table`), `pg_object_statement`; all with `params.name` (PG routines `f(types)`).
    - **Fix round 1.**
      - Splitter: inside a block, a block keyword counts only as the first token of a statement (after `;`, `BEGIN`, `LOOP`, `REPEAT`, a `lbl:` label, the `THEN` / `ELSE` of an IF or CASE statement, the `DO` of `WHILE` / MariaDB `FOR`, and a `DECLARE .. HANDLER FOR ..` condition list). `END REPEAT` (after `UNTIL cond`) is the one closer read anywhere. `NEW.end`, `SELECT start, end`, `AS end` and `SET end = ..` are names; CASE expressions are tracked per statement only to tell their `THEN` / `ELSE` from a statement's, and never close a block. A routine's parameter list is skipped. Covered by a grammar-built property test and `mysql_object_split_roundtrips_show_create_trigger` (5.7 / 8.0).
      - `split_object_statements_checked` returns `ObjectStatements { spans, balanced }`. `plan_object_apply` runs `ddl::check_plan_statements`: every `Run` / `Probe` SQL must be one balanced statement for the splitter (one span is enough when the edit's text has `DELIMITER` lines), else the new code `ddl.object_body_unbalanced` (no params; en/vi name what may follow the CREATE, fix round 3).
      - Edit mode writes the original's qualified name at `name_span` in every CREATE (MySQL `` `db`.`name` ``; PG `"s"."name"`, or for a trigger `"s"."table"` at the new `ObjectHeader::table_span`). A MySQL trigger with a qualified name resolves its unqualified table in that database (checked on 8.0). New mode keeps the text.
      - The MySQL probe CREATE drops `IF NOT EXISTS` (a leftover probe then fails the trial).
      - CARRY for Task 14: unqualified table references inside a view or routine body still resolve from the session (MySQL default database, PG `search_path`), so a MySQL object apply runs with `database = original.database`. Task 14 can call `split_object_statements_checked` to refuse an unbalanced body before the preview.
    - **Fix round 2.**
      - The body start is read from the header (`RETURNS` type and routine characteristics, `FOR EACH ROW [FOLLOWS|PRECEDES name]`, an event's first `DO`), and only the body's first token and the statement positions inside blocks count; there is no looser rule before the first block, so `SELECT 1 AS begin` opens nothing.
      - Labels may be quoted (`` `l1`: ``, `"l1":` under ANSI_QUOTES), with comments before the colon.
      - An executable comment anywhere in a compound body makes it unbalanced (the server runs text the reader cannot see).
      - A statement starting with `END` (the tail of a cut body, whatever cut it) makes the text unbalanced.
      - With `DELIMITER` lines each piece must itself be one balanced statement; `check_plan_statements(plan, flavor)` has no `DELIMITER` exemption.
    - **Fix round 3.**
      - **Interface change for Task 14:** `SqlDialect::plan_object_apply(&self, edit, statements, server, mode: LexerMode)`. `mode` is the session lexer mode the caller split `statements` with; the plan re-checks every step in that mode (`check_plan_statements(plan, flavor, mode)`), so an ANSI_QUOTES label splits and checks the same way.
      - Structural invariant, both engines, every kind, new and edit mode (`ddl::check_trailing_statements`): after the object's `CREATE`, only `GRANT`, `REVOKE`, `ALTER` of the same kind and name (MySQL view / procedure / function; PG also trigger) and PG `COMMENT ON` may follow; anything else is `ddl.object_body_unbalanced`. A cut body always leaves its closer (`END ..` / `UNTIL .. END REPEAT`) as a later statement, so every cut is refused whatever caused it. A property test cuts generated bodies at every `;` and checks the tail is refused.
      - Labels are recognised as MySQL allows them unquoted (`1a`, `$l`, `1$a`: adjacent word / number / `$` tokens, not all digits). A statement starting with `UNTIL` is a cut tail like one starting with `END`.
      - The refusal text names what may follow the CREATE; it no longer suggests `DELIMITER` lines.
    - **Fix round 4.**
      - `nc_core::ddl::unquote_ident(text, q) -> Option<String>` is the one quoted-name reader (nc-core allow-list, both drivers' headers): `None` for an unterminated or malformed name, never a byte cut. A property test runs `split_object_statements` + `plan_object_apply` (both drivers, new and edit mode, every kind) on arbitrary text with unterminated quotes and multibyte characters.
      - `check_trailing_statements(header, default_schema, rest, flavor, mode)`: an `ALTER` must name the header's object in the schema / database the `CREATE` lands in (the header's, else `default_schema`, where unqualified names resolve: the original's in edit mode, the edit's in new mode); a PG `ALTER TRIGGER` also names its table (`ON [s.]t`). `RENAME` and `SET SCHEMA` in a trailing `ALTER` are refused in both modes (they would get round `ddl.object_renamed`). MySQL routine names compare ignoring ASCII case, here and in `ObjectHeader::check_identity(original, schema, name_ignores_case)`. MySQL `ALTER [ALGORITHM = ..] [DEFINER = ..] [SQL SECURITY ..] VIEW` and PG `ALTER VIEW IF EXISTS` are read.
      - PG new mode, tab kind `Trigger`: leading `CREATE FUNCTION` statements (fix round 5: `OR REPLACE` there is refused) followed by a `CREATE TRIGGER` are `Run` steps (`pg_create_object`, `name` = the function's `f()`) before it; header, identity and allow-list are the trigger's. A function with no trigger after it stays a plain new function. PG edit mode and MySQL are unchanged.
    - **Fix round 5.**
      - `ObjectPlan::identity: ObjectRef` (`ObjectPlan::new(steps, identity)`): new mode builds it from the identity statement's header (MySQL `database` = the header's or `edit.database`; PG `schema` = the header's or `edit.schema`, `database` = `edit.database`; a trigger's table in `parent`; PG routines `signature` = the header's types joined with `", "`); edit mode is the original with the header's name (a MySQL routine's new case) and, for a changed PG overload, the new signature. Task 14's `ObjectPreview.identity` copies it.
      - PG: a trailing `ALTER FUNCTION|PROCEDURE [s.]f(args)` must name the header's overload (`signature_of(args)` = the header's types); without an argument list it passes as before.
      - PG trigger tab: only plain `CREATE FUNCTION` statements are taken before the `CREATE TRIGGER`; with `OR REPLACE` the text is `ddl.object_body_unbalanced`. The Task 21 PG trigger template is `CREATE FUNCTION s.new_trigger_fn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END; $$;` + `CREATE TRIGGER new_trigger BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.new_trigger_fn();` (placeholders from `ctx`): a name clash fails the transaction instead of replacing another trigger's function.
      - Allow-list names: a word followed by `&` (PG `U&".."`) is not a name, so it matches nothing.
      - MySQL: a trailing `ALTER [ALGORITHM = ..] DEFINER = user .. VIEW` with a user other than `CURRENT_USER` adds `RequireDefiner { definer }` before every other step (an unreadable user: `ddl.object_header_unrecognized`).

- [ ] **Step 1: Write failing tests**
  ```rust
  #[test] fn mysql_view_edit_uses_or_replace()
  #[test] fn mysql_routine_edit_probes_then_recreates() // steps: Probe{create contains "__nc_probe_" and the original DEFINER}, Run DROP (recreates), Run CREATE (recreates)
  #[test] fn mysql_trigger_edit_requires_definer_without_probe()
  #[test] fn edit_rename_is_refused()                   // ddl.object_renamed{expected:"f",found:"g"}
  #[test] fn edit_kind_change_is_refused()
  #[test] fn pg_same_signature_or_replace_and_changed_signature_drop_create()
  #[test] fn pg_trigger_or_replace_from_14()            // 13 → DROP + CREATE; 14 → OR REPLACE
  #[test] fn trailing_statements_become_run_steps()
  #[test] fn definer_matching_normalizes_quotes()       // "`app`@`%`" == "'app'@'%'" == "app@%"
  #[test] fn probe_name_is_deterministic()              // same text → same probe create/drop SQL; different text → different suffix (F25)
  // nc-core sql/split.rs (F01):
  #[test] fn split_object_keeps_mysql_compound_body_whole() // the Task 21 MySQL procedure template (BEGIN … END with ≥ 2 inner statements, no DELIMITER) → 1 statement
  #[test] fn split_object_roundtrips_show_create_procedure() // SHOW CREATE PROCEDURE-style text with nested IF … END IF / LOOP … END LOOP and a label, then "GRANT EXECUTE …;" → 2 statements, the first byte-equal to the CREATE
  #[test] fn split_object_with_delimiter_matches_split_with() // text with DELIMITER $$ … $$ → same spans as split_with
  ```
- [ ] **Step 2:** Run `cargo test -p nc-core split_object && cargo test -p nc-driver-mysql -p nc-driver-postgres objects::`. Expected: FAIL.
- [ ] **Step 3:** Implement; explain constants + en/vi.
- [ ] **Step 4:** Run again, `cargo test -p nc-app --test explain_keys_translated` and the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates ui/src/i18n && git commit -m "feat: apply plans for views, routines and triggers"`

### Task 14: App: preview and apply object DDL

**Files:**
- Modify: `src-tauri/src/engine/objects.rs`, `src-tauri/src/engine/objects/tests.rs`, `src-tauri/src/engine/ddl.rs` (the `execute_ddl` split below, F08/F14), `src-tauri/src/commands/ddl.rs`, three registration files, `src-tauri/tests/ddl_integration.rs`, `crates/nc-testkit/src/fake_driver.rs` (scripted `plan_object_apply`, `definer_allowed`), `ui/src/ipc/bindings.ts`

**Interfaces:**
- Consumes: Task 13 `ObjectEdit`, `ObjectPlan`, `plan_object_apply`, `definer_allowed`; Task 9 `gated_ddl`, `execute_ddl`, `DdlApplyReport`/`DdlFailureView`; `object_ddl`.
- Produces:
  - `preview_object_ddl(conn_id, edit: ObjectEdit) -> ObjectPreview` with `ObjectPreview { statements: Vec<DdlStatement> /*Run steps, in order*/, recreates: bool, probe: Option<String> /*the temporary probe object's name, F25*/, definer_check: Option<String>, identity: ObjectRef }`. `identity` = `ObjectPlan::identity` from `plan_object_apply` (Task 13 fix round 5), never worked out again here: the object the plan's `CREATE` leaves in place (for a PG new trigger, the `CREATE TRIGGER` after its leading functions, not the first statement); kind, database, schema, name, a trigger's table in `parent`; PG function/procedure `signature` = `pg_signature_types(args).join(", ")` (edit mode with the same overload: the original's text), else `None`; so the UI can switch a "new" tab to edit mode without parsing SQL (F17). Split uses `split_object_statements` (Task 13, F01) with the session's refreshed lexer mode.
  - Executor split (F08): Task 9's `execute_ddl` is split into `Engine::open_ddl_session(&self, conn: &OpenConnection, database: Option<&str>, opts: &DdlOptions) -> NcResult<DdlSession>` (dedicated session, `ddl_session_setup` run; setup failure is an `Err`) and `Engine::run_ddl(&self, session: &mut DdlSession, statements: &[DdlStatement], opts: &DdlOptions) -> NcResult<DdlApplyReport>` (segments, failure mapping, cleanup); `execute_ddl` = `open_ddl_session` + `run_ddl`, behaviour unchanged, Task 9's tests stay green. Object apply runs the definer check, probe and `object_ddl` read on the same `DdlSession` as its `Run` statements (so `lock_wait_timeout` holds for the probe), and maps `ddl.recreate_failed` on top of the report: no second executor.
  - `apply_object_ddl(conn_id, edit: ObjectEdit, confirm_token: Option<String>) -> GatedOutcome<DdlApplyReport>`: one `gated_ddl` over all `Run` statements (purpose `"object_ddl"`, payload = edit + statements + the probe's `create`/`drop` SQL when the plan has a `Probe`, so the confirmation token covers the probe, F25); then, before anything is sent: `RequireDefiner` → `definer_allowed` false → `Err(ddl.definer_not_allowed {definer})`; `Probe` → run `create` then `drop` on the apply session (the probe is a net no-op mandated by design §6; it is not listed in `statements`, and `object_editor.probe_note` names the temporary object, F25); a failing `create` → `Err(ddl.probe_failed {object})` with the server message as `detail` (a failing `drop` after a successful `create` is retried once and reported as a warning). When the plan recreates, the current DDL is read with `object_ddl(original)` before the first `Run`. Execution: Postgres one transaction; MySQL in order, stop on error; a `CREATE` failing after its `DROP` ran → `failure.error.code = "ddl.recreate_failed"`, `failure.original_ddl = Some(<DDL read before>)`.

- [ ] **Step 1: Write failing tests**
  - Unit (FakeDriver built with `with_server`, Task 9 F03): `definer_refused_before_any_statement` (executed() empty); `probe_failure_leaves_object_untouched`; `recreate_failure_returns_original_ddl`; `object_apply_confirms_drop_in_dev` (gate item reason `drop_other` for the recreate DROP); `preview_returns_identity_and_probe_name` (`identity` = the plan's `ObjectPlan::identity`, `probe == Some("<name>__nc_probe_<8 hex>")`, F17/F25); `probe_sql_is_in_gate_payload` (changing only the probe SQL invalidates the confirmation token, F25).
  - Integration (MySQL 5.7/8.0, PG 12/16):
    ```rust
    async fn mysql_edit_routine_with_foreign_definer_stops_before_drop(v) // on containers::mysql_container(v) (it creates user nc_low, which would leak on a shared
                                                                          // NC_TEST_MYSQL_URL server, F23); routine DEFINER=`root`@`%`; user nc_low (CREATE/ALTER ROUTINE, EXECUTE on db) edits it →
                                                                          // Err ddl.probe_failed; SHOW CREATE PROCEDURE == original
    async fn mysql_create_and_edit_multi_statement_routine(v)             // Task 21 procedure template with ≥ 2 inner statements, no DELIMITER → created as one statement;
                                                                          // Edit with the SHOW CREATE PROCEDURE text, body changed → applies; CALL returns the new result (F01)
    async fn mysql_edit_trigger_definer_not_allowed(v)                    // Err ddl.definer_not_allowed; trigger unchanged
    async fn mysql_edit_routine_recreates_without_leftover_probe(v)       // body changed; no ROUTINE_NAME LIKE '%\_\_nc\_probe\_%'
    async fn mysql_edit_view_uses_or_replace(v)
    async fn pg_edit_function_signature_change_drops_old_overload(v)      // f(int), f(text); edit f(int) → f(bigint): f(text) untouched, f(integer) gone, f(bigint) exists
    async fn pg_edit_rename_refused(v)                                    // Err ddl.object_renamed
    async fn pg_edit_trigger(v)                                           // OR REPLACE on 16, DROP + CREATE on 12; trigger fires after
    ```
- [ ] **Step 2:** Run `cargo test -p nc-app objects` and the integration file. Expected: FAIL.
- [ ] **Step 3:** Implement; register both commands; regenerate bindings.
- [ ] **Step 4:** Run again and the full UI gate `pnpm -C ui check-i18n && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (this task stages `ui/`, F10). Expected: PASS.
- [ ] **Step 5:** Commit: `git add src-tauri crates/nc-testkit ui/src/ipc/bindings.ts && git commit -m "feat(app): preview and apply view, routine and trigger ddl"`
- **Rulings at Task 14.**
  - **Restore.** When a recreate plan's `CREATE` fails after its `DROP` ran (MySQL routine or trigger; any `DROP` run outside a transaction), the apply runs the original DDL (read with `object_ddl` before the first `Run`) again at once on the same session. `ddl.recreate_failed {object, statement, restored, reason}`: `reason = restored` (back as it was), absent when the restore failed or could not be sent (both server messages in `detail`), or `drop_outcome_unknown` when the `DROP` itself timed out or lost its connection (no restore tried). `failure.original_ddl` is always set. The UI picks the sentence by `reason` (`errors.ddl.recreate_failed_<reason>`, `REASON_MESSAGES`).
  - **Name resolution.** MySQL object applies run in `original.database` (new mode: `edit.database`). A Postgres edit (new mode too, fix round 1, with `edit.schema`) runs `SELECT pg_catalog.set_config('search_path', concat_ws(', ', '"<schema>"', NULLIF(current_setting('search_path'), '')), true)` right after `BEGIN` (`DdlSession::transaction_setup`): the original's schema first, then the connection's path, for that transaction only.
  - **Where a new object landed.** After a successful new-mode apply, `object_ddl(plan.identity)` must succeed; otherwise the report carries the warning `ddl.object_not_where_expected {object}` (Postgres puts a view over a temporary table, or `pg_temp.v`, in the session's `pg_temp_N`; an unqualified name lands in the `search_path`'s first schema). Task 21 does not switch the tab to edit mode when `report.warnings` has that code.
  - **`BEGIN ATOMIC`.** A Postgres text whose plan is refused with `ddl.object_body_unbalanced` and that has a `BEGIN ATOMIC` body (outside strings and comments) gives `ddl.begin_atomic_unsupported` instead.
  - **Token.** The gate payload is (edit, the probe's `create`/`drop`, `plan.identity`); `gated_ddl` adds every `Run` statement in full, the lock mode and the lexer flags.
  - **No DROP that cannot be undone (pre-review round).** A recreate plan run without a transaction and without a probe (MySQL triggers) reads the original's `DEFINER` (`object_header` of its `object_ddl`) before anything is sent; when `definer_allowed` is false, `ddl.restore_not_possible {definer}` (en/vi), nothing runs. This also refuses a "take ownership" trigger edit by a user who could not put the original back (they can drop and create as two explicit operations). MySQL routines keep their probe, which proves the new body compiles under the same `DEFINER`. `mysql_routine_recreate` / `mysql_trigger_recreate` now say that a recreated routine loses its grants and a recreated trigger goes to the end of its `FOLLOWS`/`PRECEDES` order.
  - **Fix round 1.**
    - **Stored sql_mode (MySQL).** In edit mode, before anything is sent, a routine's or trigger's stored mode is read (`information_schema.ROUTINES.SQL_MODE` / `TRIGGERS.SQL_MODE`; no row: `db.object_not_found`) and set on the apply session (`SET @nc_sql_mode = @@SESSION.sql_mode, SESSION sql_mode = '<stored>'`). The lexer mode is refreshed after it, so the split and `plan_object_apply`'s `mode` follow it. The probe, DROP, CREATE and restore run under it, and `SET SESSION sql_mode = @nc_sql_mode` puts it back after the apply (a failure is a warning). Views store no sql_mode and run under the session's. New mode is unchanged.
    - **Postgres new mode** sets the same transaction-local `search_path` with `edit.schema` first, so an unqualified `CREATE OR REPLACE` cannot replace an object of the same name in another schema.
    - **Concurrent changes.** `ObjectEdit.original_fingerprint: Option<String>` (`#[serde(default)]`) = `nc_core::ddl::object_fingerprint(object_ddl text)` (hex SHA-256) when the tab opened the object. The command `object_edit_source(conn_id, object) -> ObjectSource { text, fingerprint }` gives both, and Tasks 15 and 21 store the fingerprint with the tab. Preview and apply recompute it from the current `object_ddl` before a session is opened, and a recreate checks it again on the text it reads after the confirmation. A mismatch gives `ddl.object_changed_on_server {object}` (en/vi); `None` skips the check.
    - **Unknown outcomes.** A `CREATE` that times out or loses its connection after its `DROP` is not restored: `recreate_failed` with `reason = create_outcome_unknown`. A trial `CREATE` of unknown outcome is followed by one `drop`; if that fails too, `ddl.probe_failed` carries `reason = outcome_unknown`, which names the possible leftover (`errors.ddl.probe_failed_outcome_unknown`).
  - **Fix round 2.**
    - **Exact names (MySQL).** The stored sql_mode and the definition are read together, on the apply session, from `SHOW CREATE TRIGGER|PROCEDURE|FUNCTION` of the exact, quoted `` `db`.`name` `` (columns `sql_mode` and the text), not from `information_schema` (whose name comparison ignores case on 5.7, where `trg` and `TRG` can coexist). The fingerprint check (MySQL routines and triggers), the restore text and the second check after confirmation use that same read; a changed stored mode at that point is `ddl.object_changed_on_server`. A hidden body is `db.server_error {reason: ddl_hidden}`, no row `db.object_not_found`. Other lookups on the path were checked exact: MySQL `object_ddl` is the same `SHOW CREATE`; PG `object_ddl` compares `name` with `=` and resolves overloads with `to_regprocedure` of the quoted name; the landing check is `object_ddl`; `definer_allowed` looks up no object.
    - **PG new mode, missing schema.** Before anything is sent, a new Postgres object whose tab names a schema not in `pg_namespace` (exact `nspname = '<schema>'`) is refused with `ddl.schema_missing {schema}` (en/vi).
    - Residual: a concurrent change after the last check and before the DROP (or the `OR REPLACE`) is not caught; that would need a server lock.
  - **Sessions.** Preview and apply each open their own DDL session to read the lexer mode the text is split in (the apply session's `sql_mode` differs from the server default); the apply plans before the gate, so a confirmation round opens one session per call. The probe and the restore run on the apply session; `definer_allowed` and `object_ddl` are introspector calls (the metadata connection, same user).

---

## Milestone E: User interface

UI tests run with `pnpm -C ui exec vitest run <path>`; every task runs the full UI gate (Global Constraints) before committing. Components keep the Phase 1 conventions: Prod border via `envStyles`, `ConnectionClosedBar`, `useErrorText`.

### Task 15: UI: `table_design` and `object_edit` tabs with autosave

**Files:**
- Create: `ui/src/features/table-design/designTabState.ts`, `ui/src/features/object-editor/objectEditState.ts` (+ tests)
- Modify: `crates/nc-profile/src/repo/tabs.rs`, `crates/nc-profile/src/repo/tests.rs`, `ui/src/app/{tabsStore.ts,TabsHost.tsx,tabActions.ts}`, `ui/src/features/sql-editor/autosave.ts`, `ui/src/ipc/bindings.ts`, `ui/src/i18n/{en,vi}.json`
- Test: `designTabState.test.ts`, `objectEditState.test.ts`, `tabsStore.test.ts`, `autosave.test.ts`

**Interfaces:**
- Consumes: Task 10 `TableDesign`, `Table`, `CharsetChoice`, `LockMode`; Task 13 `ObjectEdit` bindings.
- Produces:
  - `EditorTabKind::{TableDesign, ObjectEdit}` stored `'table_design'` / `'object_edit'` (the `kind` column is free `TEXT`: no migration).
  - `designTabState.ts`: `TableDesignState { table: TableRef; isNew: boolean; original: Table | null; draft: Table; fingerprint: string; capabilities: DesignCapabilities; convertCharset: CharsetChoice | null; lockMode: LockMode; applied: SchemaChange[] | null }` (`applied` **(Task-3-rereview N1)**: the changes of this draft that ran since `original` was read — `[]` only together with a new `original`: a fresh load, a new table, or after a reload/merge; extended with `DdlApplyReport.applied` after a partial or full apply, never reset by the report itself **(Task 15 review I1)**; autosaved with the rest; a state saved before the field existed parses with `null`, which `reload_table_design` passes as `None`; **(Task-3-rereview-2 I1)** `null` is also what the state holds while an apply is in flight — set before `apply_table_changes` is called and autosaved, replaced by the real log only when the call returns, success or failure — so a restore after a quit or crash mid-apply takes the no-log path; **(Task 9 ruling)** it is also `null` after a report whose `applied` is `null` — a statement's outcome unknown — until the next reload) (binding types; use the `_Serialize` variant wherever specta emits one, i.e. what Rust sends, and pass it back unchanged); `serializeDesignState(s): string`; `parseDesignState(text: string): TableDesignState | null` (broken JSON or missing fields → `null`, never throws).
  - `objectEditState.ts`: `ObjectEditState { mode: "new" | "edit"; edit: ObjectEdit_Serialize }`; `serializeObjectEdit` / `parseObjectEdit`. `edit.original_fingerprint` is saved and restored with the tab (Task 14 fix round 1; a draft without it parses as `null`, which skips the server's change check).
  - `TabKind` adds `"table_design" | "object_edit"`; `Tab` gains `design?: TableDesignState`, `objectEdit?: ObjectEditState`, `designStale?: "dropped" | "renamed"`, `restored?: boolean` (set by restore, cleared after the first reload). `existing()` reuses a `table_design` tab per (connection, table) when not `isNew`, and an `object_edit` tab per original object in edit mode.
  - `tabActions.ts`: `openTableDesignTab(t, connId, design: TableDesignState): string`, `openObjectEditTab(t, connId, state: ObjectEditState): string` (titles `table_design.tab_title` / `table_design.new_tab_title` / `object_editor.tab_title` / `object_editor.new_tab_title`, the last for a new object, which has no name).
  - `designTabState.ts` transitions, the only writers of `applied` (Task 19): `before = state.applied`; `beginApply(state)`, update the tab, `await flushTabs()` (the autosave is otherwise up to 3 s away; it resolves `false` when the save failed, see Task 19), then call; `finishApply(state, before, report)` with `report: null` when the call ran nothing (error, blocked, confirmation needed); `afterReload(state, reload)`.
  - `autosave.ts` stores both kinds (`content` = the serialized state, `database` = its database) and restores them (`restored: true`); `TabsHost` mounts placeholders replaced in Tasks 17 and 21.
  - **(Task 15 pre-review)** Autosave never deletes a stored row it did not load: unreadable rows are listed in `useTabs().unreadable`, sent as `save_tabs(tabs, keep)` and left untouched by `TabRepo::save_all`; `TabsHost` shows how many. Nothing discards them yet (Task 22).

- [ ] **Step 1: Write failing tests:** Rust `tabs_roundtrip_table_design_and_object_edit_kinds`; vitest `designTabState_roundtrip_and_tolerates_garbage` (also: `applied` round-trips; a state without it parses with `applied: null`, Task-3-rereview N1), `autosave_restores_null_applied_saved_mid_apply` (a state autosaved while an apply is in flight restores with `applied: null`, not `[]`; Task-3-rereview-2 I1), `objectEditState_roundtrip`, `tabsStore_reuses_design_tab_per_table_but_not_new_tables`, `autosave_persists_and_restores_design_and_object_tabs` (restored tab has `restored: true`).
- [ ] **Step 2:** Run `cargo test -p nc-profile && pnpm -C ui exec vitest run src/features/table-design src/features/object-editor src/app src/features/sql-editor`. Expected: FAIL.
- [ ] **Step 3:** Implement; regenerate bindings.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add crates/nc-profile ui/src && git commit -m "feat(ui): table design and object editor tab kinds with autosave"`

### Task 16: UI: designer draft model

**Files:**
- Create: `ui/src/features/table-design/{designModel,typeSuggestions}.ts` (+ tests)

**Interfaces:**
- Consumes: Task 15 `TableDesignState`; bindings `Table`, `Column`, `Index`, `ForeignKey`, `Check`, `ValidationIssue`.
- Produces (pure functions, each returning a new draft):
  - `newElementId(): string` (`crypto.randomUUID()` without dashes, same form as `ElementId::new`).
  - `addColumn(draft, afterId?: string): { draft; id }` (name `""`, type `""`, nullable true); `updateColumn(draft, id, patch: Partial<Column>)`; `moveColumn(draft, id, dir: "up" | "down")`; `removeColumn(draft, id)` (references in indexes/FKs are left for validation to flag); same `add/update/remove` trio for `Index`, `ForeignKey`, `Check`; `setOptions(draft, patch: Partial<TableOptions>)`; `resetDraft(state): TableDesignState` (draft = original).
  - `elementMarks(original: Table | null, draft: Table): Map<string, "new" | "renamed" | "changed">` and `removedElements(original, draft): { kind; id; name }[]` (UI shows them with "Undo remove"); `restoreElement(state, kind, id)`.
  - `issuesByElement(issues: ValidationIssue[]): Map<string, ValidationIssue[]>` (key `"<id>:<field>"`, and `"table"` for issues without element).
  - `typeSuggestions(kind: DataSourceKind): string[]` (MySQL / PG lists mirroring the drivers' type lists) and `isReadOnlyColumn(c: Column): boolean` (`generated` set). The mirror is a data list across two languages with no shared runtime, and Rust `validate_design` stays authoritative: not duplicated logic, reviewers do not flag it (F26).

**(Task 16 amendments)** Also produces `isReadOnly(element)` (`unsupported` non-empty; only the update helpers return the draft unchanged for such an element: removing and restoring it loses no attribute and the backend allows it) and `checksMentioningColumn(draft, oldName): Check[]` (Task 17 warns; CHECK text is never rewritten). `updateColumn` carries a new name into the primary key, index parts, FK columns and self-FK `ref_columns`, so **the UI commits a column name on blur/Enter, not per keystroke**; it refuses a rename that would leave two columns sharing a name that keys use, or a key column with an empty name. `restoreElement` restores keys under the current column names. `resetDraft` also clears `convertCharset`. `setPrimaryKey(draft, columnIds | null)` and `togglePrimaryKeyColumn(draft, columnId)` edit the primary key: they keep the id of an existing key, clear it when no column is left, leave a read-only key unchanged and refuse to add a column without a name of its own (empty or duplicated). A cleared and re-created key has a new id.

- [ ] **Step 1: Write failing tests:** `addColumn_after_id_inserts_in_place`; `moveColumn_up_down_clamps`; `rename_marks_renamed_not_new`; `remove_then_restore_keeps_original_id`; `issuesByElement_groups_by_field`; `typeSuggestions_differ_per_engine`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/table-design`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src/features/table-design && git commit -m "feat(ui): table designer draft model"`

### Task 17: UI: table designer tab: columns grid, live preview, summary bar

**Files:**
- Create: `ui/src/features/table-design/{TableDesignTab,ColumnsGrid,SummaryBar}.tsx`, `ui/src/features/table-design/queries.ts` (+ tests)
- Modify: `ui/src/app/{TabsHost.tsx,tabsStore.ts}`, `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 16 model; Task 10 `preview_table_changes`, `TablePreview`; Task 15 tab state; `useConnections`, `envStyles`, `EnvBadge`.
- Produces:
  - `queries.ts`: `usePreview(connId, request: DesignRequest | null)` (TanStack Query keyed by the request JSON, request debounced **400 ms**, previous data kept while refetching); `designRequest(state): DesignRequest`.
  - `TableDesignTab`: header `t("table_design.title", { name })` + env badge (design §5 sketch); sub-tabs Columns / Indexes / Foreign keys / Checks / Options / DDL preview (Tasks 18–19 fill the others); table-name input for new tables; read-only banner and disabled editing on a read-only connection (`errors.safety.read_only_blocked`); `SummaryBar`; buttons "Discard changes" (`resetDraft`) and "Preview & apply" (switches to the DDL preview sub-tab). Every draft change goes through `useTabs.update(tab.id, { design })`, so autosave persists it.
  - `ColumnsGrid`: an HTML `<table>` with inputs **(plan decision: tables have tens of columns; native inputs give per-cell validation, keyboard editing and E2E-friendly selectors, which the canvas grid does not)**: `#`, name, type (input + `datalist` from `typeSuggestions`), nullable, default (value + "expression" toggle), auto-increment (MySQL) / identity (PG), key (PK toggle, `togglePrimaryKeyColumn`), comment, mark (`table_design.mark.new` / `renamed` / `changed`); generated columns read-only with `table_design.read_only_generated`; `aria-invalid` + message from `issuesByElement`; toolbar Add / ↑ / ↓ / Remove; ↑/↓ disabled on PG with tooltip `table_design.reorder_unsupported_pg`; removed columns listed under the grid with "Undo remove". **(Task 16)** Column names are committed on blur or Enter, not on every keystroke (`updateColumn` carries each committed name into the keys).
  - **(Task 17 fix round 1)** `TableDesignState.expressionDefaults?: string[]` (autosaved) keeps the "expression" toggle of columns with no default, so an emptied expression is typed again as an expression, never as a string literal; `resetDraft` clears it.
  - `SummaryBar`: `table_design.summary` (statements), `table_design.summary_rewrite` (rewrite + locking), `table_design.summary_data_loss`, `table_design.summary_lock` (requires_lock) from `TablePreview.summary`; issues count when validation fails.

- [ ] **Step 1: Write failing tests:** `ColumnsGrid_edits_name_type_null_default`; `ColumnsGrid_shows_issue_on_cell` (preview issue `ddl.duplicate_name` on `<id>:name` → that input `aria-invalid="true"` and the translated text); `ColumnsGrid_pg_hides_reorder_with_reason`; `ColumnsGrid_generated_column_read_only`; `TableDesignTab_debounces_preview_and_shows_summary` (fake timers: 3 edits within 400 ms → one `previewTableChanges` call; summary "3 changes · 1 rewrites or locks the table · 0 data loss" — the count is rewrite + locking, so the text names both); `TableDesignTab_read_only_connection_disables_editing`; `discard_restores_original`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/table-design`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): table designer columns grid with live preview and summary"`

### Task 18: UI: indexes, foreign keys, checks and options sub-tabs

**Files:**
- Create: `ui/src/features/table-design/{IndexesPanel,ForeignKeysPanel,ChecksPanel,OptionsPanel,ConvertCharsetDialog}.tsx` (+ tests)
- Modify: `ui/src/features/table-design/TableDesignTab.tsx`, `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 16 model; Task 17 tab; Task 11 `database_options`; Phase 1 `list_objects` (tables), `list_columns`.
- Produces:
  - `IndexesPanel`: rows name, columns (multi-select of draft columns, order, MySQL prefix length, DESC), unique, method (MySQL BTREE/HASH/FULLTEXT/SPATIAL; PG btree/hash/gin/gist/brin); indexes with `predicate`/`unsupported` read-only with reason.
  - `ForeignKeysPanel`: name, columns, referenced table (tables of the same database/schema from `list_objects`), referenced columns (`list_columns`), ON DELETE / ON UPDATE selects (`FkAction`); inbound FKs listed read-only ("Referenced by").
  - `ChecksPanel`: name + expression; disabled with `table_design.checks_unsupported` when `capabilities.checks` is false.
  - `OptionsPanel`: MySQL engine (InnoDB, MyISAM, MEMORY, ARCHIVE + current), default charset / collation (from `database_options`, hint `table_design.default_charset_hint`: affects only columns created later), comment, auto-increment; button "Convert data to charset…" opens `ConvertCharsetDialog` (charset + collation → `state.convertCharset`; the preview statement's `params.columns` listed in the dialog after preview); PG comment and tablespace; partition shown read-only.

- [ ] **Step 1: Write failing tests:** `IndexesPanel_adds_unique_index_on_two_columns`; `ForeignKeysPanel_picks_table_and_columns_and_actions`; `ForeignKeysPanel_lists_inbound_read_only`; `ChecksPanel_disabled_on_mysql_57`; `OptionsPanel_default_charset_vs_convert` (changing the select sets `options.charset`; the dialog sets `convertCharset` and not `options`).
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/table-design`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): designer indexes, foreign keys, checks and table options"`

  - **Fix round 1 (review I1, I2).**
    - **Charset names.** MySQL `database_options` returns charsets, collations and the server defaults in the model's form (`utf8mb3`, `utf8mb3_*`), so the UI compares names as they come. `render_object_op` (and the drop inside `plan_object_apply`) writes them as the server knows them (`utf8` before 8.0.30).
    - **Conversion and defaults.** The dialog prefills charset and collation from the draft's defaults. While `convertCharset` is set, the Options defaults show the conversion's values, disabled, with a note; `options` is not changed. The dialog warns about edited column charsets or collations and about an edited table default the conversion overrides. It says all existing character columns are converted and that `params.columns` are those whose own collation is reset.

### Task 19: UI: DDL preview, apply flow, conflicts and lock-timeout setting

**Files:**
- Create: `ui/src/features/table-design/{PreviewPanel,ConflictsPanel}.tsx`, `ui/src/features/table-design/useApplyDesign.ts` (+ tests)
- Modify: `ui/src/features/table-design/TableDesignTab.tsx`, `ui/src/features/safety/ConfirmDialog.tsx` (+ test), `ui/src/app/SettingsDialog.tsx` (+ test), `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 10 `apply_table_changes`, `reload_table_design`, `load_table_model`; Task 9 `DdlApplyReport`, `ConfirmItem.ddl`, `get_ddl_settings`/`set_ddl_settings`; Phase 2 `useGatedCall`, `GatedCallHost`; `openQueryTab`.
- Produces:
  - `PreviewPanel`: statements in execution order, each with an Impact badge (`ddl.impact.*`), red `ddl.data_loss` badge, `table_design.needs_lock` marker, `t("ddl.explain." + explain_key, params)`; read-only; "Open in editor" → `openQueryTab(t, connId, database, statements joined with ";\n" + ";")` (a plain SQL tab, editor gate applies); "Apply" button.
  - `ConfirmDialog`: an item with `ddl` shows its Impact badge and explanation; any `data_loss` item shows the red banner `safety.confirm.data_loss_banner` in every environment.
  - `useApplyDesign(tab)`: `apply()` → `useGatedCall(apply_table_changes …)` with `expected_fingerprint = state.fingerprint` and the last `preview_hash`; outcomes:
    - `blocked` `ddl.lock_required` → dialog `table_design.lock_required` listing the `requires_lock` statements with "Run with lock" (sets `lockMode: "allow_locking"`, the preview re-renders, the user applies again through the gate) and "Cancel";
    - report with `failure.retry_with_lock` (`ddl.algorithm_unsupported`) → message + "Run again with lock" (reload + merge, `lockMode: "allow_locking"`, back to the preview);
    - `ddl.table_busy` → message `errors.ddl.table_busy` with `secs`;
    - `failure` with `report.executed > 0` (partial; not the failing statement index, because a rolled-back PG segment reports `executed = 0` with a failing index > 0, F19) → banner `table_design.partially_applied` (`executed`/`total`), automatic reload + merge, preview from scratch;
    - error `ddl.fingerprint_mismatch` → banner `table_design.changed_on_server` + "Reload" → `reload_table_design`; `ddl.preview_stale` → silent re-preview;
    - success → `load_table_model` replaces original and draft, `lockMode` back to `safe`, explorer queries of the connection invalidated.
  - `ConflictsPanel`: one row per `MergeConflict` (`table_design.conflict.removed_on_server` / `changed_on_server` / `name_taken` / `swap_may_have_run`), "Use mine" for `ChangedOnServer` (restores that field's value from the pre-merge draft the tab still holds, matched by (element id, field); `draft_value: String` is for display only, since it cannot faithfully restore `nullable`, `default`, column lists or FK actions, F20), "Dismiss". **(Task-3-rereview N1)** `SwapMayHaveRun` rows (one per member of a swap) explain `table_design.conflict.swap_may_have_run` ("this rename swap may already have run; the server looks the same either way") with two actions on the whole swap: "Keep pending" (`table_design.conflict.keep_pending`: dismisses the rows, the renames stay in the draft) and "Drop it" (`table_design.conflict.drop_swap`: sets those elements' names back to the reloaded table's, so the diff no longer renames them). While such a row is open, "Apply" is disabled. All strings exist in en and vi.
  - After every `apply_table_changes` report, the tab extends `design.applied` with `report.applied`, on a partial and on a full success alike (`finishApply`; a `null` log stays `null`); it becomes `[]` only together with the new `original`, from the reload's result (`afterReload`), so a crash or a failed reload keeps a log that matches the old original **(Task 15 review I1)**; **(Task 9 ruling)** a report with `applied: null` (a statement's outcome unknown: lost connection or client timeout) sets `design.applied = null`, so the reload that follows takes the no-log merge path, as a restored mid-apply `null` does; every reload passes `design.applied` to `reload_table_design` and resets it to `[]` only when the result arrives, with its `original` (Task-3-rereview N1). **(Task-3-rereview-2 I1)** Before calling `apply_table_changes` the tab sets `design.applied = null` (autosaved); it writes the real log only when the call returns (a report, or an error before anything ran → the previous log), so an interrupted apply restores `null` and the reload treats it as unknown. Column swaps can also show `SwapMayHaveRun` rows.
  - Restore: a tab with `restored: true` calls `reload_table_design` once its connection is open; `db.object_not_found` → notice `table_design.table_gone` with "Close" and "Keep as new table" (`isNew: true`, `original: null`, `fingerprint: ""`). A tab with `designStale` shows `table_design.stale_dropped` / `stale_renamed` with "Reload" / "Close".
  - `SettingsDialog`: number field `settings.ddl_lock_timeout` (1–600 s) via `get_ddl_settings` / `set_ddl_settings`.

**(Task 15 pre-review) Apply and the autosave:** call `beginApply`, update the tab, then `await flushTabs()`. When it resolves `false` (the in-flight state is not stored), still allow the apply, but warn that a crash during it could not be recovered precisely (en/vi).

- [ ] **Step 1: Write failing tests:** `PreviewPanel_lists_statements_with_badges_and_explanations`; `PreviewPanel_open_in_editor_opens_sql_tab`; `ConfirmDialog_data_loss_banner_in_dev`; `apply_lock_required_offers_run_with_lock` (second preview has `lock_mode: "allow_locking"`); `apply_algorithm_refused_offers_retry_and_reloads`; `apply_fingerprint_mismatch_reload_shows_conflicts`; `conflict_use_mine_restores_draft_value` (a `ChangedOnServer` on `nullable` restores the pre-merge boolean, F20); `conflict_swap_may_have_run_blocks_apply_until_resolved` ("Apply" disabled until "Keep pending"; Task-3-rereview N1); `conflict_drop_swap_restores_server_names` (after "Drop it" the draft names equal the reloaded table's and the rows are gone); `partial_failure_passes_applied_log_to_reload` (`reload_table_design` called with the report's `applied`; afterwards `design.applied` is `[]`); `apply_in_flight_autosaves_null_applied` (while the `apply_table_changes` promise is pending the autosaved state has `applied: null`; after it resolves with a partial report, `applied` equals the report's; Task-3-rereview-2 I1); `restored_mid_apply_tab_reloads_without_log` (a restored state with `applied: null` calls `reload_table_design` with `applied: null`); `unknown_outcome_report_reloads_without_log` (a report with `applied: null` → `reload_table_design` called with `applied: null`; Task 9 ruling); `partial_failure_reloads_and_repreviews`; `rolled_back_failure_is_not_partial` (`executed: 0`, `failure.statement_index: 1` → no `partially_applied` banner, F19); `restored_design_tab_merges_on_open`; `restored_design_tab_for_dropped_table_shows_notice`; `SettingsDialog_saves_lock_timeout`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/table-design src/features/safety src/app`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): ddl preview, gated apply, lock retry, conflicts and lock timeout setting"`

- **Notes at Task 19.**
  - `ddl.lock_required` arrives as the gate's `blocked` outcome; `useApplyDesign` turns it into its own dialog (the shared `useGatedCall` is unchanged), every other `blocked` keeps the generic dialog.
  - "Run again with lock": the refused statement (matched by its SQL without `ALGORITHM`/`LOCK`) is marked Locking with `ddl.refused_online` instead of the predicted label and explanation, whatever the renderer predicted (Task 5 ruling), in the preview and in that apply's ConfirmDialog item (`ConfirmItem.refusedOnline`). The marker lives in the hook until an apply succeeds; starting or cancelling an apply keeps it (Task 19 review I1).
  - A new table (no original) after a partial or interrupted first apply: `load_table_model` of the draft's table; not found → nothing ran, the draft stays new with `applied: []`; found → that table, under the ids of the draft's elements of the same name (`withDraftIds`), is the original for `reload_table_design` with `applied: []` (it was read after the apply, so nothing ran since; the created table's own ids would make the merge read every element as dropped and added).
  - A partial apply whose log holds `RenameTable` reloads under the new name. `convertCharset` is cleared only when the log holds `ConvertCharset` (or by the user): after a reload without a log it is kept, since re-offering it is visible and gated (Task 19 review M2).
  - **(Task 19 review C1)** While a reload's merge reports `SwapMayHaveRun`, `afterReload` keeps the log `null`, so every later reload (Reload, Run again with lock, stale Reload, a restart) takes the no-log path and raises the rows again. "Keep pending" and "Drop it" (`resolveSwaps`) are the only writes of `[]` then. Apply is disabled whenever `design.applied === null`; a `table_design.log_unknown` banner offers Reload (also after a failed restored reload). Banner actions are disabled while the tab is busy, and a reload does not start while one runs.
  - A new table read as created: a primary key the draft left unnamed takes the server's name (PostgreSQL `<t>_pkey`), so no needless key replacement is offered (review M1). Limits: an element, or the table, renamed in a restored tab before its reload does not match by name (an element shows as drop + add; a renamed table is not found, so the draft stays new).
  - Apply is also disabled while the preview's `server_fingerprint` differs from the state's (banner `table_design.changed_on_server` + "Reload", before any apply; Task 17).
  - `nc-diff` `merge_draft`: a `ConvertCharset` in the log is replayed on the original as the renderers model it (columns lose their own charset and collation) and on the draft too (the conversion is not part of it), so a partial apply in which CONVERT ran re-offers neither the old default nor the columns' collations, and raises no collation conflict (Task 18 re-review).
  - `ddl.unsupported_attribute`: `errors.ddl.unsupported_attribute_<attribute>` for the attributes the drivers emit (what to change), else `errors.ddl.unsupported_attribute_<index|foreign_key|check|primary_key|table>` by the param that names the element, else the column sentence. Attribute sentences use only `column`, `attribute` and `element` (the UI's name of the element, whatever its kind), so a PostgreSQL INCLUDE primary key shows no placeholder (review M8); the `nc_core::codes` doc names the kind params.
  - The ConfirmDialog of a gated call whose items carry `ddl` calls them statements, not operations.

### Task 20: UI: explorer menus and database/schema/table dialogs

**Files:**
- Create: `ui/src/features/explorer/schemaActions.ts`, `ui/src/features/explorer/dialogs/{CreateDatabaseDialog,AlterDatabaseDialog,CreateSchemaDialog,DropSchemaDialog,RenameTableDialog}.tsx` (+ tests)
- Modify: `ui/src/features/explorer/ObjectTree.tsx`, `ui/src/features/explorer/ObjectTree.test.tsx`, `ui/src/features/connections/ConnectionTree.tsx` (connection node menu), `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 10 `load_table_model`, `new_table_design`; Task 11 commands and `database_options`; Task 15 `openTableDesignTab`, `Tab.designStale`; `useGatedCall`; `explorerKeys`; driver capability `"ddl"`.
- Produces:
  - `schemaActions.ts`: `designTable(t, connId, table)`, `newTable(t, connId, database, schema)`, `dropObject(conn, obj)`, `renameTable(conn, table, newName)`, `markDesignTabsStale(connId, table, why)`; each successful change invalidates `explorerKeys.connection(connId)`; drop/rename of a table marks its `table_design` tab stale.
  - Menus (only when the driver lists `"ddl"`): table → "Design table", "Rename table…", "Drop table…"; MySQL database, PG schema and the Tables group → "New table"; connection node → "New database…"; MySQL database → "Edit database…", "Drop database…"; PG database → "New schema…", "Drop database…"; PG schema → "Drop schema…".
  - Dialogs: `CreateDatabaseDialog` (MySQL: name, charset, collation filtered by charset; PG: name, owner (default current user), encoding, template, locale; locale fields only when templates are listed), `AlterDatabaseDialog` (charset/collation, warning `schema_dialogs.alter_database_hint`: affects only tables created later), `CreateSchemaDialog`, `DropSchemaDialog` (checkbox CASCADE with warning `schema_dialogs.cascade_warning` shown in red when checked), `RenameTableDialog`. All submit through `useGatedCall` (gate dialog types the name on Prod for drops).

- [ ] **Step 1: Write failing tests:** `ObjectTree_table_menu_has_design_rename_drop`; `ObjectTree_hides_ddl_menus_without_capability` (Redis/Mongo and a driver without `"ddl"`); `CreateDatabaseDialog_mysql_filters_collations_by_charset`; `CreateDatabaseDialog_pg_owner_encoding_template`; `DropSchemaDialog_cascade_is_explicit`; `drop_table_marks_design_tab_stale_and_refreshes_tree`; `rename_table_dialog_calls_rename_table`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/explorer src/features/connections`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): explorer menus for table design and database, schema, table dialogs"`

**Notes at Task 20 (for Task 21 and review):** `dropObject(client, connection, obj)` and `dropDatabase` take the `QueryClient` first, run the gate through `gatedCall` (the non-hook form of `useGatedCall`) and show their own errors. Function and procedure nodes already have "Drop name(signature)…"; Task 21 extends that branch of `DdlMenuItems` (Edit, view and trigger Drop) instead of adding a second item. On a read-only connection the items show and the gate blocks them. The gate confirms a rename only on Prod, so `RenameTableDialog` itself warns on MySQL, in every environment. A dropped database or schema also sets `designStale: "dropped"` on the `object_edit` tabs inside it: Task 21 must show it in `ObjectEditorTab`.

**Notes at Task 20 fix round 1:** while an explorer dialog's submit is pending it cannot be closed (Cancel and X disabled, Escape and outside clicks ignored; `DialogContent` gained `closeDisabled`), and the result touches only that dialog; a refusal of a replaced dialog opens the error dialog. Deferred Task 20 review Minors: after an explorer rename the designer shows both the "changed on the server" and "renamed" banners (reloading from the first leaves the second); a new-table tab inside a dropped database or schema says the table was dropped.

### Task 21: UI: object editor tab with templates

**Files:**
- Create: `ui/src/features/object-editor/{ObjectEditorTab.tsx,objectTemplates.ts,queries.ts}` (+ tests)
- Modify: `ui/src/app/TabsHost.tsx`, `ui/src/features/explorer/ObjectTree.tsx`, `ui/src/features/explorer/ObjectTree.test.tsx` (`ObjectTree_group_new_opens_template_tab`, `ObjectTree_pg_overloads_show_signature`, F14), `ui/src/features/explorer/objectKindIcon.tsx` (overload label), `ui/src/i18n/{en,vi}.json`

**Interfaces:**
- Consumes: Task 14 `preview_object_ddl` (`ObjectPreview.identity`, `ObjectPreview.probe`), `apply_object_ddl`; Task 12 `ObjectRef.signature`; Task 15 `openObjectEditTab`, `ObjectEditState`; Task 20 `schemaActions.dropObject` (over Task 11's `drop_object` command, F24); `editorSetup` (`baseExtensions`, `sqlLanguage`); `useGatedCall`.
- Produces:
  - `objectTemplates.ts`: `templateFor(kind: DataSourceKind, objectKind: ObjectKind, ctx: { database: string; schema: string | null; table?: string }): string` for MySQL VIEW / PROCEDURE / FUNCTION / TRIGGER (bodies with `BEGIN … END`, no `DELIMITER` lines needed: Task 13's `split_object_statements` keeps the body one statement, F01) and PG VIEW / FUNCTION (`LANGUAGE plpgsql`, `$$` body) / PROCEDURE / TRIGGER (trigger function + `CREATE TRIGGER … EXECUTE FUNCTION`); names are placeholders `new_view`, `new_procedure`, …
  - Menus: Views / Procedures / Functions / Triggers group → "New…" (template, mode `new`); object → "Edit" (text and fingerprint from `object_edit_source` (Task 14 fix round 1), mode `edit`, identity = the `ObjectRef` incl. `signature`, `edit.original_fingerprint` = `ObjectSource.fingerprint`), "Drop…" (`dropObject`). PG function/procedure nodes show `name(signature)`.
  - `ObjectEditorTab`: CodeMirror SQL editor, toolbar Apply; Apply → `preview_object_ddl` → summary dialog (statements; `object_editor.recreates_warning` when `recreates`; `object_editor.probe_note` with `{{object}}` = `probe` when it is set (names the temporary object, F25); `object_editor.definer_check` when set) → `apply_object_ddl` via `useGatedCall`; `failure.original_ddl` → dialog `object_editor.recreate_failed` with the DDL, "Copy" and "Open in editor"; errors `ddl.object_renamed`, `ddl.definer_not_allowed`, `ddl.probe_failed` shown inline; after any successful apply the tab reloads its text and fingerprint with `object_edit_source` (so its next apply is not refused as `ddl.object_changed_on_server`); success in mode `new` (with no `ddl.object_not_where_expected` warning, Task 14 rulings) switches the tab to mode `edit` on the created object (its fingerprint from `object_edit_source` of that identity) (identity = `ObjectPreview.identity` from the preview, i.e. Task 13's `ObjectPlan::identity`: for the PG trigger template the trigger, not its function; never re-parsed in TypeScript, F17) and invalidates the explorer.

- [ ] **Step 1: Write failing tests:** `templateFor_each_engine_and_kind` (MySQL procedure template has no `DELIMITER`; PG function template has `LANGUAGE plpgsql`); `ObjectTree_group_new_opens_template_tab`; `ObjectTree_pg_overloads_show_signature`; `ObjectEditorTab_apply_previews_then_gated_apply`; `ObjectEditorTab_recreate_failure_shows_original_ddl`; `ObjectEditorTab_new_switches_to_edit_after_create`.
- [ ] **Step 2:** Run `pnpm -C ui exec vitest run src/features/object-editor src/features/explorer`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run again and the UI gate. Expected: PASS.
- [ ] **Step 5:** Commit: `git add ui/src && git commit -m "feat(ui): view, routine and trigger editor with templates"`

**Notes (Task 21):**
- Every template is a plain `CREATE` (no `OR REPLACE`), so a new tab never replaces an object. PG names are qualified with the quoted tab schema.
- The template texts are copied in `ui/src/features/object-editor/objectTemplates.fixtures.json`: a vitest keeps them equal to `templateFor`, and each driver's `editor_templates_pass_the_new_object_checks` runs them through split and plan (new mode).
- A `ddl.recreate_failed` with `restored = "true"` is shown inline (the original is back). Every other failure with `original_ddl` stores `recovery: { ddl, object }` in the tab's `ObjectEditState` (autosaved at once), opens the dialog, and shows a banner (show, Copy, "Open in editor", Dismiss with confirmation). Only Dismiss removes it; closing such a tab asks first (`useTabs.close` sets `closing`; close-many counts it as unsaved work). If the tab was closed during the apply, the object tab is reopened with the `recovery`. A reload that finds exactly that text on the server removes it.
- The tab also keeps `loaded` (the text its fingerprint is of). Before a recreating apply it stores `applying: true` and saves; a tab read back with it shows `loaded` as the `recovery` (the outcome is unknown). Closing such a tab asks too.
- Apply is disabled while a `recovery` is set. A `recovery` is never replaced: a different original is appended to it (`keepRecovery`).
- If the object cannot be read again after a successful apply, Apply stays disabled until Reload succeeds.
- "Edit" and "Drop name…" are on view, routine and trigger nodes. A drop marks that object's open editor (a table drop: its triggers') `designStale: "dropped"`.
- `errors.ddl.schema_missing`, `object_renamed` and `probe_failed` now say what to do.
- When statements ran and a later one failed, the tab takes the fingerprint from `object_edit_source` of `ObjectPreview.identity` (a new object switches to edit mode), keeping the tab's text and showing the failure. The `ddl.object_not_where_expected` rule still applies.

---

## Milestone F: Release

### Task 22: E2E, documentation and Phase 3a acceptance checklist

**Files:**
- Create: `ui/e2e/designer.e2e.ts`, `docs/acceptance/phase-3a.md`
- Modify: `ui/e2e/helpers.ts`, `ui/src/test/e2eXpath.ts`, `ui/src/test/e2eXpath.test.ts`, `.github/workflows/ci.yml`, `README.md`, `README.vi.md`

**Interfaces:**
- Consumes: the whole app; `MYSQL`/`POSTGRES` from `ui/e2e/env.ts`; helpers `createConnection`, `openConnection`, `objectNode`, `openContextMenu`, `chooseMenuItem`, `runSql`, `waitForCell`, `topDialog`.
- Produces:
  - `e2eXpath.ts`: `designerCellXpath(row: number, field: string): string` (pure, tested in vitest); `helpers.ts`: `designerInput(row: number, field: string)`, `openDesigner(connection: string, table: string)`.
  - `designer.e2e.ts` (MySQL and Postgres, Linux + Windows): create `customers` via SQL; Tables group → "New table" → name `orders_<unique>`, columns `id` (PK, auto-increment/identity) and `customer_id`, FK to `customers(id)` → DDL preview shows `CREATE TABLE` and the FK statement → Apply → `SHOW CREATE TABLE` / `\d`-equivalent query shows the FK; insert a row; "Design table" → rename `customer_id` to `customer` → preview shows one `RENAME COLUMN` (or `CHANGE COLUMN`) statement → Apply → `SELECT customer FROM …` returns the row.
  - CI (F15): the `integration` job's workspace line (`ci.yml:64`) gains `--exclude nc-app` (it becomes `cargo test --workspace --features integration --exclude nc-driver-redis --exclude nc-driver-mongo --exclude nc-app`), and a new step after it, commented like Phase 2's Redis/Mongo steps, runs `cargo test -p nc-app --features integration -- --test-threads=1` (the new `ddl_integration` suite single-threaded, plus nc-app's existing integration files, so nothing runs twice and nothing runs in parallel; the workspace run still covers the driver tests and `nc-diff`).
  - README / README.vi: "Features (Phase 3a)" and a usage guide "Table designer" (impact labels, run with lock, PG blocking rule, concurrent change and reload, drafts kept across restarts) and "Views, routines, triggers" (MySQL recreate with probe, DEFINER, PG overloads).
  - `docs/acceptance/phase-3a.md` (Vietnamese like phase-2.md, macOS/Windows/Linux columns): design §9 acceptance — create a table with an FK in the designer and the server DDL matches; rename a column on a table with data keeps the data; on MySQL 8 a locking ALTER is blocked by default and runs after "Run again with lock"; on Prod every operation confirms — plus: PG `Rewrite` blocked then run with lock, PG lock_timeout message with a second session holding a lock, concurrent change → reload keeps a pending rename, draft survives app restart, charset convert lists affected columns, MySQL routine edit with a foreign DEFINER stops before DROP, PG overloads listed separately, drop database/schema on Prod asks for the name, read-only connection blocks every DDL.

Standing environment rules bind this task (F02): the implementer does **not** run `pnpm -C ui e2e` or the real Tauri app locally (macOS has no tauri-driver), does not touch the local laradock containers, and does not push. Running e2e (in CI on ubuntu and windows), pushing and watching CI, and running the acceptance checklist on one machine per OS before tagging are done by the controller / user (a manual release step).

**(Task 15 pre-review) Unreadable saved tabs:** autosave keeps them and `TabsHost` only counts them. Add an explicit, confirmed "Discard" action on that notice (it removes the ids in `useTabs().unreadable` from the `keep` list and saves), en/vi.

- [ ] **Step 1:** Write `designerCellXpath_builds_row_field_xpath` (vitest) and `designer.e2e.ts`; run `pnpm -C ui exec vitest run src/test`. Expected: FAIL (helpers missing).
- [ ] **Step 2:** Add the helpers and the CI changes (F15).
- [ ] **Step 3:** Run `pnpm -C ui exec vitest run src/test && pnpm -C ui typecheck && pnpm -C ui lint && pnpm -C ui exec vitest run` (`typecheck` also runs `tsc -p e2e`, so `designer.e2e.ts` and the helpers compile). Expected: PASS. No e2e run, no push (F02).
- [ ] **Step 4:** Write the docs and the checklist (written, not run: the per-OS checklist run is the controller's / user's release step, F02).
- [ ] **Step 5:** Commit: `git add ui/e2e ui/src/test .github/workflows/ci.yml README.md README.vi.md docs/acceptance/phase-3a.md && git commit -m "chore: phase 3a e2e, ci, docs and acceptance checklist"`

---

## Spec → task map

| Design section | Task |
|---|---|
| §2 goal 1 designer (columns, PK, indexes, FKs, checks, options, labelled preview) | 1–10, 15–19 |
| §2 goal 2 views / routines / triggers with templates | 12–14, 21 |
| §2 goal 3 databases / schemas, MySQL charset change, PG owner/encoding | 11, 20 |
| §2 goal 4 drop / rename table from the explorer | 11, 20 |
| §2 anti-goals (unseen statements, rename as drop+create, silent locks, overwrite, lost drafts, dropped attributes) | 2, 3, 5, 8, 9, 10, 15, 19 |
| §4 Impact / DataLoss, MySQL ALGORITHM/LOCK + lock_wait_timeout, PG lock_timeout '5s' / CONCURRENTLY / blocking, transactions, gate, FK rules, re-preview after partial run | 1, 5, 6, 8, 9, 10, 19 |
| §5 stable ids, summary bar, preview tab + open in editor, validation on cells, autosave, fingerprint, draft merge, new table, read-only attributes, charset default vs convert, drop/rename table, PG no reorder | 2, 3, 10, 15–20 |
| §6 templates, MySQL OR REPLACE view, routine probe, trigger definer check, DEFINER kept, PG OR REPLACE / signature change / trigger 14+, identity check, overloads, DELIMITER handled | 12, 13, 14, 21 |
| §7 database and schema dialogs, tree refresh | 11, 20 |
| §8 architecture (`SchemaModel`, `SchemaDiff`, `DdlStatement`, `load_model`, `render_changes`, `nc-diff`, commands, `gated`) | 1, 2, 4–11, 14 |
| §9 unit (normalization 5.7/8.0/8.4, PG 12–17; diff; snapshots; impact tables; templates), integration (MySQL 5.7+8.0, PG 12+16), Vitest, E2E, acceptance | 2–14, 16–22 |
| Spec §10 safety, §13 i18n, §16 coverage | Global Constraints, 1, 9, every UI task |
