use nc_core::ddl::{
    DdlFailure, DdlOptions, DdlStatement, Impact, LockMode, ServerVersion, SqlProduct, explain,
};
use nc_core::model::{
    Check, Column, ColumnDefault, ColumnPosition, ElementId, FkAction, ForeignKey, GeneratedColumn,
    IdentityKind, Index, IndexPart, PrimaryKey, SchemaChange, SchemaDiff, Table, TableChange,
    TableOption, TableOptions,
};
use nc_core::{NcError, SqlDialect, TableRef, codes};

use super::alter::is_no_op;
use super::{design_issues, render};
use crate::dialect::PgDialect;

fn pg(major: u16) -> ServerVersion {
    ServerVersion {
        product: SqlProduct::Postgres,
        major,
        minor: 0,
        patch: 0,
    }
}

fn opts(server: ServerVersion, lock: u32, statement: Option<u32>) -> DdlOptions {
    DdlOptions {
        server,
        lock_mode: LockMode::Safe,
        lock_timeout_secs: lock,
        statement_timeout_secs: statement,
    }
}

fn tref(name: &str) -> TableRef {
    TableRef {
        database: "shop".into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

fn col(name: &str, data_type: &str) -> Column {
    Column {
        id: ElementId::new(),
        name: name.into(),
        data_type: data_type.into(),
        nullable: true,
        default: None,
        auto_increment: false,
        identity: None,
        comment: None,
        charset: None,
        collation: None,
        generated: None,
        on_update: None,
        unsupported: vec![],
    }
}

fn not_null(c: Column) -> Column {
    Column {
        nullable: false,
        ..c
    }
}

fn literal(value: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Literal {
        value: value.into(),
    })
}

fn expression(sql: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Expression { sql: sql.into() })
}

fn part(column: &str, descending: bool) -> IndexPart {
    IndexPart {
        column: Some(column.into()),
        expression: None,
        length: None,
        descending,
    }
}

fn index(name: &str, columns: &[&str]) -> Index {
    Index {
        id: ElementId::new(),
        name: name.into(),
        parts: columns.iter().map(|c| part(c, false)).collect(),
        unique: false,
        method: Some("btree".into()),
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    }
}

fn unique_constraint(name: &str, columns: &[&str]) -> Index {
    Index {
        unique: true,
        is_constraint: true,
        ..index(name, columns)
    }
}

fn pk(columns: &[&str]) -> PrimaryKey {
    PrimaryKey {
        id: ElementId::new(),
        name: Some("t_pkey".into()),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        unsupported: vec![],
    }
}

