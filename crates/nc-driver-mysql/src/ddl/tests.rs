//! What each change renders to, per server and table. Key changes are in
//! [`keys`].

mod keys;

use super::table::*;
use super::types::*;
use super::*;
use nc_core::ddl::SqlProduct;
use nc_core::model::{
    Check, Column, ColumnDefault, ColumnPosition, ElementId, GeneratedColumn, Index, IndexPart,
    PrimaryKey, TableOption, TableOptions,
};

const INPLACE: &str = ", ALGORITHM=INPLACE, LOCK=NONE";
const INSTANT: &str = ", ALGORITHM=INSTANT";

fn server(product: SqlProduct, (major, minor, patch): (u16, u16, u16)) -> ServerVersion {
    ServerVersion {
        product,
        major,
        minor,
        patch,
    }
}

fn mysql(major: u16, minor: u16, patch: u16) -> ServerVersion {
    server(SqlProduct::MySql, (major, minor, patch))
}

fn v5_7() -> ServerVersion {
    mysql(5, 7, 44)
}

fn v8_0_36() -> ServerVersion {
    mysql(8, 0, 36)
}

/// The columns of the impact table.
fn matrix() -> [ServerVersion; 6] {
    [
        v5_7(),
        mysql(8, 0, 11),
        mysql(8, 0, 28),
        v8_0_36(),
        mysql(8, 4, 3),
        server(SqlProduct::MariaDb, (10, 11, 6)),
    ]
}

fn opts(server: ServerVersion, lock_timeout_secs: u32) -> DdlOptions {
    DdlOptions {
        server,
        lock_mode: LockMode::Safe,
        lock_timeout_secs,
        statement_timeout_secs: None,
    }
}

fn tref(name: &str) -> TableRef {
    TableRef {
        database: "shop".into(),
        schema: None,
        name: name.into(),
    }
}