fn fk(name: &str, column: &str, to: &str, ref_column: &str) -> ForeignKey {
    ForeignKey {
        id: ElementId::new(),
        name: name.into(),
        columns: vec![column.into()],
        ref_table: tref(to),
        ref_columns: vec![ref_column.into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
        unsupported: vec![],
    }
}

fn check(name: &str, expression: &str) -> Check {
    Check {
        id: ElementId::new(),
        name: name.into(),
        expression: expression.into(),
        unsupported: vec![],
    }
}

/// `public.t` with rows: `v` has a plain index, `cv` a check, `e` an
/// index on `lower(e)`.
fn base() -> Table {
    let lower_e = Index {
        parts: vec![IndexPart {
            column: None,
            expression: Some("lower(e)".into()),
            length: None,
            descending: false,
        }],
        ..index("t_lower_e", &[])
    };
    Table {
        id: ElementId::new(),
        table: tref("t"),
        columns: vec![
            not_null(col("id", "integer")),
            col("v", "character varying(10)"),
            col("cv", "character varying(10)"),
            col("e", "text"),
            col("n", "numeric(10,2)"),
            col("a", "integer"),
        ],
        primary_key: None,
        indexes: vec![index("t_v", &["v"]), lower_e],
        foreign_keys: vec![],
        checks: vec![check("t_cv_check", "(length((cv)::text) < 9)")],
        options: TableOptions::default(),
        referenced_by: vec![],
        has_rows: Some(true),
        unsupported: vec![],
    }
}

/// `public.t` partitioned, with rows; `v` has an index.
fn partitioned() -> Table {
    let mut t = base();
    t.options.partition = Some("RANGE (id)".into());
    t.indexes.truncate(1);
    t.checks.clear();
    t
}

fn empty() -> Table {
    Table {
        has_rows: Some(false),
        ..base()
    }
}

fn diff_of(table: &Table, changes: Vec<TableChange>) -> SchemaDiff {
    SchemaDiff {
        changes: changes
            .into_iter()
            .map(|change| SchemaChange::AlterTable {
                table: table.table.clone(),
                has_rows: table.has_rows,
                change,
                group: None,
            })
            .collect(),
        tables: vec![table.clone()],
    }
}

fn rendered(table: &Table, changes: Vec<TableChange>) -> Vec<DdlStatement> {
    let diff = diff_of(table, changes);
    render(&diff).unwrap_or_else(|e| panic!("{e:?}: {:?}", design_issues(&diff)))
}

/// `sql`, impact, and flags: `d` data loss, `l` requires the lock, `n`
/// not transactional.
type Row = (String, Impact, String);

fn rows(statements: &[DdlStatement]) -> Vec<Row> {
    statements
        .iter()
        .map(|s| {
            let mut flags = String::new();
            for (on, f) in [
                (s.data_loss, 'd'),
                (s.requires_lock, 'l'),
                (!s.transactional, 'n'),
            ] {
                if on {
                    flags.push(f);
                }
            }
            (s.sql.clone(), s.impact, flags)
        })
        .collect()
}

fn row(sql: &str, impact: Impact, flags: &str) -> Row {
    (sql.to_owned(), impact, flags.to_owned())
}

const T: &str = "ALTER TABLE \"public\".\"t\" ";

fn t(clause: &str) -> String {
    format!("{T}{clause}")
}

fn column(table: &Table, name: &str) -> Column {
    table
        .columns
        .iter()
        .find(|c| c.name == name)
        .unwrap()
        .clone()
}

fn alter_column(table: &Table, name: &str, edit: impl FnOnce(&mut Column)) -> TableChange {
    let from = column(table, name);
    let mut to = from.clone();
    edit(&mut to);
    TableChange::AlterColumn {
        from,
        to,
        position: None,
    }
}

fn add_column(c: Column) -> TableChange {
    TableChange::AddColumn {
        column: c,
        position: ColumnPosition::Last,
    }
}

use Impact::{InPlace, Instant, Locking, Rewrite};

#[test]
fn pg_impact_table() {
    let b = base();
    let identity = not_null(Column {
        identity: Some(IdentityKind::Always),
        ..col("b", "bigint")
    });
    let generated = Column {
        generated: Some(GeneratedColumn {
            expression: "(a * 2)".into(),
            stored: true,
        }),
        ..col("b", "integer")
    };
    let cases: Vec<(&str, Table, Vec<TableChange>, Vec<Row>)> = vec![
        (
            "add column",
            b.clone(),
            vec![add_column(col("b", "integer"))],
            vec![row(&t("ADD COLUMN \"b\" integer"), Instant, "")],
        ),
        (
            "add column, constant default",
            b.clone(),
            vec![add_column(not_null(Column {
                default: literal("0"),
                ..col("b", "integer")
            }))],
            vec![row(
                &t("ADD COLUMN \"b\" integer NOT NULL DEFAULT '0'"),
                Instant,
                "",
            )],
        ),
        (
            "add column, stable default",
            b.clone(),
            vec![add_column(Column {
                default: expression("now()"),
                ..col("b", "timestamp with time zone")
            })],
            vec![row(
                &t("ADD COLUMN \"b\" timestamp with time zone DEFAULT (now())"),
                Instant,
                "",
            )],
        ),
        (
            "add column, volatile default",
            b.clone(),
            vec![add_column(Column {
                default: expression("random()"),
                ..col("b", "double precision")
            })],
            vec![row(
                &t("ADD COLUMN \"b\" double precision DEFAULT (random())"),
                Rewrite,
                "l",
            )],
        ),
        (
            "add identity",
            b.clone(),
            vec![add_column(identity)],
            vec![row(
                &t("ADD COLUMN \"b\" bigint GENERATED ALWAYS AS IDENTITY NOT NULL"),
                Rewrite,
                "l",
            )],
        ),
        (
            "add generated",
            b.clone(),
            vec![add_column(generated)],
            vec![row(
                &t("ADD COLUMN \"b\" integer GENERATED ALWAYS AS ((a * 2)) STORED"),
                Rewrite,
                "l",
            )],
        ),
        (
            "add column of a user type",
            b.clone(),
            vec![add_column(col("b", "mood"))],
            vec![row(&t("ADD COLUMN \"b\" mood"), Rewrite, "l")],
        ),
        (
            "drop column",
            b.clone(),
            vec![TableChange::DropColumn {
                column: column(&b, "a"),
            }],
            vec![row(&t("DROP COLUMN \"a\""), Instant, "d")],
        ),
        (
            "rename column",
            b.clone(),
            vec![TableChange::RenameColumn {
                from: "a".into(),
                column: col("b", "integer"),
            }],
            vec![row(&t("RENAME COLUMN \"a\" TO \"b\""), Instant, "")],
        ),
        (
            "longer varchar, plain index",
            b.clone(),
            vec![alter_column(&b, "v", |c| {
                c.data_type = "character varying(20)".into()
            })],
            vec![row(
                &t("ALTER COLUMN \"v\" TYPE character varying(20)"),
                Instant,
                "",
            )],
        ),
        (
            "varchar to text",
            b.clone(),
            vec![alter_column(&b, "v", |c| c.data_type = "text".into())],
            vec![row(&t("ALTER COLUMN \"v\" TYPE text"), Instant, "")],
        ),
        (
            "numeric unbounded",
            b.clone(),
            vec![alter_column(&b, "n", |c| c.data_type = "numeric".into())],
            vec![row(&t("ALTER COLUMN \"n\" TYPE numeric"), Instant, "")],
        ),
        (
            "longer varchar, checked",
            b.clone(),
            vec![alter_column(&b, "cv", |c| {
                c.data_type = "character varying(20)".into()
            })],
            vec![row(
                &t("ALTER COLUMN \"cv\" TYPE character varying(20)"),
                Locking,
                "l",
            )],
        ),
        (
            "text to varchar, expression index",
            b.clone(),
            vec![alter_column(&b, "e", |c| {
                c.data_type = "character varying".into()
            })],
            vec![row(
                &t("ALTER COLUMN \"e\" TYPE character varying"),
                Locking,
                "l",
            )],
        ),
        (
            "integer to bigint",
            b.clone(),
            vec![alter_column(&b, "a", |c| c.data_type = "bigint".into())],
            vec![row(
                &t("ALTER COLUMN \"a\" TYPE bigint USING \"a\"::bigint"),
                Rewrite,
                "l",
            )],
        ),
        (
            "shorter varchar",
            b.clone(),
            vec![alter_column(&b, "v", |c| {
                c.data_type = "character varying(5)".into()
            })],
            vec![row(
                &t(
                    "ALTER COLUMN \"v\" TYPE character varying(5) USING \"v\"::character varying(5)",
                ),
                Rewrite,
                "dl",
            )],
        ),
        (
            "numeric to integer",
            b.clone(),
            vec![alter_column(&b, "n", |c| c.data_type = "integer".into())],
            vec![row(
                &t("ALTER COLUMN \"n\" TYPE integer USING \"n\"::integer"),
                Rewrite,
                "dl",
            )],
        ),
        (
            "retype with a default",
            b.clone(),
            vec![TableChange::AlterColumn {
                from: Column {
                    default: literal("1"),
                    ..column(&b, "a")
                },
                to: Column {
                    default: literal("1"),
                    ..col("a", "bigint")
                },
                position: None,
            }],
            vec![
                row(&t("ALTER COLUMN \"a\" DROP DEFAULT"), Instant, ""),
                row(
                    &t("ALTER COLUMN \"a\" TYPE bigint USING \"a\"::bigint"),
                    Rewrite,
                    "l",
                ),
                row(&t("ALTER COLUMN \"a\" SET DEFAULT '1'"), Instant, ""),
            ],
        ),
        (
            "collation kept",
            b.clone(),
            vec![TableChange::AlterColumn {
                from: Column {
                    collation: Some("C".into()),
                    ..column(&b, "a")
                },
                to: Column {
                    collation: Some("C".into()),
                    ..col("a", "text")
                },
                position: None,
            }],
            vec![row(
                &t("ALTER COLUMN \"a\" TYPE text COLLATE \"C\" USING \"a\"::text"),
                Rewrite,
                "l",
            )],
        ),
        (
            "set not null",
            b.clone(),
            vec![alter_column(&b, "a", |c| c.nullable = false)],
            vec![row(&t("ALTER COLUMN \"a\" SET NOT NULL"), Locking, "dl")],
        ),
        (
            "drop not null",
            b.clone(),
            vec![alter_column(&b, "id", |c| c.nullable = true)],
            vec![row(&t("ALTER COLUMN \"id\" DROP NOT NULL"), Instant, "")],
        ),
        (
            "set default",
            b.clone(),
            vec![alter_column(&b, "a", |c| c.default = expression("42"))],
            vec![row(&t("ALTER COLUMN \"a\" SET DEFAULT (42)"), Instant, "")],
        ),
        (
            "drop default",
            b.clone(),
            vec![TableChange::AlterColumn {
                from: Column {
                    default: literal("1"),
                    ..column(&b, "a")
                },
                to: column(&b, "a"),
                position: None,
            }],
            vec![row(&t("ALTER COLUMN \"a\" DROP DEFAULT"), Instant, "")],
        ),
        (
            "identity kind",
            b.clone(),
            vec![TableChange::AlterColumn {
                from: Column {
                    identity: Some(IdentityKind::ByDefault),
                    ..column(&b, "id")
                },
                to: Column {
                    identity: Some(IdentityKind::Always),
                    ..column(&b, "id")
                },
                position: None,
            }],
            vec![row(
                &t("ALTER COLUMN \"id\" SET GENERATED ALWAYS"),
                Instant,
                "",
            )],
        ),
        (
            "drop identity",
            b.clone(),
            vec![TableChange::AlterColumn {
                from: Column {
                    identity: Some(IdentityKind::ByDefault),
                    ..column(&b, "id")
                },
                to: column(&b, "id"),
                position: None,
            }],
            vec![row(&t("ALTER COLUMN \"id\" DROP IDENTITY"), Instant, "")],
        ),
        (
            "column comment",
            b.clone(),
            vec![alter_column(&b, "a", |c| {
                c.comment = Some("số lượng".into())
            })],
            vec![row(
                "COMMENT ON COLUMN \"public\".\"t\".\"a\" IS 'số lượng'",
                Instant,
                "",
            )],
        ),
        (
            "table comment",
            b.clone(),
            vec![TableChange::SetOption {
                option: TableOption::Comment { comment: None },
            }],
            vec![row(
                "COMMENT ON TABLE \"public\".\"t\" IS NULL",
                Instant,
                "",
            )],
        ),
        (
            "add index, rows",
            b.clone(),
            vec![TableChange::AddIndex {
                index: Index {
                    parts: vec![part("a", true)],
                    ..index("ix", &[])
                },
            }],
            vec![row(
                "CREATE INDEX CONCURRENTLY \"ix\" ON \"public\".\"t\" USING btree (\"a\" DESC)",
                InPlace,
                "n",
            )],
        ),
        (
            "add index, empty",
            empty(),
            vec![TableChange::AddIndex {
                index: index("ix", &["a"]),
            }],
            vec![row(
                "CREATE INDEX \"ix\" ON \"public\".\"t\" USING btree (\"a\")",
                Instant,
                "",
            )],
        ),
        (
            "add unique constraint, rows",
            b.clone(),
            vec![TableChange::AddIndex {
                index: unique_constraint("t_a_key", &["a"]),
            }],
            vec![
                row(
                    "CREATE UNIQUE INDEX CONCURRENTLY \"t_a_key\" ON \"public\".\"t\" USING btree (\"a\")",
                    InPlace,
                    "n",
                ),
                row(
                    &t("ADD CONSTRAINT \"t_a_key\" UNIQUE USING INDEX \"t_a_key\""),
                    Instant,
                    "n",
                ),
            ],
        ),
        (
            "add unique constraint, empty",
            empty(),
            vec![TableChange::AddIndex {
                index: unique_constraint("t_a_key", &["a"]),
            }],
            vec![row(
                &t("ADD CONSTRAINT \"t_a_key\" UNIQUE (\"a\")"),
                Instant,
                "",
            )],
        ),
        (
            "drop index, rows",
            b.clone(),
            vec![TableChange::DropIndex {
                index: index("t_v", &["v"]),
            }],
            vec![row(
                "DROP INDEX CONCURRENTLY \"public\".\"t_v\"",
                InPlace,
                "n",
            )],
        ),
        (
            "drop unique index, empty",
            empty(),
            vec![TableChange::DropIndex {
                index: Index {
                    unique: true,
                    ..index("t_v", &["v"])
                },
            }],
            vec![row("DROP INDEX \"public\".\"t_v\"", Instant, "d")],
        ),
        (
            "drop unique constraint",
            b.clone(),
            vec![TableChange::DropIndex {
                index: unique_constraint("t_a_key", &["a"]),
            }],
            vec![row(&t("DROP CONSTRAINT \"t_a_key\""), Instant, "d")],
        ),
        (
            "rename index",
            b.clone(),
            vec![TableChange::RenameIndex {
                from: "t_v".into(),
                index: index("t_v2", &["v"]),
            }],
            vec![row(
                "ALTER INDEX \"public\".\"t_v\" RENAME TO \"t_v2\"",
                Instant,
                "",
            )],
        ),
        (
            "add primary key, rows",
            b.clone(),
            vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }],
            vec![row(
                &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                Locking,
                "l",
            )],
        ),
        (
            "add primary key, empty",
            empty(),
            vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }],
            vec![row(
                &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                Instant,
                "",
            )],
        ),
        (
            "drop primary key",
            b.clone(),
            vec![TableChange::DropPrimaryKey { key: pk(&["id"]) }],
            vec![row(&t("DROP CONSTRAINT \"t_pkey\""), Instant, "")],
        ),
        (
            "replace primary key",
            b.clone(),
            vec![TableChange::ReplacePrimaryKey {
                from: pk(&["a"]),
                to: pk(&["id"]),
            }],
            vec![
                row(&t("DROP CONSTRAINT \"t_pkey\""), Instant, ""),
                row(
                    &t("ADD CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\")"),
                    Locking,
                    "l",
                ),
            ],
        ),
        (
            "add foreign key, rows",
            b.clone(),
            vec![TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            }],
            vec![
                row(
                    &t(
                        "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION NOT VALID",
                    ),
                    Instant,
                    "",
                ),
                row(&t("VALIDATE CONSTRAINT \"fk\""), InPlace, "n"),
            ],
        ),
        (
            "add foreign key, empty",
            empty(),
            vec![TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            }],
            vec![row(
                &t(
                    "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
                ),
                Instant,
                "",
            )],
        ),
        (
            "add check, rows",
            b.clone(),
            vec![TableChange::AddCheck {
                check: check("ck", "(a > 0)"),
            }],
            vec![
                row(
                    &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0)) NOT VALID"),
                    Instant,
                    "",
                ),
                row(&t("VALIDATE CONSTRAINT \"ck\""), InPlace, "n"),
            ],
        ),
        (
            "add check, empty",
            empty(),
            vec![TableChange::AddCheck {
                check: check("ck", "(a > 0)"),
            }],
            vec![row(
                &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0))"),
                Instant,
                "",
            )],
        ),
        (
            "drop foreign key",
            b.clone(),
            vec![TableChange::DropForeignKey {
                fk: fk("fk", "a", "r", "id"),
            }],
            vec![row(&t("DROP CONSTRAINT \"fk\""), Instant, "")],
        ),
        (
            "drop check",
            b.clone(),
            vec![TableChange::DropCheck {
                check: check("t_cv_check", "x"),
            }],
            vec![row(&t("DROP CONSTRAINT \"t_cv_check\""), Instant, "")],
        ),
        (
            "tablespace",
            b.clone(),
            vec![TableChange::SetOption {
                option: TableOption::Tablespace {
                    tablespace: "fast".into(),
                },
            }],
            vec![row(&t("SET TABLESPACE \"fast\""), Rewrite, "l")],
        ),
        (
            "partitioned: add index",
            partitioned(),
            vec![TableChange::AddIndex {
                index: index("ix", &["a"]),
            }],
            vec![row(
                "CREATE INDEX \"ix\" ON \"public\".\"t\" USING btree (\"a\")",
                Locking,
                "l",
            )],
        ),
        (
            "partitioned: unique constraint",
            partitioned(),
            vec![TableChange::AddIndex {
                index: unique_constraint("t_a_key", &["id", "a"]),
            }],
            vec![row(
                &t("ADD CONSTRAINT \"t_a_key\" UNIQUE (\"id\", \"a\")"),
                Locking,
                "l",
            )],
        ),
        (
            "partitioned: drop index",
            partitioned(),
            vec![TableChange::DropIndex {
                index: index("t_v", &["v"]),
            }],
            vec![row("DROP INDEX \"public\".\"t_v\"", Instant, "")],
        ),
        (
            "partitioned: longer varchar, plain index",
            partitioned(),
            vec![alter_column(&b, "v", |c| {
                c.data_type = "character varying(20)".into()
            })],
            vec![row(
                &t("ALTER COLUMN \"v\" TYPE character varying(20)"),
                Locking,
                "l",
            )],
        ),
        (
            "partitioned: foreign key",
            partitioned(),
            vec![TableChange::AddForeignKey {
                fk: fk("fk", "a", "r", "id"),
            }],
            vec![row(
                &t(
                    "ADD CONSTRAINT \"fk\" FOREIGN KEY (\"a\") REFERENCES \"public\".\"r\" (\"id\") ON DELETE NO ACTION ON UPDATE NO ACTION",
                ),
                Locking,
                "l",
            )],
        ),
        (
            "partitioned: check",
            partitioned(),
            vec![TableChange::AddCheck {
                check: check("ck", "(a > 0)"),
            }],
            vec![
                row(
                    &t("ADD CONSTRAINT \"ck\" CHECK ((a > 0)) NOT VALID"),
                    Instant,
                    "",
                ),
                row(&t("VALIDATE CONSTRAINT \"ck\""), InPlace, "n"),
            ],
        ),
        (
            "partitioned: tablespace",
            partitioned(),
            vec![TableChange::SetOption {
                option: TableOption::Tablespace {
                    tablespace: "fast".into(),
                },
            }],
            vec![row(&t("SET TABLESPACE \"fast\""), Instant, "")],
        ),
    ];
    for (name, table, changes, expected) in cases {
        assert_eq!(rows(&rendered(&table, changes)), expected, "{name}");
    }
}

#[test]
fn table_statements() {
    let created = Table {
        columns: vec![
            not_null(Column {
                identity: Some(IdentityKind::ByDefault),
                ..col("id", "bigint")
            }),
            Column {
                comment: Some("tên".into()),
                collation: Some("C".into()),
                ..col("name", "text")
            },
        ],
        primary_key: Some(pk(&["id"])),
        indexes: vec![
            unique_constraint("t_name_key", &["name"]),
            index("t_name", &["name"]),
        ],
        checks: vec![check("ck", "(length(name) > 0)")],
        options: TableOptions {
            comment: Some("x".into()),
            tablespace: Some("fast".into()),
            ..TableOptions::default()
        },
        has_rows: None,
        ..base()
    };
    let diff = SchemaDiff {
        changes: vec![
            SchemaChange::CreateTable { table: created },
            SchemaChange::RenameTable {
                from: tref("a"),
                to: "b".into(),
            },
            SchemaChange::DropTable { table: tref("c") },
        ],
        tables: vec![],
    };
    assert_eq!(
        rows(&render(&diff).unwrap()),
        [
            row(
                "CREATE TABLE \"public\".\"t\" (\n  \"id\" bigint GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  \"name\" text COLLATE \"C\",\n  CONSTRAINT \"t_pkey\" PRIMARY KEY (\"id\"),\n  CONSTRAINT \"t_name_key\" UNIQUE (\"name\"),\n  CONSTRAINT \"ck\" CHECK ((length(name) > 0))\n) TABLESPACE \"fast\"",
                Instant,
                ""
            ),
            row(
                "CREATE INDEX \"t_name\" ON \"public\".\"t\" USING btree (\"name\")",
                Instant,
                ""
            ),
            row("COMMENT ON TABLE \"public\".\"t\" IS 'x'", Instant, ""),
            row(
                "COMMENT ON COLUMN \"public\".\"t\".\"name\" IS 'tên'",
                Instant,
                ""
            ),
            row("ALTER TABLE \"public\".\"a\" RENAME TO \"b\"", Instant, ""),
            row("DROP TABLE \"public\".\"c\"", Instant, "d"),
        ]
    );
}