fn column(name: &str, data_type: &str) -> Column {
    Column {
        id: ElementId(name.into()),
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

fn with(mut c: Column, edit: impl FnOnce(&mut Column)) -> Column {
    edit(&mut c);
    c
}

fn not_null(c: Column) -> Column {
    with(c, |c| c.nullable = false)
}

fn literal(value: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Literal {
        value: value.into(),
    })
}

fn expression(sql: &str) -> Option<ColumnDefault> {
    Some(ColumnDefault::Expression { sql: sql.into() })
}

fn generated(expression: &str, stored: bool) -> Option<GeneratedColumn> {
    Some(GeneratedColumn {
        expression: expression.into(),
        stored,
    })
}

fn after(column: &str) -> ColumnPosition {
    ColumnPosition::After {
        column: column.into(),
    }
}

fn add(column: Column, position: ColumnPosition) -> TableChange {
    TableChange::AddColumn { column, position }
}

fn change(from: &Column, edit: impl FnOnce(&mut Column)) -> TableChange {
    TableChange::AlterColumn {
        from: from.clone(),
        to: with(from.clone(), edit),
        position: None,
    }
}

fn retype(from: &str, to: &str) -> TableChange {
    change(&column("c", from), |c| c.data_type = to.into())
}

/// `total` from int to bigint: in a group with a change of `c`, as one
/// statement cannot change a column it adds (1054, Task-6 fix round 4).
fn total_wider() -> TableChange {
    change(&column("total", "int"), |c| c.data_type = "bigint".into())
}

fn option(option: TableOption) -> TableChange {
    TableChange::SetOption { option }
}

fn convert(columns: &[&str]) -> TableChange {
    TableChange::ConvertCharset {
        charset: "utf8mb4".into(),
        collation: Some("utf8mb4_unicode_ci".into()),
        affected_columns: columns.iter().map(|c| (*c).to_owned()).collect(),
    }
}

fn alter(change: TableChange) -> SchemaChange {
    in_group(change, None)
}

fn in_group(change: TableChange, group: Option<u32>) -> SchemaChange {
    SchemaChange::AlterTable {
        table: tref("orders"),
        has_rows: None,
        change,
        group,
    }
}

/// Changes of [`orders`].
fn diff(changes: Vec<SchemaChange>) -> SchemaDiff {
    SchemaDiff {
        changes,
        tables: vec![orders()],
    }
}

/// An ordinary InnoDB table.
fn orders() -> Table {
    let mut t = table(vec![
        not_null(column("id", "int")),
        column("note", "varchar(20)"),
        column("total", "int"),
    ]);
    t.options.engine = Some("InnoDB".into());
    t.options.charset = Some("utf8mb4".into());
    t
}

fn try_render(
    changes: Vec<SchemaChange>,
    server: ServerVersion,
    lock_mode: LockMode,
) -> NcResult<Vec<DdlStatement>> {
    let opts = DdlOptions {
        lock_mode,
        ..opts(server, 5)
    };
    MySqlDialect.render_changes(&diff(changes), &opts)
}

/// The one statement `change` of `table` renders to.
fn one_of(table: Table, change: TableChange, server: ServerVersion) -> DdlStatement {
    let diff = SchemaDiff {
        changes: vec![alter(change)],
        tables: vec![table],
    };
    let mut s = MySqlDialect
        .render_changes(&diff, &opts(server, 5))
        .unwrap();
    assert_eq!(s.len(), 1, "{s:?}");
    s.remove(0)
}

/// The one statement `change` renders to.
fn one(change: TableChange, server: ServerVersion) -> DdlStatement {
    let mut s = try_render(vec![alter(change)], server, LockMode::Safe).unwrap();
    assert_eq!(s.len(), 1, "{s:?}");
    s.remove(0)
}

/// Its SQL after `ALTER TABLE ..`, without the clause.
fn body(change: TableChange, server: ServerVersion) -> String {
    let sql = one(change, server).sql;
    let sql = sql.strip_prefix("ALTER TABLE `shop`.`orders` ").unwrap();
    let sql = sql.strip_suffix(INPLACE).unwrap_or(sql);
    sql.strip_suffix(INSTANT).unwrap_or(sql).to_owned()
}

fn issues(changes: Vec<SchemaChange>, server: ServerVersion) -> Vec<(String, String)> {
    MySqlDialect
        .validate_design(&table(vec![]), &diff(changes), &server)
        .into_iter()
        .map(|i| {
            let params: Vec<String> = i.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            (i.code, params.join(" "))
        })
        .collect()
}

fn table(columns: Vec<Column>) -> Table {
    Table {
        id: ElementId("t".into()),
        table: tref("orders"),
        columns,
        primary_key: None,
        indexes: vec![],
        foreign_keys: vec![],
        checks: vec![],
        options: TableOptions::default(),
        referenced_by: vec![],
        has_rows: Some(false),
        unsupported: vec![],
    }
}

fn index(name: &str, column: &str) -> Index {
    Index {
        id: ElementId(name.into()),
        name: name.into(),
        parts: vec![IndexPart {
            column: Some(column.into()),
            expression: None,
            length: None,
            descending: false,
        }],
        unique: false,
        method: None,
        is_constraint: false,
        predicate: None,
        unsupported: vec![],
    }
}

fn primary_key(column: &str) -> PrimaryKey {
    PrimaryKey {
        id: ElementId("pk".into()),
        name: None,
        columns: vec![column.into()],
        unsupported: vec![],
    }
}

/// Every kind of column and option change, named.
fn every_change() -> Vec<(&'static str, TableChange)> {
    let c = column("c", "int");
    let note = column("note", "varchar(20)");
    let twice = with(column("twice", "int"), |c| {
        c.generated = generated("`c` * 2", true)
    });
    let moved = |position| TableChange::AlterColumn {
        from: c.clone(),
        to: c.clone(),
        position: Some(position),
    };
    vec![
        ("add last", add(c.clone(), ColumnPosition::Last)),
        ("add first", add(c.clone(), ColumnPosition::First)),
        ("add after", add(c.clone(), after("id"))),
        (
            "add virtual",
            add(
                with(c.clone(), |c| c.generated = generated("`id` + 1", false)),
                ColumnPosition::Last,
            ),
        ),
        ("add stored", add(twice.clone(), ColumnPosition::Last)),
        (
            "add auto_increment",
            add(
                with(not_null(c.clone()), |c| c.auto_increment = true),
                ColumnPosition::First,
            ),
        ),
        (
            "add expression default",
            add(
                with(c.clone(), |c| c.default = expression("(1 + 1)")),
                ColumnPosition::Last,
            ),
        ),
        ("drop", TableChange::DropColumn { column: c.clone() }),
        (
            "rename",
            TableChange::RenameColumn {
                from: "old".into(),
                column: c.clone(),
            },
        ),
        (
            "rename stored",
            TableChange::RenameColumn {
                from: "old".into(),
                column: twice.clone(),
            },
        ),
        ("set default", change(&c, |c| c.default = literal("5"))),
        (
            "drop default",
            change(
                &with(not_null(c.clone()), |c| c.default = literal("5")),
                |c| c.default = None,
            ),
        ),
        (
            "default now",
            change(&column("at", "datetime"), |c| {
                c.default = expression("CURRENT_TIMESTAMP")
            }),
        ),
        (
            "on update",
            change(&column("at", "datetime"), |c| {
                c.on_update = Some("CURRENT_TIMESTAMP".into())
            }),
        ),
        ("comment", change(&note, |c| c.comment = Some("hi".into()))),
        (
            "comment of stored",
            change(&twice, |c| c.comment = Some("hi".into())),
        ),
        ("varchar growth", retype("varchar(20)", "varchar(40)")),
        (
            "varchar crossing 255 bytes",
            retype("varchar(20)", "varchar(80)"),
        ),
        ("not null", change(&c, |c| c.nullable = false)),
        (
            "nullable",
            change(&not_null(c.clone()), |c| c.nullable = true),
        ),
        ("type wider", retype("int", "bigint")),
        ("type narrower", retype("bigint", "int")),
        (
            "labels appended",
            retype("enum('a','b')", "enum('a','b','c')"),
        ),
        ("label removed", retype("enum('a','b')", "enum('a')")),
        (
            "auto_increment on",
            change(&not_null(c.clone()), |c| c.auto_increment = true),
        ),
        (
            "auto_increment off",
            change(
                &with(not_null(c.clone()), |c| c.auto_increment = true),
                |c| c.auto_increment = false,
            ),
        ),
        (
            "collation",
            change(&note, |c| c.collation = Some("utf8mb4_bin".into())),
        ),
        (
            "charset",
            change(&note, |c| c.charset = Some("latin1".into())),
        ),
        ("move first", moved(ColumnPosition::First)),
        ("move after", moved(after("note"))),
        (
            "default charset",
            option(TableOption::DefaultCharset {
                charset: "utf8mb4".into(),
                collation: Some("utf8mb4_bin".into()),
            }),
        ),
        (
            "table comment",
            option(TableOption::Comment {
                comment: Some("it's".into()),
            }),
        ),
        (
            "auto_increment value",
            option(TableOption::AutoIncrement { value: 100 }),
        ),
        (
            "engine",
            option(TableOption::Engine {
                engine: "MyISAM".into(),
            }),
        ),
        ("convert", convert(&["note"])),
    ]
}

fn named(name: &str) -> TableChange {
    every_change()
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap_or_else(|| panic!("no change {name}"))
        .1
}

/// Per server of [`matrix`]: `n` for `ALGORITHM=INSTANT`, `p` for
/// `ALGORITHM=INPLACE, LOCK=NONE`, then the impact. Where a real 5.7.44,
/// 8.0.28 or 8.0.46 refuses `p`, the impact is Locking.
#[test]
fn mysql_impact_table() {
    const I: Impact = Impact::Instant;
    const P: Impact = Impact::InPlace;
    const R: Impact = Impact::Rewrite;
    const L: Impact = Impact::Locking;
    let same = |impact| [('p', impact); 6];
    let p_then_n = |first, n_from: usize| {
        let mut row = [('n', I); 6];
        row[..n_from].fill(('p', first));
        row
    };
    type Row = (&'static str, [(char, Impact); 6], bool);
    let rows: Vec<Row> = vec![
        ("add last", p_then_n(R, 2), false),
        ("add first", p_then_n(R, 3), false),
        ("add after", p_then_n(R, 3), false),
        ("add virtual", p_then_n(I, 2), false),
        ("add stored", same(L), false),
        ("add auto_increment", same(L), false),
        ("add expression default", same(L), false),
        ("drop", p_then_n(R, 3), true),
        ("rename", p_then_n(P, 2), false),
        (
            "rename stored",
            [('p', L), ('p', P), ('n', I), ('n', I), ('n', I), ('n', I)],
            false,
        ),
        ("set default", p_then_n(I, 2), false),
        ("drop default", p_then_n(I, 2), false),
        ("default now", p_then_n(I, 2), false),
        ("on update", p_then_n(I, 2), false),
        ("comment", same(P), false),
        (
            "comment of stored",
            [('p', L), ('p', L), ('p', P), ('p', P), ('p', P), ('p', P)],
            false,
        ),
        ("varchar growth", same(P), false),
        ("varchar crossing 255 bytes", same(L), false),
        ("not null", same(R), true),
        ("nullable", same(R), false),
        ("type wider", same(L), false),
        ("type narrower", same(L), true),
        ("labels appended", p_then_n(I, 2), false),
        ("label removed", same(L), true),
        // A row holding 0 gets a new number.
        ("auto_increment on", same(L), true),
        ("auto_increment off", same(L), false),
        ("collation", same(L), false),
        ("charset", same(L), true),
        ("move first", same(R), false),
        ("move after", same(R), false),
        ("default charset", same(I), false),
        ("table comment", same(I), false),
        ("auto_increment value", same(I), false),
        ("engine", same(L), false),
        ("convert", same(L), true),
    ];
    let names: Vec<&str> = rows.iter().map(|(n, ..)| *n).collect();
    let all: Vec<&str> = every_change().iter().map(|(n, _)| *n).collect();
    assert_eq!(names, all);
    for (name, expected, data_loss) in rows {
        for (server, (clause, impact)) in matrix().into_iter().zip(expected) {
            let at = format!("{name} on {server:?}");
            let s = one(named(name), server);
            let suffix = if clause == 'n' { INSTANT } else { INPLACE };
            assert!(s.sql.ends_with(suffix), "{at}: {}", s.sql);
            assert_eq!(s.sql.matches("ALGORITHM=").count(), 1, "{at}");
            assert_eq!(s.impact, impact, "{at}");
            assert_eq!(s.data_loss, data_loss, "{at}");
            assert!(!s.transactional && !s.requires_lock, "{at}");
        }
    }
}

#[test]
fn table_statements_carry_no_clause() {
    let columns = vec![not_null(column("id", "int"))];
    let changes = vec![
        SchemaChange::CreateTable {
            table: table(columns),
        },
        SchemaChange::RenameTable {
            from: tref("orders"),
            to: "orders 2".into(),
        },
        SchemaChange::DropTable {
            table: tref("orders"),
        },
    ];
    for server in matrix() {
        let s = try_render(changes.clone(), server, LockMode::Safe).unwrap();
        let sql: Vec<&str> = s.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(
            sql,
            [
                "CREATE TABLE `shop`.`orders` (\n  `id` int NOT NULL\n)",
                "RENAME TABLE `shop`.`orders` TO `shop`.`orders 2`",
                "DROP TABLE `shop`.`orders`",
            ]
        );
        assert!(s.iter().all(|s| s.impact == Impact::Instant));
        let loss: Vec<bool> = s.iter().map(|s| s.data_loss).collect();
        assert_eq!(loss, [false, false, true]);
    }
}

#[test]
fn create_table_emits_only_the_options_set() {
    let mut t = table(vec![column("a", "int"), column("b", "varchar(20)")]);
    t.options = TableOptions {
        engine: Some("InnoDB".into()),
        charset: Some("utf8mb3".into()),
        collation: Some("utf8mb3_bin".into()),
        comment: Some("a\\b'c".into()),
        auto_increment: Some(7),
        ..TableOptions::default()
    };
    let create = |t: &Table, server| {
        let changes = vec![SchemaChange::CreateTable { table: t.clone() }];
        try_render(changes, server, LockMode::Safe).map(|mut s| s.remove(0).sql)
    };
    assert_eq!(
        create(&t, v5_7()).unwrap(),
        "CREATE TABLE `shop`.`orders` (\n  `a` int NULL,\n  `b` varchar(20) NULL\n) \
         ENGINE=InnoDB DEFAULT CHARSET=utf8 COLLATE=utf8_bin COMMENT='a\\\\b''c' \
         AUTO_INCREMENT=7"
    );
    // What cannot be rendered is refused: keys too when they hold what the
    // model cannot (see `keys::read_only_keys_are_never_restated`).
    for edit in [
        (|t| t.options.partition = Some("PARTITION BY HASH (a)".into())) as fn(&mut Table),
        |t| t.options.tablespace = Some("ts".into()),
        |t| t.unsupported.push("row_format=COMPRESSED".into()),
        |t| {
            t.columns[0].nullable = false;
            t.primary_key = Some(PrimaryKey {
                unsupported: vec!["prefix".into()],
                ..primary_key("a")
            })
        },
        |t| {
            t.indexes.push(Index {
                unsupported: vec!["comment".into()],
                ..index("ix", "a")
            })
        },
        |t| {
            t.checks.push(Check {
                id: ElementId("ck".into()),
                name: "ck".into(),
                expression: "a > 0".into(),
                unsupported: vec!["not_enforced".into()],
            })
        },
    ] {
        let mut t = t.clone();
        edit(&mut t);
        assert!(create(&t, v8_0_36()).is_err());
    }
}

#[test]
fn session_setup_sets_lock_wait_timeout_and_backslash_escapes() {
    assert_eq!(
        MySqlDialect.ddl_session_setup(&opts(v8_0_36(), 5)),
        [
            "SET SESSION lock_wait_timeout = 5",
            "SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', \
             @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','))",
        ]
    );
}

#[test]
fn allow_locking_drops_algorithm_and_lock() {
    for server in matrix() {
        for (name, change) in every_change() {
            let safe = one(change.clone(), server.clone());
            let mut s =
                try_render(vec![alter(change)], server.clone(), LockMode::AllowLocking).unwrap();
            let s = s.remove(0);
            assert!(!s.sql.contains("ALGORITHM="), "{name}: {}", s.sql);
            assert!(!s.sql.contains("LOCK="), "{name}: {}", s.sql);
            assert!(safe.sql.starts_with(&s.sql), "{name}");
            assert_eq!((s.impact, s.data_loss), (safe.impact, safe.data_loss));
        }
    }
}

#[test]
fn rename_column_57_uses_change_column_with_full_definition() {
    let c = with(not_null(column("total", "decimal(10,2)")), |c| {
        c.default = literal("0.00");
        c.comment = Some("tổng".into());
    });
    let rename = || TableChange::RenameColumn {
        from: "amount".into(),
        column: c.clone(),
    };
    assert_eq!(
        body(rename(), v5_7()),
        "CHANGE COLUMN `amount` `total` decimal(10,2) NOT NULL DEFAULT '0.00' COMMENT 'tổng'"
    );
    assert_eq!(
        body(rename(), mysql(8, 0, 11)),
        "RENAME COLUMN `amount` TO `total`"
    );
}

#[test]
fn modify_column_keeps_collation_on_update_and_comment() {
    let c = with(not_null(column("at", "timestamp(3)")), |c| {
        c.default = expression("CURRENT_TIMESTAMP(3)");
        c.on_update = Some("CURRENT_TIMESTAMP(3)".into());
        c.comment = Some("khi nào".into());
    });
    assert_eq!(
        body(change(&c, |c| c.nullable = true), v5_7()),
        "MODIFY COLUMN `at` timestamp(3) NULL DEFAULT CURRENT_TIMESTAMP(3) \
         ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'khi nào'"
    );
    let c = with(column("code", "varchar(20)"), |c| {
        c.charset = Some("utf8mb3".into());
        c.collation = Some("utf8mb3_bin".into());
        c.default = literal("x");
        c.comment = Some("mã".into());
    });
    let grow = || change(&c, |c| c.data_type = "varchar(40)".into());
    assert_eq!(
        body(grow(), v8_0_36()),
        "MODIFY COLUMN `code` varchar(40) CHARACTER SET utf8mb3 COLLATE utf8mb3_bin \
         NULL DEFAULT 'x' COMMENT 'mã'"
    );
    for old in [v5_7(), mysql(8, 0, 28)] {
        assert!(body(grow(), old).contains(" CHARACTER SET utf8 COLLATE utf8_bin "));
    }
    let c = with(not_null(column("twice", "bigint unsigned")), |c| {
        c.generated = generated("`qty` * 2", true)
    });
    assert_eq!(
        body(change(&c, |c| c.comment = Some("k".into())), v8_0_36()),
        "MODIFY COLUMN `twice` bigint unsigned GENERATED ALWAYS AS (`qty` * 2) STORED \
         NOT NULL COMMENT 'k'"
    );
    let c = with(not_null(column("id", "int")), |c| c.auto_increment = true);
    let moved = TableChange::AlterColumn {
        from: c.clone(),
        to: c,
        position: Some(after("note")),
    };
    assert_eq!(
        body(moved, v8_0_36()),
        "MODIFY COLUMN `id` int NOT NULL AUTO_INCREMENT AFTER `note`"
    );
}

#[test]
fn redefinition_with_unsupported_attribute_is_refused() {
    let hidden = with(column("c", "int"), |c| {
        c.unsupported = vec!["invisible".into()]
    });
    let retype = change(&hidden, |c| c.data_type = "bigint".into());
    let refused = [(
        codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
        "attribute=invisible column=c".to_owned(),
    )];
    assert_eq!(issues(vec![alter(retype.clone())], v8_0_36()), refused);
    let e = try_render(vec![alter(retype.clone())], v8_0_36(), LockMode::Safe).unwrap_err();
    assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);
    assert_eq!(e.params["count"], "1");
    // Even when the draft lost the note about it.
    let mut forgotten = retype;
    if let TableChange::AlterColumn { to, .. } = &mut forgotten {
        to.unsupported.clear();
    }
    assert_eq!(issues(vec![alter(forgotten)], v8_0_36()), refused);

    let comment = change(&column("d", "int"), |c| c.comment = Some("x".into()));
    assert_eq!(issues(vec![alter(comment)], v8_0_36()), []);
    // These do not state the definition again.
    let default = change(&hidden, |c| c.default = literal("1"));
    let drop = TableChange::DropColumn {
        column: hidden.clone(),
    };
    let rename = TableChange::RenameColumn {
        from: "b".into(),
        column: hidden,
    };
    for kept in [default, drop, rename.clone()] {
        assert_eq!(issues(vec![alter(kept)], v8_0_36()), []);
    }
    // `CHANGE COLUMN` does.
    assert_eq!(issues(vec![alter(rename)], v5_7()), refused);
}

#[test]
fn invalid_types_are_refused() {
    let add_type = |t: &str| alter(add(column("c", t), ColumnPosition::Last));
    for good in [
        "int",
        "INT(11) unsigned",
        "int(5) unsigned zerofill",
        "tinyint(1)",
        "decimal",
        "decimal(10,2)",
        "double",
        "float(7,3) unsigned",
        "bit(3)",
        "char",
        "varchar(20)",
        "varbinary(20)",
        "mediumtext",
        "longblob",
        "enum('a','it''s','x,y')",
        "set('a')",
        "year",
        "datetime(6)",
        "json",
        "geomcollection",
        "point",
    ] {
        assert_eq!(issues(vec![add_type(good)], v8_0_36()), [], "{good}");
    }
    for bad in [
        "",
        "foo",
        "serial",
        "varchar",
        "varchar(x)",
        "varchar(20",
        "varchar(20) charset latin1",
        "decimal(1,2,3)",
        "text(5)",
        "json(1)",
        "enum",
        "enum()",
        "enum(a)",
        "enum('a)",
        "enum('a\\')",
        "enum('a' 'b')",
        "int unsigned unsigned",
        "varchar(5) unsigned",
        "int, DROP COLUMN b",
        "int NOT NULL",
        "int /* x */",
        "int -- ",
    ] {
        let found = issues(vec![add_type(bad)], v8_0_36());
        assert_eq!(found.len(), 1, "{bad}: {found:?}");
        assert_eq!(found[0].0, codes::DDL_INVALID_TYPE, "{bad}");
        assert_eq!(found[0].1, format!("column=c data_type={bad}"));
    }
}

/// An expression that ends its clause could drop a column or comment out
/// `ALGORITHM` under a harmless label.
#[test]
fn expressions_stay_inside_their_clause() {
    let check = |sql: &str| {
        let c = with(column("c", "int"), |c| c.default = expression(sql));
        issues(vec![alter(add(c, ColumnPosition::Last))], v8_0_36())
    };
    for good in [
        "CURRENT_TIMESTAMP",
        "(concat('a;,)#-- ', `x,y`))",
        "b'101'",
        "0xFF00",
        "(1 - -1)",
        " (1) ",
        "-1",
        "+1.5e-3",
        ".5",
        "'it''s; --'",
        "x'4142'",
        "_utf8mb4'a'",
        "_utf8mb4 X'41'",
        "NULL",
        "true",
        "now()",
        "NOW(6)",
        "current_timestamp()",
        "LOCALTIMESTAMP",
    ] {
        assert_eq!(check(good), [], "{good}");
    }
    for bad in [
        "",
        "1, DROP COLUMN b",
        "1; DROP TABLE t",
        "(1",
        "1)",
        "1 -- ",
        "1 --",
        "1 #",
        "1 /* x",
        "'a",
        "('a\\')",
        // Valid SQL, but more than a default.
        "(0) NOT NULL",
        "(0) NOT NULL COMMENT 'x'",
        "(0) UNIQUE KEY COMMENT (1)",
        "0 UNIQUE",
        "0 NOT NULL",
        "CURRENT_TIMESTAMP NOT NULL",
        "CURRENT_TIMESTAMP  NOT NULL",
        "CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP",
        "now() NOT NULL",
        "now() + (1)",
        "now",
        "'a' COLLATE utf8mb4_bin",
        "'a' 'b'",
        "_utf8mb4 'a' UNIQUE",
        "b'1' UNIQUE",
        "0x41 UNIQUE",
        "NULL UNIQUE",
        "1 + 1",
        "uuid()",
        "`a`",
        // With `ANSI_QUOTES` the name ends at the first quote after `\\`.
        r#"("a\") NOT NULL CHECK (id <> '"' and id <> '\'')"#,
        r#"("a\")"#,
        "(1 --\u{7f})",
        "(1 --\u{1})",
        "1 --\u{7f}",
    ] {
        assert_eq!(
            check(bad),
            [(
                codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
                "attribute=default column=c".to_owned()
            )],
            "{bad}"
        );
    }
    let c = with(column("c", "int"), |c| {
        c.generated = generated("1) STORED, DROP COLUMN b --", false);
    });
    let found = issues(vec![alter(add(c, ColumnPosition::Last))], v8_0_36());
    assert_eq!(found[0].1, "attribute=generated column=c");
    // `ON UPDATE` takes the current time only.
    let updated = |sql: &str| {
        let c = change(&column("at", "datetime"), |c| {
            c.on_update = Some(sql.into())
        });
        issues(vec![alter(c)], v8_0_36())
    };
    for good in ["CURRENT_TIMESTAMP", "current_timestamp()", "NOW(6)"] {
        assert_eq!(updated(good), [], "{good}");
    }
    for bad in ["CURRENT_TIMESTAMP NOT NULL", "(now())", "1", "now", ""] {
        assert_eq!(updated(bad)[0].1, "attribute=on_update column=at", "{bad}");
    }
}

/// Without `explicit_defaults_for_timestamp` the server would give such a
/// column `DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP`.
#[test]
fn timestamp_without_default_is_refused_on_old_servers() {
    let c = not_null(column("at", "timestamp"));
    let add = |c: &Column| vec![alter(add(c.clone(), ColumnPosition::Last))];
    let refused = "attribute=timestamp_without_default column=at";
    for old in [v5_7(), server(SqlProduct::MariaDb, (10, 6, 18))] {
        assert_eq!(issues(add(&c), old)[0].1, refused);
    }
    for new in [v8_0_36(), server(SqlProduct::MariaDb, (10, 11, 6))] {
        assert_eq!(issues(add(&c), new), []);
    }
    for fine in [
        column("at", "timestamp"),
        with(c.clone(), |c| c.default = expression("CURRENT_TIMESTAMP")),
    ] {
        assert_eq!(issues(add(&fine), v5_7()), []);
    }

    // Every way to such a column: `ALTER COLUMN .. DROP DEFAULT` adds the
    // attributes as well.
    let dated = with(c.clone(), |c| c.default = literal("2020-01-01 00:00:00"));
    let drop_default = |c: &Column| change(c, |c| c.default = None);
    let precise = with(dated.clone(), |c| c.data_type = "timestamp(3)".into());
    let mut created = orders();
    created.columns.push(c.clone());
    let paths = [
        vec![alter(drop_default(&dated))],
        vec![alter(drop_default(&precise))],
        vec![alter(change(&column("at", "timestamp"), |c| {
            c.nullable = false
        }))],
        vec![alter(change(&not_null(column("at", "datetime")), |c| {
            c.data_type = "timestamp".into()
        }))],
        vec![alter(change(&c, |c| c.comment = Some("x".into())))],
        vec![alter(TableChange::RenameColumn {
            from: "old".into(),
            column: c.clone(),
        })],
        vec![
            in_group(named("add last"), Some(1)),
            in_group(drop_default(&dated), Some(1)),
        ],
        vec![SchemaChange::CreateTable { table: created }],
    ];
    for changes in paths {
        let found = issues(changes.clone(), v5_7());
        assert_eq!(found.len(), 1, "{changes:?}");
        assert!(found[0].1.contains(refused), "{found:?}");
        assert!(try_render(changes.clone(), v5_7(), LockMode::Safe).is_err());
        assert_eq!(issues(changes, v8_0_36()), []);
    }
    // NULL is a default like any other.
    let nullable = with(dated, |c| c.nullable = true);
    assert_eq!(
        body(drop_default(&nullable), v5_7()),
        "ALTER COLUMN `at` SET DEFAULT NULL"
    );
}

/// 8.0 runs the rename of a column a foreign key points at in place only.
#[test]
fn renaming_a_referenced_column_runs_in_place() {
    use nc_core::model::{FkAction, ForeignKey, InboundForeignKey};
    let rename = |from: &str, to: &str| {
        alter(TableChange::RenameColumn {
            from: from.into(),
            column: not_null(column(to, "int")),
        })
    };
    let own = |ref_column: &str| ForeignKey {
        id: ElementId("fk".into()),
        name: "fk_parent".into(),
        columns: vec!["total".into()],
        ref_table: tref("orders"),
        ref_columns: vec![ref_column.into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
        unsupported: vec![],
    };
    let mut inbound = orders();
    inbound.referenced_by.push(InboundForeignKey {
        name: "fk_order".into(),
        table: tref("items"),
        columns: vec!["order_id".into()],
        // The server keeps the case the key was written with.
        ref_columns: vec!["ID".into()],
    });
    let mut own_key = orders();
    own_key.foreign_keys.push(own("id"));
    let render = |t: &Table, changes: Vec<SchemaChange>, server| -> Vec<(bool, Impact)> {
        let diff = SchemaDiff {
            changes,
            tables: vec![t.clone()],
        };
        let mut tables = Tables::of(&diff);
        let opts = opts(server, 5);
        diff.changes
            .iter()
            .map(|c| {
                let SchemaChange::AlterTable { table, change, .. } = c else {
                    tables.apply(c);
                    return (false, Impact::Instant);
                };
                // Foreign key changes are only followed here.
                let s = match change {
                    TableChange::RenameColumn { .. } => {
                        alter_table(table, tables.get(table), None, &[change], &opts).unwrap()
                    }
                    _ => DdlStatement::new("", Impact::Instant, ""),
                };
                tables.apply(c);
                (s.sql.ends_with(INSTANT), s.impact)
            })
            .collect()
    };
    let in_place = (false, Impact::InPlace);
    let instant = (true, Impact::Instant);
    for t in [&inbound, &own_key] {
        // Again under the new name, which the key follows.
        let twice = vec![rename("id", "a"), rename("a", "b")];
        assert_eq!(render(t, twice.clone(), v8_0_36()), [in_place, in_place]);
        assert_eq!(render(t, twice, v5_7()), [in_place, in_place]);
        // The key's own column, and one no key has.
        let others = vec![rename("total", "a"), rename("note", "b")];
        assert_eq!(render(t, others, v8_0_36()), [instant, instant]);
    }
    let without = vec![
        alter(TableChange::DropForeignKey { fk: own("id") }),
        rename("id", "a"),
    ];
    assert_eq!(render(&own_key, without, v8_0_36())[1], instant);
    let added = vec![
        alter(TableChange::AddForeignKey { fk: own("id") }),
        rename("id", "a"),
    ];
    assert_eq!(render(&orders(), added, v8_0_36())[1], in_place);
    // A self-reference stays one when the table is renamed.
    let mut moved = Tables::of(&SchemaDiff {
        changes: vec![],
        tables: vec![own_key],
    });
    moved.apply(&SchemaChange::RenameTable {
        from: tref("orders"),
        to: "invoices".into(),
    });
    assert!(moved.get(&tref("invoices")).unwrap().is_referenced("id"));
}

/// A type without a character set takes no `CHARACTER SET` or `COLLATE`,
/// which a retyped text column still has in the draft.
#[test]
fn charset_is_only_written_for_text_types() {
    let text = with(column("c", "varchar(20)"), |c| {
        c.charset = Some("latin1".into());
        c.collation = Some("latin1_bin".into());
    });
    let retyped = |to: &str| change(&text, |c| c.data_type = to.into());
    for to in [
        "int",
        "json",
        "blob",
        "varbinary(20)",
        "datetime",
        "bit(3)",
        "point",
    ] {
        for server in [v5_7(), v8_0_36()] {
            assert_eq!(
                body(retyped(to), server),
                format!("MODIFY COLUMN `c` {to} NULL")
            );
        }
    }
    let with_charset = " CHARACTER SET latin1 COLLATE latin1_bin NULL";
    for to in ["char(20)", "text", "longtext", "enum('a')", "set('a')"] {
        assert_eq!(
            body(retyped(to), v8_0_36()),
            format!("MODIFY COLUMN `c` {to}{with_charset}")
        );
    }
    // Aliases of these types as well.
    for (alias, name) in [
        ("character varying(30)", "varchar(30)"),
        ("CHAR VARYING(30)", "varchar(30)"),
        ("character(30)", "char(30)"),
    ] {
        assert_eq!(
            body(retyped(alias), v8_0_36()),
            format!("MODIFY COLUMN `c` {name}{with_charset}")
        );
    }
    let alias = with(text.clone(), |c| {
        c.data_type = "character varying(20)".into()
    });
    let recoded = one(change(&alias, |c| c.charset = None), v8_0_36());
    assert_eq!((recoded.impact, recoded.data_loss), (Impact::Locking, true));
    let grown = one(retyped("character varying(30)"), v5_7());
    assert_eq!((grown.impact, grown.data_loss), (Impact::InPlace, false));
    // What such a column is left with changes nothing.
    let number = with(text.clone(), |c| c.data_type = "int".into());
    let cleared = change(&number, |c| {
        c.charset = None;
        c.collation = None;
        c.comment = Some("x".into());
    });
    let s = one(cleared, v8_0_36());
    assert_eq!((s.impact, s.data_loss), (Impact::InPlace, false));
    let widened = change(&number, |c| {
        c.charset = None;
        c.data_type = "bigint".into();
    });
    assert!(!one(widened, v8_0_36()).data_loss);
}

/// MariaDB has no NULL or NOT NULL on a generated column, so that such a
/// change would be lost without an error.
#[test]
fn nullability_of_a_generated_column_is_refused_on_mariadb() {
    let maria = || server(SqlProduct::MariaDb, (10, 11, 6));
    let c = with(column("c", "int"), |c| {
        c.generated = generated("`id` + 1", false)
    });
    let required = not_null(c.clone());
    for lost in [
        change(&c, |c| c.nullable = false),
        change(&required, |c| c.nullable = true),
        add(required.clone(), ColumnPosition::Last),
    ] {
        assert_eq!(issues(vec![alter(lost.clone())], v8_0_36()), []);
        assert_eq!(
            issues(vec![alter(lost)], maria())[0].1,
            "attribute=nullability column=c"
        );
    }
    let comment = change(&c, |c| c.comment = Some("x".into()));
    assert_eq!(issues(vec![alter(comment)], maria()), []);
}

/// Every default `load_model` gives can be written again.
#[test]
fn loaded_defaults_are_accepted() {
    use crate::model::normalize_default;
    use SqlProduct::{MariaDb, MySql};
    let generated = "DEFAULT_GENERATED";
    for (raw, extra, data_type, product) in [
        ("5", "", "int", MySql),
        ("it's \\ ; -- #", "", "varchar(20)", MySql),
        ("", "", "varchar(20)", MySql),
        ("b'101'", "", "bit(8)", MySql),
        ("0xFF00", "", "binary(2)", MySql),
        ("CURRENT_TIMESTAMP", generated, "datetime", MySql),
        ("CURRENT_TIMESTAMP(6)", generated, "timestamp(6)", MySql),
        ("uuid()", generated, "char(36)", MySql),
        (
            "concat(_utf8mb4'a,;)',`b`)",
            generated,
            "varchar(20)",
            MySql,
        ),
        ("(1 + 2)", generated, "int", MySql),
        ("json_array()", generated, "json", MySql),
        ("'it''s'", "", "varchar(20)", MariaDb),
        ("-1.50", "", "decimal(5,2)", MariaDb),
        ("b'101'", "", "bit(8)", MariaDb),
        ("x'4142'", "", "varbinary(2)", MariaDb),
        ("0xFF", "", "varbinary(2)", MariaDb),
        ("_latin1'a'", "", "varchar(20)", MariaDb),
        ("current_timestamp()", "", "timestamp", MariaDb),
        ("current_timestamp(6)", "", "datetime(6)", MariaDb),
        ("current_timestamp()", "", "varchar(30)", MariaDb),
        ("curdate()", "", "date", MariaDb),
        ("uuid()", "", "char(36)", MariaDb),
        ("nextval(`shop`.`a``b`)", "", "bigint", MariaDb),
        ("(1 + 2)", "", "int", MariaDb),
        // Another column.
        ("`a`", "", "int", MariaDb),
        ("`a`` b`", "", "int", MariaDb),
        // `\\"` in a string is a backslash and a quote.
        (r#"concat('\\"',`b`)"#, generated, "varchar(20)", MySql),
        (
            "(current_timestamp() + interval 1 day)",
            "",
            "datetime",
            MariaDb,
        ),
        ("concat('a)',`b`)", "", "varchar(20)", MariaDb),
    ] {
        let version = match product {
            MariaDb => server(MariaDb, (10, 11, 6)),
            _ => v8_0_36(),
        };
        let c = with(column("c", data_type), |c| {
            c.default = normalize_default(Some(raw), extra, data_type, product)
        });
        assert!(c.default.is_some(), "{raw}");
        let found = issues(vec![alter(add(c, ColumnPosition::Last))], version);
        assert_eq!(found, [], "{raw} of {data_type}");
    }
}

#[test]
fn render_default_literals_escape() {
    let default = |d: Option<ColumnDefault>| {
        body(
            change(&column("c", "varchar(20)"), |c| c.default = d),
            v8_0_36(),
        )
    };
    assert_eq!(
        default(literal("it's")),
        "ALTER COLUMN `c` SET DEFAULT 'it''s'"
    );
    assert_eq!(
        default(literal("C:\\path")),
        "ALTER COLUMN `c` SET DEFAULT _utf8mb4 X'433A5C70617468'"
    );
    assert_eq!(default(literal("")), "ALTER COLUMN `c` SET DEFAULT ''");
    assert_eq!(
        default(expression("(concat('a', `b`))")),
        "ALTER COLUMN `c` SET DEFAULT (concat('a', `b`))"
    );
    let added = with(column("c", "varchar(20)"), |c| c.default = literal("it's"));
    assert_eq!(
        body(add(added, ColumnPosition::Last), v8_0_36()),
        "ADD COLUMN `c` varchar(20) NULL DEFAULT 'it''s'"
    );
    // `DEFAULT '5'` on a bit column is the character 5, 0x35.
    let bit = |v: &str| {
        let c = with(column("c", "bit(8)"), |c| c.default = literal(v));
        add(c, ColumnPosition::Last)
    };
    assert_eq!(
        body(bit("5"), v8_0_36()),
        "ADD COLUMN `c` bit(8) NULL DEFAULT 5"
    );
    assert_eq!(
        issues(vec![alter(bit("a"))], v8_0_36())[0].1,
        "attribute=default column=c"
    );
}

#[test]
fn removing_a_default() {
    let drop = |c: Column| change(&with(c, |c| c.default = literal("1")), |c| c.default = None);
    // `DROP DEFAULT` would leave a nullable column without any default,
    // so that an INSERT that leaves it out fails.
    assert_eq!(
        body(drop(column("c", "int")), v5_7()),
        "ALTER COLUMN `c` SET DEFAULT NULL"
    );
    assert_eq!(
        body(drop(not_null(column("c", "int"))), v5_7()),
        "ALTER COLUMN `c` DROP DEFAULT"
    );
    // Error 1101 for `SET DEFAULT NULL`.
    assert_eq!(
        body(drop(column("c", "json")), v8_0_36()),
        "MODIFY COLUMN `c` json NULL"
    );
    assert_eq!(
        body(drop(column("c", "geomcollection")), v8_0_36()),
        "MODIFY COLUMN `c` geometrycollection NULL"
    );
    // `SET DEFAULT CURRENT_TIMESTAMP` is a syntax error.
    assert_eq!(
        body(named("default now"), v8_0_36()),
        "MODIFY COLUMN `at` datetime NULL DEFAULT CURRENT_TIMESTAMP"
    );
}

#[test]
fn varchar_growth_depends_on_the_charset() {
    let grow = |charset: Option<&str>, from: u32, to: u32| {
        let c = with(column("c", &format!("varchar({from})")), |c| {
            c.charset = charset.map(str::to_owned)
        });
        change(&c, |c| c.data_type = format!("varchar({to})"))
    };
    // The same for the column's own charset and for the table's.
    for (charset, from, to, impact) in [
        ("utf8mb4", 20, 63, Impact::InPlace),
        ("utf8mb4", 20, 64, Impact::Locking),
        ("utf8mb4", 64, 200, Impact::InPlace),
        ("utf8mb4", 100, 200, Impact::InPlace),
        ("utf8mb3", 20, 85, Impact::InPlace),
        ("utf8mb3", 20, 86, Impact::Locking),
        ("latin1", 20, 255, Impact::InPlace),
        ("latin1", 100, 300, Impact::Locking),
    ] {
        let at = format!("{charset} {from} to {to}");
        let own = one(grow(Some(charset), from, to), v8_0_36());
        assert_eq!(own.impact, impact, "{at}");
        let mut t = orders();
        t.options.charset = Some(charset.into());
        let inherited = one_of(t.clone(), grow(None, from, to), v8_0_36());
        assert_eq!(inherited.impact, impact, "{at}");
        t.options.charset = None;
        t.options.collation = Some(format!("{charset}_bin"));
        let of_collation = one_of(t, grow(None, from, to), v8_0_36());
        assert_eq!(of_collation.impact, impact, "{at}");
    }
    // Where nothing names the charset, every one must agree.
    let mut t = orders();
    t.options.charset = None;
    let unknown = |from, to| one_of(t.clone(), grow(None, from, to), v8_0_36()).impact;
    assert_eq!(unknown(20, 63), Impact::InPlace);
    assert_eq!(unknown(20, 64), Impact::Locking);
    assert_eq!(unknown(100, 200), Impact::Locking);
    assert_eq!(unknown(256, 500), Impact::InPlace);
    // A collation of its own names the charset.
    let c = with(column("c", "varchar(100)"), |c| {
        c.collation = Some("latin1_bin".into())
    });
    let grow = change(&c, |c| c.data_type = "varchar(300)".into());
    assert_eq!(one(grow, v8_0_36()).impact, Impact::Locking);
    assert_eq!(
        one(retype("varbinary(100)", "varbinary(200)"), v8_0_36()).impact,
        Impact::InPlace
    );
}

#[test]
fn enum_and_set_labels() {
    let labels = |kind: &str, n: usize| {
        let list: Vec<String> = (0..n).map(|i| format!("'l{i}'")).collect();
        format!("{kind}({})", list.join(","))
    };
    let of = |from: &str, to: &str| {
        let s = one(retype(from, to), v8_0_36());
        (s.impact, s.data_loss)
    };
    let appended = (Impact::Instant, false);
    assert_eq!(of("enum('a')", "enum('a','b')"), appended);
    assert_eq!(of("set('a')", "set('a','b')"), appended);
    // The same label, escaped in another way.
    assert_eq!(of("enum('it\\'s')", "enum('it''s','b')"), appended);
    for (from, to) in [(("enum", 255), 256), (("set", 8), 9), (("set", 32), 33)] {
        assert_eq!(
            of(&labels(from.0, from.1), &labels(from.0, to)),
            (Impact::Locking, false),
            "{from:?} to {to}"
        );
    }
    assert_eq!(of(&labels("set", 33), &labels("set", 64)), appended);
    // Inserted before the end: the values keep their labels.
    assert_eq!(
        of("enum('a','b')", "enum('a','x','b')"),
        (Impact::Locking, false)
    );
    for to in ["enum('a')", "enum('b','a')", "enum('a','B')"] {
        assert_eq!(of("enum('a','b')", to), (Impact::Locking, true), "{to}");
    }
}

#[test]
fn narrowing() {
    for (from, to) in [
        ("varchar(20)", "varchar(10)"),
        ("char(20)", "varchar(10)"),
        ("varchar(20)", "char(20)"),
        ("varbinary(20)", "varbinary(10)"),
        ("decimal(10,2)", "decimal(9,2)"),
        ("decimal(10,2)", "decimal(10,1)"),
        ("decimal(10,2)", "decimal(10,3)"),
        ("bigint", "int"),
        ("int", "int unsigned"),
        ("bigint unsigned", "bigint"),
        ("int", "decimal(20,0)"),
        ("double", "float"),
        ("double", "double(5,2)"),
        ("bit(8)", "bit(7)"),
        ("text", "varchar(1000)"),
        ("longtext", "text"),
        ("varchar(300)", "tinytext"),
        ("character varying(20)", "varchar(10)"),
        ("numeric(10,2)", "dec(9,2)"),
        ("int8", "integer"),
        ("varchar(20)", "varbinary(80)"),
        ("varchar(20)", "int"),
        ("datetime(6)", "datetime(3)"),
        ("datetime", "date"),
        ("datetime", "timestamp"),
        ("enum('a')", "varchar(5)"),
        ("geometry", "point"),
        ("json", "text"),
        ("int", "nonsense"),
    ] {
        assert!(is_narrowing(from, to), "{from} to {to}");
    }
    for (from, to) in [
        ("int(11)", "int"),
        ("int", "bigint"),
        ("int unsigned", "bigint"),
        ("varchar(20)", "varchar(40)"),
        ("char(20)", "varchar(20)"),
        ("varchar(300)", "text"),
        ("binary(16)", "blob"),
        ("text", "mediumtext"),
        ("decimal(10,2)", "decimal(12,4)"),
        ("float", "double"),
        ("bit(7)", "bit(8)"),
        ("datetime", "datetime(6)"),
        ("enum('a','b')", "enum('a','b','c')"),
        ("point", "geometry"),
    ] {
        assert!(!is_narrowing(from, to), "{from} to {to}");
    }
}

/// What comes after an engine change runs on the new engine.
#[test]
fn labels_around_an_engine_change() {
    let render = |from: &str, to: &str| {
        let mut t = orders();
        t.options.engine = Some(from.into());
        let engine = to.into();
        let diff = SchemaDiff {
            changes: vec![
                alter(named("varchar growth")),
                alter(option(TableOption::Engine { engine })),
                alter(named("add last")),
            ],
            tables: vec![t],
        };
        MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap()
            .into_iter()
            .map(|s| (s.impact, s.sql.ends_with(INSTANT), s.explain_key))
            .collect::<Vec<_>>()
    };
    let row = |impact, instant, key: &str| (impact, instant, key.to_owned());
    let engine = row(Impact::Locking, false, explain::MYSQL_ENGINE);
    let other = row(Impact::Locking, false, explain::MYSQL_OTHER_ENGINE);
    assert_eq!(
        render("InnoDB", "MyISAM"),
        [
            row(Impact::InPlace, false, explain::MYSQL_COLUMN_METADATA),
            engine.clone(),
            other.clone(),
        ]
    );
    assert_eq!(
        render("MyISAM", "InnoDB"),
        [
            other,
            engine,
            row(Impact::Instant, true, explain::MYSQL_ADD_COLUMN_INSTANT),
        ]
    );
}

/// `orders` in every form that changes how it can be altered.
fn table_kinds() -> Vec<(&'static str, Table)> {
    let of_method = |method: &str, column: &str| Index {
        method: Some(method.into()),
        ..index("ix", column)
    };
    let edited = |edit: &dyn Fn(&mut Table)| {
        let mut t = orders();
        edit(&mut t);
        t
    };
    vec![
        ("plain", orders()),
        (
            "fulltext",
            edited(&|t| t.indexes.push(of_method("FULLTEXT", "note"))),
        ),
        (
            "spatial",
            edited(&|t| t.indexes.push(of_method("SPATIAL", "note"))),
        ),
        (
            "compressed",
            edited(&|t| t.unsupported.push("row_format=COMPRESSED".into())),
        ),
        (
            "key block size",
            edited(&|t| t.unsupported.push("KEY_BLOCK_SIZE=8".into())),
        ),
        (
            "virtual",
            edited(&|t| t.columns[2].generated = generated("`id` + 1", false)),
        ),
        (
            "expression index",
            edited(&|t| {
                let mut ix = index("ix", "id");
                ix.parts[0].column = None;
                ix.parts[0].expression = Some("`id` + 1".into());
                t.indexes.push(ix);
            }),
        ),
        (
            "partitioned",
            edited(&|t| t.options.partition = Some("PARTITION BY HASH (`id`)".into())),
        ),
        (
            "MyISAM",
            edited(&|t| t.options.engine = Some("MyISAM".into())),
        ),
    ]
}

/// What 5.7.44, 8.0.28 and 8.0.46 did with each change of each kind of table:
/// `n` ran `INSTANT`; under `INPLACE, LOCK=NONE`, `i` and `m` changed metadata
/// only (labelled Instant and InPlace), `r` rebuilt the table and `L` was
/// refused; `-` is no such table.
#[test]
fn mysql_impact_per_table() {
    const ORDINARY: [(&str, &str); 8] = [
        ("rename", "mnn"),
        ("set default", "inn"),
        ("comment", "mmm"),
        ("growth", "mmm"),
        ("labels", "inn"),
        ("table comment", "iii"),
        ("auto_increment value", "iii"),
        ("retype", "LLL"),
    ];
    let expected = |kind: &str| -> Vec<(&str, &str)> {
        let rows: [&str; 7] = match kind {
            "plain" => ["rnn", "rnn", "rrn", "rrn", "inn", "inn", "rrr"],
            "fulltext" => ["LLL", "LLL", "LLL", "LLL", "inn", "inn", "LLL"],
            // Its index holds the column dropped here, which rules out
            // `INSTANT` (probed on 8.0.46 in Task 6).
            "spatial" => ["Lnn", "Lnn", "LLn", "LLL", "inn", "inn", "LLL"],
            "compressed" | "key block size" => ["rrr", "rrr", "rrr", "rrr", "inn", "inn", "rrr"],
            "virtual" => ["rnn", "rnn", "LLn", "LLn", "inn", "LLL", "rrr"],
            "expression index" => ["-nn", "-nn", "-Ln", "-Ln", "-LL", "-LL", "-rr"],
            "partitioned" => ["rnn", "rnn", "rrn", "rrn", "Lnn", "Lnn", "rrr"],
            "MyISAM" => ["LLL"; 7],
            other => panic!("{other}"),
        };
        let names = [
            "add last",
            "add after last",
            "add after",
            "drop",
            "add virtual",
            "add virtual after",
            "not null",
        ];
        let mut all: Vec<(&str, &str)> = names.into_iter().zip(rows).collect();
        if kind == "virtual" {
            all.push(("drop virtual", "iii"));
        }
        if kind == "MyISAM" {
            all.extend([
                ("rename", "Lnn"),
                ("set default", "Lnn"),
                ("comment", "Lmm"),
                ("growth", "LLL"),
                ("labels", "Lnn"),
                ("table comment", "Lii"),
                ("auto_increment value", "LLL"),
                ("retype", "LLL"),
            ]);
        } else {
            all.extend(ORDINARY);
        }
        all
    };
    let c = column("c", "int");
    let computed = with(c.clone(), |c| c.generated = generated("`id` * 2", false));
    let a_change = |name: &str| match name {
        "add after last" => add(c.clone(), after("total")),
        "drop" => TableChange::DropColumn {
            column: column("note", "varchar(20)"),
        },
        "add virtual after" => add(computed.clone(), after("id")),
        "drop virtual" => TableChange::DropColumn {
            column: with(computed.clone(), |c| c.name = "total".into()),
        },
        "growth" => retype("varchar(100)", "varchar(200)"),
        "labels" => named("labels appended"),
        "retype" => named("type wider"),
        name => named(name),
    };
    for (kind, t) in table_kinds() {
        for (name, per_server) in expected(kind) {
            let servers = [v5_7(), mysql(8, 0, 28), v8_0_36()];
            for (server, want) in servers.into_iter().zip(per_server.chars()) {
                if want == '-' {
                    continue;
                }
                let at = format!("{name} of a {kind} table on {server:?}");
                let s = one_of(t.clone(), a_change(name), server);
                let got = match (s.sql.ends_with(INSTANT), s.impact) {
                    (true, Impact::Instant) => 'n',
                    (false, Impact::Instant) => 'i',
                    (false, Impact::InPlace) => 'm',
                    (false, Impact::Rewrite) => 'r',
                    (false, Impact::Locking) => 'L',
                    other => panic!("{at}: {other:?}"),
                };
                assert_eq!(got, want, "{at}: {}", s.sql);
                assert!(got == 'n' || s.sql.ends_with(INPLACE), "{at}: {}", s.sql);
            }
        }
    }
}

/// Only a change that gives a virtual column another place is refused, as
/// 5.7.44 and 8.0.46 did with each of these.
#[test]
fn a_virtual_column_blocks_what_would_shift_it() {
    let plain = |name: &str| column(name, "int");
    let mut t = orders();
    t.columns = ["a", "b", "v", "x", "y"].map(plain).to_vec();
    t.columns[2].generated = generated("`a` + 1", false);
    let computed = || with(plain("n"), |c| c.generated = generated("`a` * 2", false));
    let drop = |name: &str| TableChange::DropColumn {
        column: plain(name),
    };
    let moved = |name: &str, position| TableChange::AlterColumn {
        from: plain(name),
        to: plain(name),
        position: Some(position),
    };
    for (change, refused_5_7, refused_8_0) in [
        (add(plain("n"), after("a")), true, false),
        (add(plain("n"), after("v")), false, false),
        (add(plain("n"), after("x")), false, false),
        (add(computed(), after("a")), true, true),
        (add(computed(), after("v")), false, false),
        (add(computed(), ColumnPosition::Last), false, false),
        (drop("b"), true, false),
        (drop("x"), false, false),
        (drop("y"), false, false),
        (moved("b", ColumnPosition::First), false, false),
        (moved("b", after("x")), true, true),
        (moved("x", after("a")), true, true),
    ] {
        for (server, refused) in [(v5_7(), refused_5_7), (v8_0_36(), refused_8_0)] {
            let s = one_of(t.clone(), change.clone(), server);
            assert_eq!(s.impact == Impact::Locking, refused, "{}", s.sql);
        }
    }
}

/// A change the table keeps from running online says why.
#[test]
fn blocked_changes_name_the_table_property() {
    let key = |kind: &str, change: &str, server| {
        let (_, t) = table_kinds().into_iter().find(|(k, _)| *k == kind).unwrap();
        one_of(t, named(change), server).explain_key
    };
    for (kind, expected) in [
        ("fulltext", explain::MYSQL_FULLTEXT_TABLE),
        ("spatial", explain::MYSQL_SPATIAL_TABLE),
        ("virtual", explain::MYSQL_VIRTUAL_COLUMN_TABLE),
        ("MyISAM", explain::MYSQL_OTHER_ENGINE),
    ] {
        assert_eq!(key(kind, "add after", v5_7()), expected);
    }
    assert_eq!(
        key("partitioned", "add virtual", v5_7()),
        explain::MYSQL_PARTITIONED_TABLE
    );
}

#[test]
fn a_table_missing_from_the_diff_is_expected_to_lock() {
    for server in matrix() {
        for (name, change) in every_change() {
            let diff = SchemaDiff {
                changes: vec![alter(change)],
                tables: vec![],
            };
            let s = MySqlDialect
                .render_changes(&diff, &opts(server.clone(), 5))
                .unwrap();
            assert_eq!(s[0].impact, Impact::Locking, "{name}");
            assert!(s[0].sql.ends_with(INPLACE), "{name}");
        }
    }
}

/// Later statements see what earlier ones did, under the table's new name.
#[test]
fn labels_follow_the_table_through_the_diff() {
    let renamed = |change| SchemaChange::AlterTable {
        table: tref("invoices"),
        has_rows: None,
        change,
        group: None,
    };
    let virtual_column = with(column("v", "int"), |c| {
        c.generated = generated("`id` + 1", false)
    });
    let changes = vec![
        SchemaChange::RenameTable {
            from: tref("orders"),
            to: "invoices".into(),
        },
        renamed(add(column("a", "int"), after("id"))),
        renamed(add(virtual_column, ColumnPosition::Last)),
        renamed(add(column("b", "int"), after("id"))),
        renamed(add(column("c", "int"), after("v"))),
    ];
    let s = try_render(changes, v5_7(), LockMode::Safe).unwrap();
    let impacts: Vec<Impact> = s.iter().map(|s| s.impact).collect();
    assert_eq!(
        impacts,
        [
            Impact::Instant,
            Impact::Rewrite,
            Impact::Instant,
            Impact::Locking,
            Impact::Rewrite,
        ]
    );
}

/// InnoDB keeps a hidden column of a dropped full-text index, which still
/// rules out `INSTANT`.
#[test]
fn key_changes_are_followed_too() {
    let (_, t) = table_kinds().remove(1);
    let full_text = t.indexes[0].clone();
    let mut tables = Tables::of(&SchemaDiff {
        changes: vec![],
        tables: vec![t],
    });
    let get = |tables: &Tables| tables.get(&tref("orders")).unwrap().clone();
    assert!(get(&tables).has_fulltext_index());
    tables.apply(&alter(TableChange::DropIndex { index: full_text }));
    assert!(!get(&tables).has_fulltext_index() && !get(&tables).has_instant_columns());
    let mut spatial = index("sp", "note");
    spatial.method = Some("SPATIAL".into());
    tables.apply(&alter(TableChange::AddIndex { index: spatial }));
    assert!(get(&tables).has_spatial_index());
    // Dropping its only column drops the index.
    tables.apply(&alter(TableChange::DropColumn {
        column: column("note", "varchar(20)"),
    }));
    assert!(!get(&tables).has_spatial_index());
}

/// The engine renders a growing part of a diff to tell which change each
/// statement belongs to.
#[test]
fn the_first_changes_render_to_the_first_statements() {
    let mut changes: Vec<SchemaChange> =
        every_change().into_iter().map(|(_, c)| alter(c)).collect();
    changes.insert(3, in_group(total_wider(), Some(1)));
    changes.insert(3, in_group(named("add last"), Some(1)));
    for server in matrix() {
        let all = try_render(changes.clone(), server.clone(), LockMode::Safe).unwrap();
        assert_eq!(all.len(), changes.len() - 1);
        // The group is never cut.
        for n in (0..=changes.len()).filter(|n| *n != 4) {
            let some = try_render(changes[..n].to_vec(), server.clone(), LockMode::Safe).unwrap();
            assert_eq!(some, all[..some.len()], "{n}");
        }
    }
}

#[test]
fn every_statement_names_its_changes() {
    let mut changes: Vec<SchemaChange> =
        every_change().into_iter().map(|(_, c)| alter(c)).collect();
    changes.insert(3, in_group(total_wider(), Some(1)));
    changes.insert(3, in_group(named("add last"), Some(1)));
    for server in matrix() {
        let all = try_render(changes.clone(), server.clone(), LockMode::Safe).unwrap();
        assert!(all.iter().all(|s| !s.changes.is_empty()), "{all:#?}");
        let named: Vec<u32> = all.iter().flat_map(|s| s.changes.clone()).collect();
        let every: Vec<u32> = (0..changes.len() as u32).collect();
        assert_eq!(named, every, "each change once, in order");
        // The group's one statement names both members.
        assert_eq!(all[3].changes, [3, 4]);
    }
}

#[test]
fn engines_that_do_not_keep_rows_lose_data() {
    let loses = |engine: &str| {
        let engine = engine.into();
        one(option(TableOption::Engine { engine }), v8_0_36()).data_loss
    };
    assert!(loses("BLACKHOLE") && loses("MEMORY") && loses("Unheard_of"));
    assert!(!loses("innodb") && !loses("MyISAM") && !loses("Aria"));
}

#[test]
fn render_quotes_weird_identifiers_mysql() {
    for (name, quoted) in [
        ("order", "`order`"),
        ("tên khách", "`tên khách`"),
        ("a`b", "`a``b`"),
    ] {
        let c = not_null(column(name, "int"));
        let mut changes: Vec<TableChange> = vec![
            add(c.clone(), after(name)),
            TableChange::DropColumn { column: c.clone() },
            TableChange::RenameColumn {
                from: name.into(),
                column: c.clone(),
            },
            change(&c, |c| c.default = literal("1")),
            change(&c, |c| c.comment = Some("x".into())),
            TableChange::AlterColumn {
                from: c.clone(),
                to: c.clone(),
                position: Some(after(name)),
            },
        ];
        let with_column = changes.len();
        changes.extend([
            option(TableOption::Comment { comment: None }),
            convert(&[name]),
        ]);
        let target = tref(name);
        let mut all: Vec<SchemaChange> = changes
            .into_iter()
            .map(|change| SchemaChange::AlterTable {
                table: target.clone(),
                has_rows: None,
                change,
                group: None,
            })
            .collect();
        all.push(SchemaChange::CreateTable {
            table: Table {
                table: target.clone(),
                ..table(vec![c])
            },
        });
        all.push(SchemaChange::RenameTable {
            from: target.clone(),
            to: name.into(),
        });
        all.push(SchemaChange::DropTable { table: target });
        for server in [v5_7(), v8_0_36()] {
            let s = try_render(all.clone(), server, LockMode::Safe).unwrap();
            for (i, s) in s.iter().enumerate() {
                let at = format!("{} {}", i, s.sql);
                assert!(s.sql.contains(&format!(" `shop`.{quoted}")), "{at}");
                // All backticks belong to quoted names.
                let rest = s.sql.replace("`shop`", "").replace(quoted, "");
                assert!(!rest.contains('`'), "{at}");
                if i < with_column {
                    let uses = s.sql.matches(quoted).count();
                    assert!(uses >= 2, "{at}");
                }
            }
        }
    }
    // A charset or engine is a bare word or quoted as a name.
    let engine = option(TableOption::Engine {
        engine: "x, DROP COLUMN b".into(),
    });
    assert_eq!(body(engine, v8_0_36()), "ENGINE=`x, DROP COLUMN b`");
}

#[test]
fn ddl_failure_maps_1845_1846_1205() {
    let failure = |code: &str, server_code: Option<&str>| {
        let mut e = NcError::new(code);
        if let Some(c) = server_code {
            e = e.with_param("server_code", c);
        }
        MySqlDialect.ddl_failure(&e)
    };
    let server = codes::DB_SERVER_ERROR;
    assert_eq!(
        failure(server, Some("1845")),
        DdlFailure::AlgorithmUnsupported
    );
    assert_eq!(
        failure(server, Some("1846")),
        DdlFailure::AlgorithmUnsupported
    );
    assert_eq!(
        failure(server, Some("4092")),
        DdlFailure::AlgorithmUnsupported
    );
    assert_eq!(failure(server, Some("1205")), DdlFailure::LockTimeout);
    assert_eq!(failure(server, Some("1064")), DdlFailure::Other);
    assert_eq!(failure(server, None), DdlFailure::Other);
    assert_eq!(
        failure(codes::DB_NOT_IMPLEMENTED, Some("1845")),
        DdlFailure::Other
    );
}

#[test]
fn change_group_renders_as_one_alter_table() {
    let grow = total_wider;
    let drop = || TableChange::DropColumn {
        column: column("old", "int"),
    };
    let s = try_render(
        vec![
            in_group(named("add last"), Some(1)),
            in_group(grow(), Some(1)),
            in_group(named("add last"), Some(2)),
            in_group(drop(), Some(2)),
            in_group(named("comment"), None),
        ],
        v8_0_36(),
        LockMode::Safe,
    )
    .unwrap();
    let sql: Vec<&str> = s.iter().map(|s| s.sql.as_str()).collect();
    assert_eq!(
        sql,
        [
            "ALTER TABLE `shop`.`orders` ADD COLUMN `c` int NULL, \
             MODIFY COLUMN `total` bigint NULL, ALGORITHM=INPLACE, LOCK=NONE",
            "ALTER TABLE `shop`.`orders` ADD COLUMN `c` int NULL, \
             DROP COLUMN `old`, ALGORITHM=INSTANT",
            "ALTER TABLE `shop`.`orders` MODIFY COLUMN `note` varchar(20) NULL \
             COMMENT 'hi', ALGORITHM=INPLACE, LOCK=NONE",
        ]
    );
    assert_eq!(
        (s[0].impact, s[0].data_loss, s[0].explain_key.as_str()),
        (Impact::Locking, false, explain::MYSQL_COLUMN_TYPE)
    );
    assert_eq!(s[0].params["to"], "bigint");
    assert_eq!((s[1].impact, s[1].data_loss), (Impact::Instant, true));
}

/// Adding a column is instant alone; under another member's `INPLACE` it
/// rebuilds the table.
#[test]
fn group_impact_follows_the_group_clause() {
    let s = try_render(
        vec![
            in_group(named("add last"), Some(1)),
            in_group(named("comment"), Some(1)),
        ],
        v8_0_36(),
        LockMode::Safe,
    )
    .unwrap();
    assert!(s[0].sql.ends_with(INPLACE));
    assert_eq!(s[0].impact, Impact::Rewrite);
}

#[test]
fn what_mysql_cannot_do_is_refused() {
    let identity = with(column("c", "int"), |c| {
        c.identity = Some(nc_core::model::IdentityKind::Always)
    });
    let to_last = TableChange::AlterColumn {
        from: column("c", "int"),
        to: column("c", "int"),
        position: Some(ColumnPosition::Last),
    };
    for change in [
        add(identity, ColumnPosition::Last),
        option(TableOption::Tablespace {
            tablespace: "ts".into(),
        }),
        to_last,
    ] {
        let e = try_render(vec![alter(change)], v8_0_36(), LockMode::Safe).unwrap_err();
        assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);
    }
}

#[test]
fn explanations_name_what_they_are_about() {
    let s = one(convert(&["note", "code"]), v8_0_36());
    assert_eq!(s.explain_key, explain::MYSQL_CONVERT_CHARSET_COLUMNS);
    assert_eq!(s.params["columns"], "note, code");
    assert_eq!(s.params["charset"], "utf8mb4");
    assert_eq!(
        one(convert(&[]), v8_0_36()).explain_key,
        explain::MYSQL_CONVERT_CHARSET
    );
    for (name, change) in every_change() {
        let s = one(change, v8_0_36());
        if s.explain_key.contains("column") && !name.starts_with("convert") {
            assert!(s.params.contains_key("column"), "{name}: {s:?}");
        }
    }
}

/// Every kind of change, per version: what each turns into.
#[test]
fn render_snapshots_mysql_57_80_84() {
    let mut t = table(vec![
        with(not_null(column("id", "int")), |c| {
            c.comment = Some("mã".into())
        }),
        with(column("note", "varchar(20)"), |c| {
            c.charset = Some("utf8mb3".into());
            c.collation = Some("utf8mb3_bin".into());
        }),
    ]);
    t.options.engine = Some("InnoDB".into());
    t.options.charset = Some("utf8mb4".into());
    // Each on its own, so that none depends on the ones before.
    let mut diffs = vec![vec![SchemaChange::CreateTable { table: t }]];
    diffs.extend(every_change().into_iter().map(|(_, c)| vec![alter(c)]));
    diffs.push(vec![
        in_group(named("add auto_increment"), Some(1)),
        in_group(total_wider(), Some(1)),
    ]);
    diffs.push(vec![SchemaChange::RenameTable {
        from: tref("orders"),
        to: "invoices".into(),
    }]);
    diffs.push(vec![SchemaChange::DropTable {
        table: tref("orders"),
    }]);
    for (name, server) in [("5_7", v5_7()), ("8_0", v8_0_36()), ("8_4", mysql(8, 4, 3))] {
        let text: String = diffs
            .iter()
            .flat_map(|d| try_render(d.clone(), server.clone(), LockMode::Safe).unwrap())
            .map(|s| {
                let loss = if s.data_loss { " data_loss" } else { "" };
                let params: Vec<String> =
                    s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!(
                    "-- {:?}{loss} {} [{}]\n{};\n",
                    s.impact,
                    s.explain_key,
                    params.join(" "),
                    s.sql
                )
            })
            .collect();
        insta::assert_snapshot!(format!("mysql_{name}"), text);
    }
}