#[test]
fn session_setup_sets_lock_and_statement_timeout() {
    assert_eq!(
        PgDialect.ddl_session_setup(&opts(pg(16), 5, Some(60))),
        [
            "SET lock_timeout = '5s'",
            "SET statement_timeout = '60s'",
            "SET TimeZone = 'UTC'",
            "SET DateStyle = 'ISO, MDY'",
            "SET IntervalStyle = 'postgres'",
            "SET extra_float_digits = 3",
            "SET standard_conforming_strings = on",
        ]
    );
    assert_eq!(
        PgDialect.ddl_session_setup(&opts(pg(16), 5, None))[1],
        "SET statement_timeout = 0"
    );
}

#[test]
fn concurrent_index_carries_cleanup() {
    let statements = rendered(
        &base(),
        vec![TableChange::AddIndex {
            index: index("ix", &["a"]),
        }],
    );
    let [s] = statements.as_slice() else {
        panic!("{statements:?}")
    };
    assert!(!s.transactional);
    assert_eq!(
        s.cleanup_on_failure.as_deref(),
        Some("DROP INDEX CONCURRENTLY IF EXISTS \"public\".\"ix\"")
    );
    assert_eq!(s.params["index"], "ix");
    assert_eq!(s.explain_key, explain::PG_ADD_INDEX_CONCURRENTLY);
}

#[test]
fn fk_on_rows_is_not_valid_then_validate() {
    let statements = rendered(
        &base(),
        vec![TableChange::AddForeignKey {
            fk: fk("fk", "a", "r", "id"),
        }],
    );
    let [add, validate] = statements.as_slice() else {
        panic!("{statements:?}")
    };
    assert!(add.sql.ends_with(" NOT VALID") && add.transactional);
    assert_eq!((add.impact, add.requires_lock), (Instant, false));
    assert_eq!(validate.sql, t("VALIDATE CONSTRAINT \"fk\""));
    assert_eq!((validate.impact, validate.transactional), (InPlace, false));
    assert_eq!(add.params["table"], "r");
}

#[test]
fn validate_constraint_carries_cleanup() {
    for change in [
        TableChange::AddForeignKey {
            fk: fk("fk", "a", "r", "id"),
        },
        TableChange::AddCheck {
            check: check("fk", "(a > 0)"),
        },
    ] {
        let statements = rendered(&base(), vec![change]);
        let validate = &statements[1];
        assert_eq!(
            validate.cleanup_on_failure.as_deref(),
            Some("ALTER TABLE \"public\".\"t\" DROP CONSTRAINT IF EXISTS \"fk\"")
        );
        assert!(!validate.params.contains_key("index"), "{validate:?}");
    }
}

#[test]
fn rewrite_and_locking_require_lock() {
    let mut all = render(&every_change()).unwrap();
    all.extend(render(&diff_of(&partitioned(), partitioned_changes())).unwrap());
    assert!(all.iter().any(|s| s.impact == Locking) && all.iter().any(|s| s.impact == Rewrite));
    for s in &all {
        let strong = matches!(s.impact, Rewrite | Locking);
        assert_eq!(s.requires_lock, strong, "{}", s.sql);
        // Whatever runs outside the transaction leaves nothing behind.
        assert_eq!(
            !s.transactional,
            s.cleanup_on_failure.is_some(),
            "{}",
            s.sql
        );
        // Only what blocks no reader or writer waits without lock_timeout.
        let unblocking =
            s.sql.contains(" CONCURRENTLY ") || s.sql.contains(" VALIDATE CONSTRAINT ");
        assert_eq!(s.no_lock_timeout, unblocking, "{}", s.sql);
        assert!(!(s.no_lock_timeout && s.transactional), "{}", s.sql);
    }
    assert!(
        all.iter()
            .any(|s| s.no_lock_timeout && s.sql.contains("VALIDATE"))
    );
    assert!(
        all.iter()
            .any(|s| s.no_lock_timeout && s.sql.starts_with("CREATE"))
    );
}

/// Every change a statement names, in statement order; and every change no
/// statement names must be a no-op (`is_no_op`), which the apply log may
/// count as applied.
fn named_changes(diff: &SchemaDiff) -> Vec<u32> {
    let statements = render(diff).unwrap();
    for s in &statements {
        assert_eq!(s.changes.len(), 1, "{}", s.sql);
    }
    let named: Vec<u32> = statements.iter().map(|s| s.changes[0]).collect();
    for (i, change) in diff.changes.iter().enumerate() {
        if !named.contains(&(i as u32)) {
            let no_op = matches!(change, SchemaChange::AlterTable {
                change: TableChange::AlterColumn { from, to, .. }, ..
            } if is_no_op(from, to));
            assert!(no_op, "change {i} renders nothing: {change:?}");
        }
    }
    named
}

#[test]
fn every_statement_names_its_change() {
    // The transactional statements in change order, then the others: the
    // retype of `amount` gives TYPE and COMMENT, that of `a` TYPE, SET NOT
    // NULL and SET DEFAULT; the unique constraint (11) and the VALIDATEs of
    // the check (12) and the foreign key (13) run after the transaction.
    assert_eq!(
        named_changes(&every_change()),
        [
            0, 1, 2, 3, 4, 5, 6, 6, 7, 7, 7, 8, 9, 10, 12, 13, 14, 11, 11, 12, 13
        ]
    );
    assert_eq!(
        named_changes(&diff_of(&partitioned(), partitioned_changes())),
        [0, 1, 2, 3, 4]
    );
    // A no-op renders nothing (here a type spelled otherwise and a new
    // `unsupported` entry); the change after it keeps its own index.
    let b = base();
    let diff = diff_of(
        &b,
        vec![
            alter_column(&b, "a", |c| {
                c.data_type = "int4".into();
                c.unsupported = vec!["storage".into()];
            }),
            add_column(col("z", "integer")),
        ],
    );
    assert_eq!(named_changes(&diff), [1]);
}

#[test]
fn retypes_of_generated_and_included_columns() {
    // A generated column is computed again: no `USING` (refused there).
    let mut b = base();
    b.columns.push(Column {
        generated: Some(GeneratedColumn {
            expression: "(id * 2)".into(),
            stored: true,
        }),
        ..col("g", "integer")
    });
    b.columns.push(Column {
        generated: Some(GeneratedColumn {
            expression: "('x'::text || id)".into(),
            stored: true,
        }),
        ..col("gv", "character varying(10)")
    });
    let statements = rendered(
        &b,
        vec![
            alter_column(&b, "g", |c| c.data_type = "bigint".into()),
            alter_column(&b, "gv", |c| c.data_type = "character varying(20)".into()),
        ],
    );
    assert_eq!(
        rows(&statements),
        [
            row(&t("ALTER COLUMN \"g\" TYPE bigint"), Rewrite, "l"),
            row(
                &t("ALTER COLUMN \"gv\" TYPE character varying(20)"),
                Instant,
                ""
            ),
        ]
    );
    // An index with INCLUDE columns may include any column: rebuilt on a
    // partitioned table (probed), kept on a plain one.
    for (mut table, impact) in [(base(), Instant), (partitioned(), Locking)] {
        table.columns.push(col("w", "character varying(10)"));
        table.indexes = vec![Index {
            unsupported: vec!["include".into()],
            ..index("t_id_inc", &["id"])
        }];
        table.checks.clear();
        let change = alter_column(&table, "w", |c| {
            c.data_type = "character varying(20)".into()
        });
        assert_eq!(rendered(&table, vec![change])[0].impact, impact);
    }
}

#[test]
fn render_quotes_weird_identifiers_pg() {
    let mut table = base();
    table.table = TableRef {
        schema: Some("Cửa hàng".into()),
        ..tref("OrderItems")
    };
    let renamed = TableChange::RenameColumn {
        from: "a".into(),
        column: col("tên khách", "integer"),
    };
    let indexed = TableChange::AddIndex {
        index: index("a\"b", &["tên khách"]),
    };
    let sql: Vec<String> = rendered(&table, vec![renamed, indexed])
        .into_iter()
        .map(|s| s.sql)
        .collect();
    assert_eq!(
        sql,
        [
            "ALTER TABLE \"Cửa hàng\".\"OrderItems\" RENAME COLUMN \"a\" TO \"tên khách\"",
            "CREATE INDEX CONCURRENTLY \"a\"\"b\" ON \"Cửa hàng\".\"OrderItems\" USING btree (\"tên khách\")",
        ]
    );
}

#[test]
fn ddl_failure_maps_55p03() {
    let server = |state: &str| NcError::new(codes::DB_SERVER_ERROR).with_param("sqlstate", state);
    assert_eq!(
        PgDialect.ddl_failure(&server("55P03")),
        DdlFailure::LockTimeout
    );
    assert_eq!(PgDialect.ddl_failure(&server("57014")), DdlFailure::Other);
    let canceled = NcError::new(codes::QUERY_CANCELED).with_param("sqlstate", "55P03");
    assert_eq!(PgDialect.ddl_failure(&canceled), DdlFailure::Other);
}

/// Every kind of change of `base()`, in the order `nc-diff` gives.
fn every_change() -> SchemaDiff {
    let b = base();
    let mut diff = diff_of(
        &b,
        vec![
            TableChange::DropForeignKey {
                fk: fk("fk_old", "a", "r", "id"),
            },
            TableChange::DropCheck {
                check: check("t_cv_check", "(length((cv)::text) < 9)"),
            },
            TableChange::DropIndex {
                index: Index {
                    unique: true,
                    ..index("t_v", &["v"])
                },
            },
            TableChange::DropIndex {
                index: index("t_lower_e", &[]),
            },
            TableChange::DropColumn {
                column: column(&b, "e"),
            },
            TableChange::RenameColumn {
                from: "n".into(),
                column: col("amount", "numeric(10,2)"),
            },
            TableChange::AlterColumn {
                from: col("amount", "numeric(10,2)"),
                to: Column {
                    comment: Some("tiền".into()),
                    ..col("amount", "numeric(12,2)")
                },
                position: None,
            },
            alter_column(&b, "a", |c| {
                c.data_type = "bigint".into();
                c.nullable = false;
                c.default = literal("0");
            }),
            TableChange::SetOption {
                option: TableOption::Tablespace {
                    tablespace: "fast".into(),
                },
            },
            add_column(Column {
                default: expression("now()"),
                ..col("at", "timestamp with time zone")
            }),
            TableChange::AddPrimaryKey { key: pk(&["id"]) },
            TableChange::AddIndex {
                index: unique_constraint("t_cv_key", &["cv"]),
            },
            TableChange::AddCheck {
                check: check("ck", "(a >= 0)"),
            },
            TableChange::AddForeignKey {
                fk: fk("fk_r", "a", "r", "id"),
            },
        ],
    );
    diff.changes.push(SchemaChange::CreateTable {
        table: Table {
            table: tref("log"),
            columns: vec![col("line", "text")],
            indexes: vec![],
            checks: vec![],
            has_rows: None,
            ..base()
        },
    });
    diff
}

fn partitioned_changes() -> Vec<TableChange> {
    let p = partitioned();
    vec![
        TableChange::DropIndex {
            index: index("t_v", &["v"]),
        },
        alter_column(&p, "v", |c| c.data_type = "text".into()),
        alter_column(&p, "a", |c| c.data_type = "bigint".into()),
        TableChange::AddIndex {
            index: index("ix", &["a"]),
        },
        TableChange::AddForeignKey {
            fk: fk("fk", "a", "r", "id"),
        },
    ]
}

fn snapshot(statements: &[DdlStatement]) -> String {
    let lines: Vec<String> = statements
        .iter()
        .map(|s| {
            let mut flags = vec![format!("{:?}", s.impact)];
            flags.extend(s.data_loss.then(|| "data_loss".to_owned()));
            flags.extend(s.requires_lock.then(|| "requires_lock".to_owned()));
            flags.extend((!s.transactional).then(|| "after_transaction".to_owned()));
            let mut line = format!(
                "[{}] {}\n  explain {} {:?}",
                flags.join(", "),
                s.sql,
                s.explain_key,
                s.params
            );
            if let Some(cleanup) = &s.cleanup_on_failure {
                line.push_str(&format!("\n  cleanup {cleanup}"));
            }
            line
        })
        .collect();
    lines.join("\n")
}

#[test]
fn render_snapshots_pg_12_16() {
    for major in [12, 16] {
        let o = opts(pg(major), 5, None);
        let mut statements = PgDialect.render_changes(&every_change(), &o).unwrap();
        statements.extend(
            PgDialect
                .render_changes(&diff_of(&partitioned(), partitioned_changes()), &o)
                .unwrap(),
        );
        insta::assert_snapshot!(format!("pg_render_{major}"), snapshot(&statements));
    }
}

#[test]
fn statements_outside_the_transaction_run_after_it() {
    let statements = render(&every_change()).unwrap();
    let first_later = statements.iter().position(|s| !s.transactional).unwrap();
    assert!(statements[first_later..].iter().all(|s| !s.transactional));
    // The unique index dropped while a later change drops a column
    // stays in the transaction.
    assert!(
        statements
            .iter()
            .any(|s| s.sql == "DROP INDEX \"public\".\"t_v\"" && s.transactional)
    );

    let b = base();
    let alone = rendered(
        &b,
        vec![TableChange::DropIndex {
            index: index("t_v", &["v"]),
        }],
    );
    assert!(!alone[0].transactional);
    for later in [
        TableChange::DropColumn {
            column: column(&b, "a"),
        },
        alter_column(&b, "a", |c| c.data_type = "bigint".into()),
        TableChange::RenameIndex {
            from: "t_lower_e".into(),
            index: index("t_v", &[]),
        },
        TableChange::AddPrimaryKey { key: pk(&["id"]) },
    ] {
        let statements = rendered(
            &b,
            vec![
                TableChange::DropIndex {
                    index: index("t_v", &["v"]),
                },
                later,
            ],
        );
        assert_eq!(statements[0].sql, "DROP INDEX \"public\".\"t_v\"");
        assert!(statements[0].transactional);
    }
    // A later comment or added column does not meet the index.
    let statements = rendered(
        &b,
        vec![
            TableChange::DropIndex {
                index: index("t_v", &["v"]),
            },
            add_column(col("z", "integer")),
            alter_column(&b, "a", |c| c.comment = Some("x".into())),
        ],
    );
    assert_eq!(
        statements.last().unwrap().sql,
        "DROP INDEX CONCURRENTLY \"public\".\"t_v\""
    );
    assert!(statements.last().unwrap().no_lock_timeout);

    // A foreign key to the table's own new unique key waits for it.
    let statements = rendered(
        &b,
        vec![
            TableChange::AddIndex {
                index: unique_constraint("t_a_key", &["a"]),
            },
            TableChange::AddForeignKey {
                fk: fk("fk_self", "id", "t", "a"),
            },
        ],
    );
    assert!(
        statements.iter().all(|s| !s.transactional),
        "{statements:?}"
    );
    assert!(
        statements[0]
            .sql
            .starts_with("CREATE UNIQUE INDEX CONCURRENTLY")
    );
    assert!(statements[1].sql.contains("USING INDEX"));
    assert!(statements[2].sql.ends_with("NOT VALID"));
    assert_eq!(
        statements[2].cleanup_on_failure.as_deref(),
        Some("ALTER TABLE \"public\".\"t\" DROP CONSTRAINT IF EXISTS \"fk_self\"")
    );
    assert!(statements[3].sql.contains("VALIDATE"));
    // To another table it stays in the transaction.
    let statements = rendered(
        &b,
        vec![
            TableChange::AddIndex {
                index: unique_constraint("t_a_key", &["a"]),
            },
            TableChange::AddForeignKey {
                fk: fk("fk_r", "id", "r", "id"),
            },
        ],
    );
    assert!(statements[0].sql.ends_with("NOT VALID") && statements[0].transactional);
}

#[test]
fn retype_labels_follow_the_table() {
    let b = base();
    let grow = |table: &Table, name: &str| {
        let change = alter_column(table, name, |c| {
            c.data_type = "character varying(40)".into()
        });
        rendered(table, vec![change])[0].impact
    };
    assert_eq!(grow(&b, "v"), Instant);
    assert_eq!(grow(&b, "cv"), Locking);
    // The check names the column under its old name.
    let renamed = TableChange::RenameColumn {
        from: "cv".into(),
        column: col("code", "character varying(10)"),
    };
    let retyped = TableChange::AlterColumn {
        from: col("code", "character varying(10)"),
        to: col("code", "character varying(40)"),
        position: None,
    };
    assert_eq!(rendered(&b, vec![renamed, retyped])[1].impact, Locking);
    // A partial index names it in its predicate.
    let mut partial = b.clone();
    partial.indexes.push(Index {
        predicate: Some("(v IS NOT NULL)".into()),
        ..index("t_id", &["id"])
    });
    partial.checks.clear();
    assert_eq!(grow(&partial, "v"), Locking);
    // A changed collation rebuilds the plain index.
    let recollated = alter_column(&b, "v", |c| c.collation = Some("C".into()));
    let statements = rendered(&b, vec![recollated]);
    assert_eq!(
        (statements[0].sql.as_str(), statements[0].impact),
        (
            t("ALTER COLUMN \"v\" TYPE character varying(10) COLLATE \"C\"").as_str(),
            Locking
        )
    );
    // An exclusion constraint or an unknown table may hide anything.
    let mut excluded = b.clone();
    excluded.unsupported.push("exclusion".into());
    excluded.columns.push(col("w", "character varying(10)"));
    assert_eq!(grow(&excluded, "w"), Locking);
    let mut unknown = diff_of(
        &b,
        vec![alter_column(&b, "v", |c| c.data_type = "text".into())],
    );
    unknown.tables.clear();
    assert_eq!(render(&unknown).unwrap()[0].impact, Locking);
    // Precision growth keeps the rows.
    let mut times = b.clone();
    times.columns.push(col("at", "timestamp(3) with time zone"));
    let change = alter_column(&times, "at", |c| {
        c.data_type = "timestamp(6) with time zone".into()
    });
    assert_eq!(rendered(&times, vec![change])[0].impact, Instant);
}

mod text;
mod validate;
