//! What each primary key, index, foreign key and check change renders to,
//! per server and table, and what `validate_design` refuses about keys.

use super::*;
use nc_core::model::{FkAction, ForeignKey};

const COPY: &str = ", ALGORITHM=COPY";

fn foreign_key(name: &str, column: &str) -> ForeignKey {
    ForeignKey {
        id: ElementId(name.into()),
        name: name.into(),
        columns: vec![column.into()],
        ref_table: tref("customers"),
        ref_columns: vec!["id".into()],
        on_delete: FkAction::NoAction,
        on_update: FkAction::NoAction,
        unsupported: vec![],
    }
}

fn check(name: &str, expression: &str) -> Check {
    Check {
        id: ElementId(name.into()),
        name: name.into(),
        expression: expression.into(),
        unsupported: vec![],
    }
}

fn unique(index: Index) -> Index {
    Index {
        unique: true,
        ..index
    }
}

fn of_method(index: Index, method: &str) -> Index {
    Index {
        method: Some(method.into()),
        ..index
    }
}

fn part(column: &str, length: Option<u32>, descending: bool) -> IndexPart {
    IndexPart {
        column: Some(column.into()),
        expression: None,
        length,
        descending,
    }
}

fn with_parts(name: &str, parts: Vec<IndexPart>) -> Index {
    Index {
        parts,
        ..index(name, "unused")
    }
}

/// [`orders`] with a primary key, a foreign key on `total` backed by
/// `ix_total`, two more indexes and a check.
fn keyed() -> Table {
    let mut t = orders();
    t.columns[2].nullable = false;
    t.primary_key = Some(primary_key("id"));
    t.indexes = vec![
        index("ix_total", "total"),
        unique(index("ux_note", "note")),
        with_parts(
            "ix_both",
            vec![part("note", None, false), part("total", None, false)],
        ),
    ];
    t.foreign_keys = vec![foreign_key("fk_total", "total")];
    t.checks = vec![check("ck_total", "`total` > 0")];
    t
}

fn alter_with_rows(change: TableChange, has_rows: Option<bool>) -> SchemaChange {
    SchemaChange::AlterTable {
        table: tref("orders"),
        has_rows,
        change,
        group: None,
    }
}

fn render_keyed(
    changes: Vec<SchemaChange>,
    server: ServerVersion,
    lock_mode: LockMode,
) -> NcResult<Vec<DdlStatement>> {
    // A primary key is added to a table without one.
    let mut t = keyed();
    let adds_key = |c: &SchemaChange| {
        matches!(
            c,
            SchemaChange::AlterTable {
                change: TableChange::AddPrimaryKey { .. },
                ..
            }
        )
    };
    if changes.iter().any(adds_key) {
        t.primary_key = None;
    }
    let diff = SchemaDiff {
        changes,
        tables: vec![t],
    };
    let opts = DdlOptions {
        lock_mode,
        ..opts(server, 5)
    };
    MySqlDialect.render_changes(&diff, &opts)
}

fn one_keyed(change: TableChange, has_rows: Option<bool>, server: ServerVersion) -> DdlStatement {
    let mut s = render_keyed(
        vec![alter_with_rows(change, has_rows)],
        server,
        LockMode::Safe,
    )
    .unwrap();
    assert_eq!(s.len(), 1, "{s:?}");
    s.remove(0)
}

fn key_issues(diff: &SchemaDiff, server: &ServerVersion) -> Vec<(String, String)> {
    MySqlDialect
        .validate_design(&table(vec![]), diff, server)
        .into_iter()
        .map(|i| {
            let params: Vec<String> = i.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            (i.code, params.join(" "))
        })
        .collect()
}

fn keyed_issues(changes: Vec<SchemaChange>, server: &ServerVersion) -> Vec<(String, String)> {
    let diff = SchemaDiff {
        changes,
        tables: vec![keyed()],
    };
    key_issues(&diff, server)
}

/// `ddl.unsupported_attribute`; `named` is `key=value`.
fn attribute(column: &str, attribute: &str, named: &str) -> (String, String) {
    let column = format!("column={column}");
    let attribute = format!("attribute={attribute}");
    let mut params = [attribute.as_str(), column.as_str(), named];
    params.sort();
    (
        codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
        params.join(" "),
    )
}

/// Every key change of [`keyed`], named, with the `has_rows` it runs with.
fn every_key_change() -> Vec<(&'static str, TableChange, Option<bool>)> {
    let t = keyed();
    let expression = IndexPart {
        column: None,
        expression: Some("`total` + 1".into()),
        length: None,
        descending: false,
    };
    vec![
        (
            "add index",
            TableChange::AddIndex {
                index: with_parts(
                    "ix_x",
                    vec![part("total", None, false), part("note", Some(10), false)],
                ),
            },
            None,
        ),
        (
            "add unique btree",
            TableChange::AddIndex {
                index: of_method(unique(index("ux_total", "total")), "BTREE"),
            },
            None,
        ),
        (
            "add full-text",
            TableChange::AddIndex {
                index: of_method(index("ft_note", "note"), "FULLTEXT"),
            },
            None,
        ),
        (
            "add spatial",
            TableChange::AddIndex {
                index: of_method(index("sp_note", "note"), "SPATIAL"),
            },
            None,
        ),
        (
            "add expression index",
            TableChange::AddIndex {
                index: with_parts("ex", vec![expression]),
            },
            None,
        ),
        (
            "drop index",
            TableChange::DropIndex {
                index: t.indexes[2].clone(),
            },
            None,
        ),
        (
            "drop unique",
            TableChange::DropIndex {
                index: t.indexes[1].clone(),
            },
            None,
        ),
        (
            "rename index",
            TableChange::RenameIndex {
                from: "ix_both".into(),
                index: Index {
                    name: "ix_pair".into(),
                    ..t.indexes[2].clone()
                },
            },
            None,
        ),
        (
            "add primary key",
            TableChange::AddPrimaryKey {
                key: primary_key("id"),
            },
            None,
        ),
        (
            "replace primary key",
            TableChange::ReplacePrimaryKey {
                from: primary_key("id"),
                to: PrimaryKey {
                    columns: vec!["total".into(), "id".into()],
                    ..primary_key("id")
                },
            },
            None,
        ),
        (
            "drop primary key",
            TableChange::DropPrimaryKey {
                key: primary_key("id"),
            },
            None,
        ),
        (
            "add foreign key",
            TableChange::AddForeignKey {
                fk: foreign_key("fk_note", "note"),
            },
            Some(true),
        ),
        (
            "add foreign key, unknown rows",
            TableChange::AddForeignKey {
                fk: foreign_key("fk_note", "note"),
            },
            None,
        ),
        (
            "add foreign key, empty table",
            TableChange::AddForeignKey {
                fk: foreign_key("fk_note", "note"),
            },
            Some(false),
        ),
        (
            "drop foreign key",
            TableChange::DropForeignKey {
                fk: t.foreign_keys[0].clone(),
            },
            None,
        ),
        (
            "add check",
            TableChange::AddCheck {
                check: check("ck_note", "`note` <> ''"),
            },
            None,
        ),
        (
            "drop check",
            TableChange::DropCheck {
                check: t.checks[0].clone(),
            },
            None,
        ),
    ]
}

/// Per server of [`matrix`]: `n` for `ALGORITHM=INSTANT`, `p` for
/// `ALGORITHM=INPLACE, LOCK=NONE`, `c` for `ALGORITHM=COPY`, `-` for a
/// change `validate_design` refuses there; then the impact. Probed on
/// 5.7.44, 8.0.28 and 8.0.46 (task-6-report.md).
#[test]
fn mysql_keys_impact_table() {
    const I: Impact = Impact::Instant;
    const P: Impact = Impact::InPlace;
    const R: Impact = Impact::Rewrite;
    const L: Impact = Impact::Locking;
    let same = |clause, impact| [(clause, impact); 6];
    // data_loss, requires_lock
    type Row = (&'static str, [(char, Impact); 6], bool, bool, &'static str);
    let rows: Vec<Row> = vec![
        (
            "add index",
            same('p', P),
            false,
            false,
            "ADD INDEX `ix_x` (`total`, `note`(10))",
        ),
        (
            "add unique btree",
            same('p', P),
            false,
            false,
            "ADD UNIQUE INDEX `ux_total` (`total`) USING BTREE",
        ),
        (
            "add full-text",
            same('p', L),
            false,
            false,
            "ADD FULLTEXT INDEX `ft_note` (`note`)",
        ),
        (
            "add spatial",
            same('p', L),
            false,
            false,
            "ADD SPATIAL INDEX `sp_note` (`note`)",
        ),
        (
            "add expression index",
            same('p', L),
            false,
            false,
            "ADD INDEX `ex` ((`total` + 1))",
        ),
        (
            "drop index",
            same('p', I),
            false,
            false,
            "DROP INDEX `ix_both`",
        ),
        (
            "drop unique",
            same('p', I),
            true,
            false,
            "DROP INDEX `ux_note`",
        ),
        (
            "rename index",
            same('p', I),
            false,
            false,
            "RENAME INDEX `ix_both` TO `ix_pair`",
        ),
        (
            "add primary key",
            same('p', R),
            false,
            false,
            "ADD PRIMARY KEY (`id`)",
        ),
        (
            "replace primary key",
            same('p', R),
            false,
            false,
            "DROP PRIMARY KEY, ADD PRIMARY KEY (`total`, `id`)",
        ),
        (
            "drop primary key",
            same('p', L),
            false,
            false,
            "DROP PRIMARY KEY",
        ),
        (
            "add foreign key",
            same('c', L),
            false,
            true,
            "ADD CONSTRAINT `fk_note` FOREIGN KEY (`note`) REFERENCES `shop`.`customers` (`id`) \
             ON DELETE NO ACTION ON UPDATE NO ACTION",
        ),
        (
            "add foreign key, unknown rows",
            same('c', L),
            false,
            true,
            "ADD CONSTRAINT `fk_note` FOREIGN KEY (`note`) REFERENCES `shop`.`customers` (`id`) \
             ON DELETE NO ACTION ON UPDATE NO ACTION",
        ),
        (
            "add foreign key, empty table",
            same('c', I),
            false,
            false,
            "ADD CONSTRAINT `fk_note` FOREIGN KEY (`note`) REFERENCES `shop`.`customers` (`id`) \
             ON DELETE NO ACTION ON UPDATE NO ACTION",
        ),
        (
            "drop foreign key",
            same('p', I),
            false,
            false,
            "DROP FOREIGN KEY `fk_total`",
        ),
        (
            "add check",
            [('-', L), ('-', L), ('p', L), ('p', L), ('p', L), ('p', L)],
            false,
            false,
            "ADD CONSTRAINT `ck_note` CHECK (`note` <> '')",
        ),
        (
            "drop check",
            [('-', I), ('-', I), ('n', I), ('n', I), ('n', I), ('n', I)],
            false,
            false,
            "DROP CHECK `ck_total`",
        ),
    ];
    let names: Vec<&str> = rows.iter().map(|(n, ..)| *n).collect();
    let changes = every_key_change();
    let all: Vec<&str> = changes.iter().map(|(n, ..)| *n).collect();
    assert_eq!(names, all);
    for ((name, expected, data_loss, requires_lock, sql), (_, change, has_rows)) in
        rows.into_iter().zip(changes)
    {
        for (server, (clause, impact)) in matrix().into_iter().zip(expected) {
            let at = format!("{name} on {server:?}");
            let rendered = render_keyed(
                vec![alter_with_rows(change.clone(), has_rows)],
                server.clone(),
                LockMode::Safe,
            );
            if clause == '-' {
                let e = rendered.unwrap_err();
                assert_eq!(e.code, codes::DDL_VALIDATION_FAILED, "{at}");
                continue;
            }
            let s = rendered.unwrap();
            assert_eq!(s.len(), 1, "{at}");
            let s = &s[0];
            let suffix = match clause {
                'n' => INSTANT,
                'p' => INPLACE,
                _ => COPY,
            };
            let mut sql = sql.to_owned();
            if server.product == SqlProduct::MariaDb && name == "drop check" {
                sql = "DROP CONSTRAINT `ck_total`".into();
            }
            assert_eq!(
                s.sql,
                format!("ALTER TABLE `shop`.`orders` {sql}{suffix}"),
                "{at}"
            );
            assert_eq!(s.sql.matches("ALGORITHM=").count(), 1, "{at}");
            assert_eq!(s.impact, impact, "{at}");
            assert_eq!(s.data_loss, data_loss, "{at}");
            assert_eq!(s.requires_lock, requires_lock, "{at}");
            assert!(!s.transactional, "{at}");
        }
    }
}

#[test]
fn fk_on_table_with_rows_requires_lock_and_copy() {
    let add = || TableChange::AddForeignKey {
        fk: foreign_key("fk_note", "note"),
    };
    for has_rows in [Some(true), None] {
        let s = one_keyed(add(), has_rows, v8_0_36());
        assert!(
            s.sql.ends_with(", ALGORITHM=COPY") && s.requires_lock && s.impact == Impact::Locking
        );
        assert_eq!(s.explain_key, explain::MYSQL_ADD_FOREIGN_KEY);
        assert_eq!(
            (&s.params["foreign_key"][..], &s.params["table"][..]),
            ("fk_note", "customers")
        );
    }
    let s = one_keyed(add(), Some(false), v5_7());
    assert!(s.sql.ends_with(COPY) && !s.requires_lock && s.impact == Impact::Instant);
    assert_eq!(s.explain_key, explain::MYSQL_ADD_FOREIGN_KEY_EMPTY);
}

/// F18: the server refuses to add a foreign key in place, so the lock mode
/// does not take the clause away.
#[test]
fn fk_keeps_algorithm_copy_under_allow_locking() {
    for has_rows in [Some(true), Some(false)] {
        for server in matrix() {
            let change = alter_with_rows(
                TableChange::AddForeignKey {
                    fk: foreign_key("fk_note", "note"),
                },
                has_rows,
            );
            let s = render_keyed(vec![change], server, LockMode::AllowLocking).unwrap();
            assert!(s[0].sql.ends_with(", ALGORITHM=COPY"), "{}", s[0].sql);
            assert!(!s[0].sql.contains("LOCK="), "{}", s[0].sql);
        }
    }
    // Everything else drops the clause.
    let s = render_keyed(
        vec![alter(TableChange::DropForeignKey {
            fk: foreign_key("fk_total", "total"),
        })],
        v8_0_36(),
        LockMode::AllowLocking,
    )
    .unwrap();
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP FOREIGN KEY `fk_total`"
    );
}

/// An `AUTO_INCREMENT` column is never left without a key.
#[test]
fn replace_primary_key_is_one_statement() {
    let mut original = keyed();
    original.columns[0].auto_increment = true;
    let mut draft = original.clone();
    draft.primary_key.as_mut().unwrap().columns = vec!["id".into(), "total".into()];
    let diff = nc_diff::diff_table(Some(&original), &draft, None);
    let s = MySqlDialect
        .render_changes(&diff, &opts(v8_0_36(), 5))
        .unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, ADD PRIMARY KEY (`id`, `total`), \
         ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(s[0].impact, Impact::Rewrite);
    assert_eq!(s[0].explain_key, explain::MYSQL_REPLACE_PRIMARY_KEY);
    assert_eq!(s[0].params["columns"], "id, total");
}

/// Task-2-review I3, with `diff_table` building the groups.
#[test]
fn auto_increment_key_groups_render_as_one_statement() {
    let render = |original: Option<&Table>, draft: &Table| {
        let diff = nc_diff::diff_table(original, draft, None);
        MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap()
    };
    // A new AUTO_INCREMENT column with the key added for it.
    let original = orders();
    let mut draft = original.clone();
    let id = with(not_null(column("serial", "int")), |c| {
        c.id = ElementId("serial".into());
        c.auto_increment = true;
    });
    draft.columns.insert(0, id);
    draft.primary_key = Some(primary_key("serial"));
    let s = render(Some(&original), &draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` ADD COLUMN `serial` int NOT NULL AUTO_INCREMENT FIRST, \
         ADD PRIMARY KEY (`serial`), ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(s[0].impact, Impact::Locking);

    // The drop and add of a changed index that keys such a column.
    let mut original = orders();
    original.columns[0].auto_increment = true;
    original.indexes = vec![unique(index("ix_id", "id"))];
    for (unique_after, loss) in [(false, true), (true, false)] {
        let mut original = original.clone();
        original.indexes[0].unique = !unique_after;
        let mut draft = original.clone();
        draft.indexes[0].unique = unique_after;
        let s = render(Some(&original), &draft);
        assert_eq!(s.len(), 1, "{s:?}");
        let kind = if unique_after { "UNIQUE " } else { "" };
        assert_eq!(
            s[0].sql,
            format!(
                "ALTER TABLE `shop`.`orders` DROP INDEX `ix_id`, ADD {kind}INDEX `ix_id` (`id`), \
                 ALGORITHM=INPLACE, LOCK=NONE"
            )
        );
        assert_eq!((s[0].impact, s[0].data_loss), (Impact::InPlace, loss));
    }

    // A new table keeps the index inline.
    let mut draft = table(vec![
        not_null(column("tenant_id", "int")),
        with(not_null(column("id", "int")), |c| c.auto_increment = true),
    ]);
    draft.primary_key = Some(PrimaryKey {
        columns: vec!["tenant_id".into(), "id".into()],
        ..primary_key("tenant_id")
    });
    draft.indexes = vec![index("ix_id", "id")];
    let s = render(None, &draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "CREATE TABLE `shop`.`orders` (\n  `tenant_id` int NOT NULL,\n  \
         `id` int NOT NULL AUTO_INCREMENT,\n  PRIMARY KEY (`tenant_id`, `id`),\n  \
         KEY `ix_id` (`id`)\n)"
    );
}

#[test]
fn checks_refused_before_8_0_16() {
    let add = alter(TableChange::AddCheck {
        check: check("ck_note", "`note` <> ''"),
    });
    let unsupported = (
        codes::DDL_CHECK_UNSUPPORTED.to_owned(),
        "version=8.0.15".to_owned(),
    );
    assert_eq!(
        keyed_issues(vec![add.clone()], &mysql(8, 0, 15)),
        std::slice::from_ref(&unsupported)
    );
    let drop = alter(TableChange::DropCheck {
        check: check("ck_total", "`total` > 0"),
    });
    assert_eq!(
        keyed_issues(vec![drop], &mysql(8, 0, 15)),
        std::slice::from_ref(&unsupported)
    );
    for server in [mysql(8, 0, 16), server(SqlProduct::MariaDb, (10, 6, 0))] {
        assert_eq!(keyed_issues(vec![add.clone()], &server), []);
    }
    // In a new table too, and not rendered when asked anyway.
    let mut t = table(vec![column("a", "int")]);
    t.checks = vec![check("ck_a", "`a` > 0")];
    let create = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: t }],
        tables: vec![],
    };
    assert_eq!(key_issues(&create, &mysql(8, 0, 15)), [unsupported]);
    let e = MySqlDialect
        .render_changes(&create, &opts(mysql(8, 0, 15), 5))
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);
    assert_eq!(e.detail.as_deref(), Some(codes::DDL_CHECK_UNSUPPORTED));
}

/// What a server would silently take otherwise: the table would never load
/// back as the draft.
#[test]
fn silent_key_differences_are_refused() {
    let add = |index: Index| alter(TableChange::AddIndex { index });
    let descending = add(with_parts("ix_d", vec![part("total", None, true)]));
    let named = "index=ix_d";
    for server in [v5_7(), server(SqlProduct::MariaDb, (10, 6, 0))] {
        assert_eq!(
            keyed_issues(vec![descending.clone()], &server),
            [attribute("total", "descending", named)]
        );
    }
    for server in [mysql(8, 0, 0), server(SqlProduct::MariaDb, (10, 8, 0))] {
        assert_eq!(keyed_issues(vec![descending.clone()], &server), []);
    }

    // HASH: only MEMORY and NDB build one.
    let hash = add(of_method(index("ix_h", "total"), "HASH"));
    assert_eq!(
        keyed_issues(vec![hash.clone()], &v8_0_36()),
        [attribute("ix_h", "using_hash", "index=ix_h")]
    );
    for (engine, refused) in [("MyISAM", true), ("MEMORY", false), ("ndbcluster", false)] {
        let mut t = keyed();
        t.options.engine = Some(engine.into());
        let diff = SchemaDiff {
            changes: vec![hash.clone()],
            tables: vec![t],
        };
        assert_eq!(
            !key_issues(&diff, &v8_0_36()).is_empty(),
            refused,
            "{engine}"
        );
    }
    let unknown = add(of_method(index("ix_r", "total"), "RTREE"));
    assert_eq!(
        keyed_issues(vec![unknown], &v8_0_36()),
        [attribute("ix_r", "index_type", "index=ix_r")]
    );

    // A prefix as long as the column is no prefix.
    for (length, refused) in [(20, true), (25, true), (19, false)] {
        let prefix = add(with_parts("ix_p", vec![part("note", Some(length), false)]));
        let found = keyed_issues(vec![prefix], &v8_0_36());
        let expected = if refused {
            vec![attribute("note", "prefix_length", "index=ix_p")]
        } else {
            vec![]
        };
        assert_eq!(found, expected, "{length}");
    }

    // A nullable primary key column becomes NOT NULL.
    let key = |columns: &[&str]| PrimaryKey {
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        ..primary_key("id")
    };
    let mut t = keyed();
    t.columns[2].nullable = true;
    t.primary_key = None;
    t.foreign_keys.clear();
    let replace = alter(TableChange::AddPrimaryKey {
        key: key(&["id", "total"]),
    });
    let diff = |changes| SchemaDiff {
        changes,
        tables: vec![t.clone()],
    };
    let nullable = (
        codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
        "attribute=primary_key_nullable column=total".to_owned(),
    );
    assert_eq!(
        key_issues(&diff(vec![replace.clone()]), &v8_0_36()),
        std::slice::from_ref(&nullable)
    );
    // Made NOT NULL by the same draft first: fine.
    let not_null_first = change(&t.columns[2], |c| c.nullable = false);
    assert_eq!(
        key_issues(&diff(vec![alter(not_null_first), replace]), &v8_0_36()),
        []
    );
    let mut created = table(vec![column("a", "int")]);
    created.primary_key = Some(key(&["a"]));
    let create = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: created }],
        tables: vec![],
    };
    assert_eq!(
        key_issues(&create, &v8_0_36()),
        [(
            nullable.0.clone(),
            "attribute=primary_key_nullable column=a".to_owned()
        )]
    );

    // MyISAM ignores a foreign key.
    let mut t = keyed();
    t.options.engine = Some("MyISAM".into());
    let fk = alter(TableChange::AddForeignKey {
        fk: foreign_key("fk_note", "note"),
    });
    let diff = SchemaDiff {
        changes: vec![fk],
        tables: vec![t],
    };
    assert_eq!(
        key_issues(&diff, &v8_0_36()),
        [attribute("fk_note", "engine", "foreign_key=fk_note")]
    );

    // An expression that would leave its parentheses.
    let check = alter(TableChange::AddCheck {
        check: check("ck", "`total` > 0) NOT ENFORCED, CHECK (1"),
    });
    assert_eq!(
        keyed_issues(vec![check], &v8_0_36()),
        [attribute("ck", "expression", "check=ck")]
    );
    let escaping = add(with_parts(
        "ex",
        vec![IndexPart {
            column: None,
            expression: Some("1)), DROP INDEX `ix_total`, ADD INDEX `x` ((1".into()),
            length: None,
            descending: false,
        }],
    ));
    assert_eq!(
        keyed_issues(vec![escaping], &v8_0_36()),
        [attribute("ex", "expression", "index=ex")]
    );
}

/// MySQL creates an index for a foreign key that has none, and refuses to
/// drop the last one (1553): the designer never leaves one without.
#[test]
fn foreign_keys_need_an_index() {
    let needs = |fk: &str, columns: &str| {
        (
            codes::DDL_FK_NEEDS_INDEX.to_owned(),
            format!("columns={columns} foreign_key={fk}"),
        )
    };
    let add_fk = |fk| alter(TableChange::AddForeignKey { fk });
    let t = keyed();
    // `id` is the primary key's first column, `note` has `ux_note`.
    for column in ["id", "note"] {
        assert_eq!(
            keyed_issues(vec![add_fk(foreign_key("fk", column))], &v8_0_36()),
            []
        );
    }
    let mut two = foreign_key("fk", "note");
    two.columns.push("total".into());
    two.ref_columns.push("code".into());
    // `ix_both (note, total)`.
    assert_eq!(keyed_issues(vec![add_fk(two.clone())], &v8_0_36()), []);
    two.columns.reverse();
    assert_eq!(
        keyed_issues(vec![add_fk(two)], &v8_0_36()),
        [needs("fk", "total, note")]
    );
    // An index added by the same diff, before the key.
    let mut bare = t.clone();
    bare.indexes.clear();
    bare.foreign_keys.clear();
    let diff = |changes| SchemaDiff {
        changes,
        tables: vec![bare.clone()],
    };
    let fk = foreign_key("fk", "total");
    assert_eq!(
        key_issues(&diff(vec![add_fk(fk.clone())]), &v8_0_36()),
        [needs("fk", "total")]
    );
    let ix = alter(TableChange::AddIndex {
        index: index("ix", "total"),
    });
    assert_eq!(
        key_issues(&diff(vec![ix, add_fk(fk.clone())]), &v8_0_36()),
        []
    );
    // A prefix or a full-text index does not back it.
    for index in [
        with_parts("ix", vec![part("total", Some(2), false)]),
        of_method(index("ix", "total"), "FULLTEXT"),
    ] {
        let changes = vec![alter(TableChange::AddIndex { index }), add_fk(fk.clone())];
        assert_eq!(
            key_issues(&diff(changes), &v8_0_36()),
            [needs("fk", "total")]
        );
    }

    // Dropping the last index of a foreign key that stays.
    let drop = alter(TableChange::DropIndex {
        index: t.indexes[0].clone(),
    });
    assert_eq!(
        keyed_issues(vec![drop.clone()], &v8_0_36()),
        [needs("fk_total", "total")]
    );
    let drop_fk = alter(TableChange::DropForeignKey {
        fk: t.foreign_keys[0].clone(),
    });
    assert_eq!(keyed_issues(vec![drop_fk, drop.clone()], &v8_0_36()), []);
    // A foreign key this rule finds no index for on the server is left alone.
    let mut odd = keyed();
    odd.indexes.remove(0);
    let diff = SchemaDiff {
        changes: vec![alter(TableChange::DropIndex {
            index: odd.indexes[1].clone(),
        })],
        tables: vec![odd],
    };
    assert_eq!(key_issues(&diff, &v8_0_36()), []);

    // In a new table, which `nc-diff` gives its keys as later changes.
    let mut created = table(vec![not_null(column("id", "int")), column("c", "int")]);
    created.foreign_keys = vec![foreign_key("fk_c", "c")];
    let create = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: created }],
        tables: vec![],
    };
    assert_eq!(key_issues(&create, &v8_0_36()), [needs("fk_c", "c")]);
}

/// InnoDB drops the index it made for a foreign key once another one backs
/// it, so such an index must be dropped by the draft too.
#[test]
fn an_implicit_foreign_key_index_is_dropped_by_the_draft() {
    let replaced = |index: &str, fk: &str| {
        (
            codes::DDL_FK_INDEX_REPLACED.to_owned(),
            format!("foreign_key={fk} index={index}"),
        )
    };
    let covering = || {
        alter(TableChange::AddIndex {
            index: with_parts(
                "ix_wide",
                vec![part("total", None, false), part("note", None, false)],
            ),
        })
    };
    let render_on = |t: &Table, changes: Vec<SchemaChange>| {
        let diff = SchemaDiff {
            changes,
            tables: vec![t.clone()],
        };
        key_issues(&diff, &v8_0_36())
    };
    // Named after the constraint, or after its first column when the server
    // named the constraint.
    for (fk_name, index_name, refused) in [
        ("fk_total", "fk_total", true),
        ("FK_Total", "fk_total", true),
        ("orders_ibfk_1", "total", true),
        ("orders_ibfk_12", "total_2", true),
        ("orders_ibfk_1", "ix_total", false),
        ("fk_total", "total", false),
        ("orders_ibfk_x", "total", false),
    ] {
        let mut t = keyed();
        t.indexes[0].name = index_name.into();
        t.foreign_keys[0].name = fk_name.into();
        let expected = if refused {
            vec![replaced(index_name, fk_name)]
        } else {
            vec![]
        };
        assert_eq!(
            render_on(&t, vec![covering()]),
            expected,
            "{fk_name} {index_name}"
        );
    }
    let mut t = keyed();
    t.indexes[0].name = "fk_total".into();
    // A new primary key that backs it too.
    let pk = alter(TableChange::ReplacePrimaryKey {
        from: primary_key("id"),
        to: PrimaryKey {
            columns: vec!["total".into(), "id".into()],
            ..primary_key("id")
        },
    });
    assert_eq!(render_on(&t, vec![pk]), [replaced("fk_total", "fk_total")]);
    // Dropped in the same group, as `nc-diff` places it.
    let drop = in_group(
        TableChange::DropIndex {
            index: t.indexes[0].clone(),
        },
        Some(1),
    );
    let mut add = covering();
    if let SchemaChange::AlterTable { group, .. } = &mut add {
        *group = Some(1);
    }
    assert_eq!(render_on(&t, vec![drop.clone(), add.clone()]), []);
    let s = MySqlDialect
        .render_changes(
            &SchemaDiff {
                changes: vec![drop, add],
                tables: vec![t.clone()],
            },
            &opts(v8_0_36(), 5),
        )
        .unwrap();
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP INDEX `fk_total`, ADD INDEX `ix_wide` (`total`, `note`), \
         ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(s[0].impact, Impact::InPlace);
    // An index that does not back the key changes nothing.
    let other = alter(TableChange::AddIndex {
        index: index("ix_note", "note"),
    });
    assert_eq!(render_on(&t, vec![other]), []);
}

/// What the designer keeps read-only is never written out without its
/// attributes: an error, whatever reaches the renderer.
#[test]
fn read_only_keys_are_never_restated() {
    let attributes = vec!["comment".to_owned()];
    let index = Index {
        unsupported: attributes.clone(),
        ..index("ix_c", "note")
    };
    let key = PrimaryKey {
        unsupported: vec!["prefix".into()],
        ..primary_key("id")
    };
    let fk = ForeignKey {
        unsupported: vec!["match_full".into()],
        ..foreign_key("fk_note", "note")
    };
    let check = Check {
        unsupported: vec!["not_enforced".into()],
        ..check("ck", "1")
    };
    for change in [
        TableChange::AddIndex {
            index: index.clone(),
        },
        TableChange::AddPrimaryKey { key: key.clone() },
        TableChange::ReplacePrimaryKey {
            from: key.clone(),
            to: primary_key("id"),
        },
        TableChange::ReplacePrimaryKey {
            from: primary_key("id"),
            to: key.clone(),
        },
        TableChange::AddForeignKey { fk: fk.clone() },
        TableChange::AddCheck {
            check: check.clone(),
        },
    ] {
        let e = render_keyed(vec![alter(change.clone())], v8_0_36(), LockMode::Safe).unwrap_err();
        assert_eq!(e.code, codes::DDL_VALIDATION_FAILED, "{change:?}");
    }
    let mut t = table(vec![
        not_null(column("id", "int")),
        column("note", "varchar(20)"),
    ]);
    t.indexes = vec![index.clone()];
    let create = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: t }],
        tables: vec![],
    };
    let e = MySqlDialect
        .render_changes(&create, &opts(v8_0_36(), 5))
        .unwrap_err();
    assert_eq!(e.code, codes::DDL_VALIDATION_FAILED);

    // Renamed or dropped, it keeps them or goes with them.
    let s = one_keyed(
        TableChange::RenameIndex {
            from: "ix_c".into(),
            index: Index {
                name: "ix_d".into(),
                ..index.clone()
            },
        },
        None,
        v8_0_36(),
    );
    assert!(s.sql.contains("RENAME INDEX `ix_c` TO `ix_d`"));
    let s = one_keyed(TableChange::DropIndex { index }, None, v8_0_36());
    assert!(s.sql.contains("DROP INDEX `ix_c`"));
}

/// Nothing `load_model` reads back is left out of `CREATE TABLE`.
#[test]
fn create_table_writes_every_key_inline() {
    let mut t = table(vec![
        not_null(column("id", "int")),
        column("note", "varchar(20)"),
        column("total", "int"),
    ]);
    t.primary_key = Some(primary_key("id"));
    t.indexes = vec![
        with_parts(
            "ix_parts",
            vec![part("note", Some(10), true), part("total", None, false)],
        ),
        of_method(unique(index("ux_total", "total")), "BTREE"),
        of_method(index("ft_note", "note"), "FULLTEXT"),
    ];
    let mut fk = foreign_key("fk_total", "total");
    fk.ref_table.database = "billing".into();
    fk.on_delete = FkAction::Cascade;
    fk.on_update = FkAction::Restrict;
    t.foreign_keys = vec![fk];
    t.checks = vec![check("ck_total", "`total` > 0")];
    t.options.engine = Some("InnoDB".into());
    let create = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: t }],
        tables: vec![],
    };
    let s = MySqlDialect
        .render_changes(&create, &opts(v8_0_36(), 5))
        .unwrap();
    assert_eq!(
        s[0].sql,
        "CREATE TABLE `shop`.`orders` (\n  \
         `id` int NOT NULL,\n  \
         `note` varchar(20) NULL,\n  \
         `total` int NULL,\n  \
         PRIMARY KEY (`id`),\n  \
         KEY `ix_parts` (`note`(10) DESC, `total`),\n  \
         UNIQUE KEY `ux_total` (`total`) USING BTREE,\n  \
         FULLTEXT KEY `ft_note` (`note`),\n  \
         CONSTRAINT `fk_total` FOREIGN KEY (`total`) REFERENCES `billing`.`customers` (`id`) \
         ON DELETE CASCADE ON UPDATE RESTRICT,\n  \
         CONSTRAINT `ck_total` CHECK (`total` > 0)\n\
         ) ENGINE=InnoDB"
    );
    assert_eq!(
        (s[0].impact, s[0].explain_key.as_str()),
        (Impact::Instant, explain::MYSQL_CREATE_TABLE)
    );
}

/// The labels of key changes depend on the table as Task 5 probed it: a
/// full-text or spatial index makes primary key changes lock, and every key
/// change of a table that is not InnoDB locks, except a rename from 8.0.28.
#[test]
fn key_labels_per_table_kind() {
    let changes = || -> Vec<(&str, TableChange)> {
        vec![
            (
                "add index",
                TableChange::AddIndex {
                    index: index("ix_new", "total"),
                },
            ),
            (
                "drop index",
                TableChange::DropIndex {
                    index: index("ix", "note"),
                },
            ),
            (
                "rename index",
                TableChange::RenameIndex {
                    from: "ix".into(),
                    index: index("ix2", "note"),
                },
            ),
            (
                "add primary key",
                TableChange::AddPrimaryKey {
                    key: primary_key("id"),
                },
            ),
            (
                "drop foreign key",
                TableChange::DropForeignKey {
                    fk: foreign_key("fk", "total"),
                },
            ),
            (
                "add check",
                TableChange::AddCheck {
                    check: check("ck_new", "`total` > 0"),
                },
            ),
            (
                "drop check",
                TableChange::DropCheck {
                    check: check("ck", "`total` > 0"),
                },
            ),
        ]
    };
    for (kind, mut t) in table_kinds() {
        t.primary_key = None;
        for (name, change) in changes() {
            for server in [v5_7(), mysql(8, 0, 28), v8_0_36()] {
                if name.contains("check") && !server.at_least(8, 0, 16) {
                    continue;
                }
                let s = one_of(t.clone(), change.clone(), server.clone());
                let at = format!("{kind}: {name} on {server:?}");
                let expected = match (kind, name) {
                    ("MyISAM", "rename index") if server.at_least(8, 0, 28) => Impact::Instant,
                    ("MyISAM", _) => Impact::Locking,
                    ("fulltext" | "spatial", "add primary key") => Impact::Locking,
                    (_, "add primary key") => Impact::Rewrite,
                    (_, "add index") => Impact::InPlace,
                    (_, "add check") => Impact::Locking,
                    _ => Impact::Instant,
                };
                assert_eq!(s.impact, expected, "{at}");
                // Only an InnoDB table drops a check instantly (8.0.46
                // refuses `INSTANT` and `INPLACE` on MyISAM, 1845).
                let suffix = if name == "drop check" && kind != "MyISAM" {
                    INSTANT
                } else {
                    INPLACE
                };
                assert!(s.sql.ends_with(suffix), "{at}: {}", s.sql);
            }
        }
    }
}

/// A group's explanation never contradicts its label: the strongest member,
/// among those the first that loses data, else the earliest.
#[test]
fn a_group_is_explained_by_its_most_significant_member() {
    let render = |original: &Table, draft: &Table| {
        let diff = nc_diff::diff_table(Some(original), draft, None);
        MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap()
    };
    // An AUTO_INCREMENT column with its primary key: Locking, as the column.
    let original = orders();
    let mut draft = original.clone();
    draft.columns.insert(
        0,
        with(not_null(column("serial", "int")), |c| {
            c.id = ElementId("serial".into());
            c.auto_increment = true;
        }),
    );
    draft.primary_key = Some(primary_key("serial"));
    let s = render(&original, &draft);
    assert_eq!(s.len(), 1);
    assert_eq!(
        (s[0].impact, s[0].explain_key.as_str()),
        (Impact::Locking, explain::MYSQL_ADD_COLUMN_LOCKING)
    );
    assert_eq!(s[0].params["column"], "serial");

    // The primary key that backs a foreign key replaced with a new index:
    // Rewrite, as the primary key.
    let mut original = keyed();
    original.indexes.clear();
    original.primary_key = Some(PrimaryKey {
        columns: vec!["total".into(), "id".into()],
        ..primary_key("id")
    });
    let mut draft = original.clone();
    draft.primary_key = Some(primary_key("id"));
    draft.indexes = vec![index("ix_total", "total")];
    let s = render(&original, &draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, ADD PRIMARY KEY (`id`), \
         ADD INDEX `ix_total` (`total`), ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(
        (s[0].impact, s[0].explain_key.as_str()),
        (Impact::Rewrite, explain::MYSQL_REPLACE_PRIMARY_KEY)
    );

    // A changed unique index: explained by the stronger add, while the
    // drop's data_loss still flags the statement.
    let mut original = keyed();
    original.indexes[0].unique = true;
    let mut draft = original.clone();
    draft.indexes[0].unique = false;
    let s = render(&original, &draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        (s[0].impact, s[0].data_loss, s[0].explain_key.as_str()),
        (Impact::InPlace, true, explain::MYSQL_ADD_INDEX)
    );

    // A surrogate AUTO_INCREMENT key replaces a key that backs a foreign key,
    // and the column it loses: Locking, and explained as a lock that also
    // loses `code`.
    let mut original = keyed();
    original.indexes.clear();
    original.columns.push(not_null(column("code", "int")));
    original.primary_key = Some(PrimaryKey {
        columns: vec!["total".into(), "code".into()],
        ..primary_key("id")
    });
    let mut draft = original.clone();
    draft.columns.retain(|c| c.name != "code");
    draft.columns.insert(
        0,
        with(not_null(column("sid", "int")), |c| {
            c.id = ElementId("sid".into());
            c.auto_increment = true;
        }),
    );
    draft.primary_key = Some(primary_key("sid"));
    draft.indexes = vec![index("ix_total", "total")];
    let s = render(&original, &draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, DROP COLUMN `code`, \
         ADD COLUMN `sid` int NOT NULL AUTO_INCREMENT FIRST, ADD PRIMARY KEY (`sid`), \
         ADD INDEX `ix_total` (`total`), ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(
        (s[0].impact, s[0].data_loss, s[0].explain_key.as_str()),
        (Impact::Locking, true, explain::MYSQL_LOCKING_WITH_DATA_LOSS)
    );
    assert_eq!(s[0].params["columns"], "code");
}

/// Task-6 re-review ruling: the primary key backs a foreign key and loses
/// a dropped column; the whole key change is one statement, which the
/// server applies at once (no 1553, 1062 or 1068 part-way).
#[test]
fn a_primary_key_that_backs_a_foreign_key_and_loses_a_column() {
    let mut original = keyed();
    original.indexes.clear();
    original.columns.push(not_null(column("code", "int")));
    original.primary_key = Some(PrimaryKey {
        columns: vec!["total".into(), "code".into()],
        ..primary_key("id")
    });
    let render = |draft: &Table| {
        let diff = nc_diff::diff_table(Some(&original), draft, None);
        assert_eq!(key_issues(&diff, &v8_0_36()), []);
        let mut s = MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        s.remove(0)
    };
    let mut draft = original.clone();
    draft.columns.retain(|c| c.name != "code");
    draft.primary_key = Some(primary_key("id"));
    draft.indexes = vec![index("ix_total", "total")];
    let s = render(&draft);
    assert_eq!(
        s.sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, DROP COLUMN `code`, \
         ADD PRIMARY KEY (`id`), ADD INDEX `ix_total` (`total`), ALGORITHM=INPLACE, LOCK=NONE"
    );
    // Explained by the column it loses: data_loss comes first.
    assert_eq!(
        (s.impact, s.data_loss, s.explain_key.as_str()),
        (Impact::Rewrite, true, explain::MYSQL_DROP_COLUMN_REWRITE)
    );

    // The key keeps backing the foreign key without `code` (N2).
    let mut draft = original.clone();
    draft.columns.retain(|c| c.name != "code");
    draft.primary_key = Some(primary_key("total"));
    let s = render(&draft);
    assert_eq!(
        s.sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, DROP COLUMN `code`, \
         ADD PRIMARY KEY (`total`), ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!((s.impact, s.data_loss), (Impact::Rewrite, true));

    // Dropped without a new one: with the new index, under a lock.
    let mut draft = original.clone();
    draft.primary_key = None;
    draft.indexes = vec![index("ix_total", "total")];
    let s = render(&draft);
    assert_eq!(
        s.sql,
        "ALTER TABLE `shop`.`orders` DROP PRIMARY KEY, ADD INDEX `ix_total` (`total`), \
         ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!(
        (s.impact, s.explain_key.as_str()),
        (Impact::Locking, explain::MYSQL_DROP_PRIMARY_KEY)
    );
}

/// Task-6 re-review 2, N3: what conflicts with a key group joins it, so the
/// whole draft is one statement the server applies at once.
#[test]
fn changes_that_conflict_with_a_key_group_join_it() {
    let mut original = keyed();
    original.indexes = vec![index("ix_total", "total")];
    original.columns.push(not_null(column("code", "int")));
    original.columns.push(column("alt", "int"));
    original.primary_key = Some(PrimaryKey {
        columns: vec!["note".into(), "code".into()],
        ..primary_key("id")
    });
    original.columns[1].nullable = false;
    let n1 = |t: &mut Table| {
        t.columns.retain(|c| c.name != "code");
        t.indexes.clear();
        t.primary_key = Some(PrimaryKey {
            columns: vec!["total".into(), "id".into()],
            ..primary_key("id")
        });
    };
    let render = |draft: &Table| {
        let diff = nc_diff::diff_table(Some(&original), draft, None);
        assert_eq!(key_issues(&diff, &v8_0_36()), []);
        MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap()
    };
    // A rename into the dropped key column's name.
    let mut draft = original.clone();
    n1(&mut draft);
    for c in draft.columns.iter_mut().filter(|c| c.name == "alt") {
        c.name = "code".into();
    }
    let s = render(&draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP INDEX `ix_total`, DROP PRIMARY KEY, \
         DROP COLUMN `code`, RENAME COLUMN `alt` TO `code`, ADD PRIMARY KEY (`total`, `id`), \
         ALGORITHM=INPLACE, LOCK=NONE"
    );
    // An old key column made nullable once it leaves the key.
    let mut draft = original.clone();
    n1(&mut draft);
    draft.columns[1].nullable = true;
    let s = render(&draft);
    assert_eq!(s.len(), 1, "{s:?}");
    assert!(
        s[0].sql
            .contains("DROP COLUMN `code`, MODIFY COLUMN `note` varchar(20) NULL, ADD PRIMARY KEY"),
        "{}",
        s[0].sql
    );
    // The column re-added under the dropped name, and an unrelated change
    // outside the group.
    let mut draft = original.clone();
    n1(&mut draft);
    draft.columns.push(with(column("code", "varchar(5)"), |c| {
        c.id = ElementId("new code".into())
    }));
    draft.indexes.push(index("ix_alt", "alt"));
    let s = render(&draft);
    assert_eq!(s.len(), 2, "{s:?}");
    assert!(
        s[0].sql
            .contains("DROP COLUMN `code`, ADD COLUMN `code` varchar(5) NULL")
    );
    assert!(s[1].sql.contains("ADD INDEX `ix_alt`"));
}

/// A column made nullable while the primary key still holds it: wrong when
/// the key keeps it (`primary_key_nullable`). When the draft replaces the
/// key without it (the deferred Task 2 case), `nc-diff` puts the change in
/// the key's statement, which MySQL accepts (fix round 4).
#[test]
fn a_key_column_made_nullable_is_refused_before_anything_runs() {
    let mut original = keyed();
    original.columns.push(not_null(column("code", "int")));
    original.primary_key = Some(PrimaryKey {
        columns: vec!["id".into(), "code".into()],
        ..primary_key("id")
    });
    let mut draft = original.clone();
    draft.columns[3].nullable = true;
    let diff = nc_diff::diff_table(Some(&original), &draft, None);
    assert_eq!(
        key_issues(&diff, &v8_0_36()),
        [(
            codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
            "attribute=primary_key_nullable column=code".to_owned()
        )]
    );
    draft.primary_key = Some(primary_key("id"));
    let diff = nc_diff::diff_table(Some(&original), &draft, None);
    assert_eq!(key_issues(&diff, &v8_0_36()), []);
    for server in [v5_7(), v8_0_36()] {
        let s = MySqlDialect
            .render_changes(&diff, &opts(server, 5))
            .unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(
            s[0].sql,
            "ALTER TABLE `shop`.`orders` MODIFY COLUMN `code` int NULL, DROP PRIMARY KEY, \
             ADD PRIMARY KEY (`id`), ALGORITHM=INPLACE, LOCK=NONE"
        );
    }
}

/// Fix round 4, rule 2: a statement is judged by the table before and after
/// it. `ddl.change_order` is left for orders `nc-diff` does not give: the
/// nullable column in a statement of its own before the key change, or a
/// second primary key.
#[test]
fn a_statement_is_judged_as_a_whole() {
    let mut t = keyed();
    t.columns[1].nullable = false;
    t.primary_key = Some(PrimaryKey {
        columns: vec!["id".into(), "note".into()],
        ..primary_key("id")
    });
    let note = t.columns[1].clone();
    let nullable = || change(&note, |c| c.nullable = true);
    let replace = |columns: &[&str]| TableChange::ReplacePrimaryKey {
        from: t.primary_key.clone().unwrap(),
        to: PrimaryKey {
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            ..primary_key("id")
        },
    };
    let issues = |changes: Vec<SchemaChange>| {
        let diff = SchemaDiff {
            changes,
            tables: vec![t.clone()],
        };
        key_issues(&diff, &v8_0_36())
    };
    let order = |name: &str| (codes::DDL_CHANGE_ORDER.to_owned(), format!("name={name}"));
    // One statement, in either member order.
    for g in [
        vec![
            in_group(nullable(), Some(1)),
            in_group(replace(&["id"]), Some(1)),
        ],
        vec![
            in_group(replace(&["id"]), Some(1)),
            in_group(nullable(), Some(1)),
        ],
    ] {
        assert_eq!(issues(g), []);
    }
    // Two statements: the key still holds `note` after the first.
    assert_eq!(
        issues(vec![alter(nullable()), alter(replace(&["id"]))]),
        [order("note")]
    );
    // The statement's key holds it: the draft is wrong.
    assert_eq!(
        issues(vec![
            in_group(replace(&["note", "id"]), Some(1)),
            in_group(nullable(), Some(1)),
        ]),
        [(
            codes::DDL_UNSUPPORTED_ATTRIBUTE.to_owned(),
            "attribute=primary_key_nullable column=note".to_owned()
        )]
    );
    // A second primary key, and the same with the old one dropped first.
    let add = || TableChange::AddPrimaryKey {
        key: primary_key("total"),
    };
    assert_eq!(issues(vec![alter(add())]), [order("PRIMARY")]);
    let drop = TableChange::DropPrimaryKey {
        key: t.primary_key.clone().unwrap(),
    };
    assert_eq!(
        issues(vec![in_group(drop, Some(1)), in_group(add(), Some(1))]),
        []
    );
}

/// Fix round 4, rule 1: in one `ALTER TABLE` each column and index has one
/// clause, naming it as it was before the statement (re-review 3, I-1 and
/// N3 remainder (a)). The N1 draft of [`changes_that_conflict_with_a_key_group_join_it`]
/// with renames of the dropped name and of old key columns.
#[test]
fn one_statement_names_each_column_once() {
    let mut original = keyed();
    original.indexes = vec![index("ix_total", "total")];
    original.columns.push(not_null(column("code", "int")));
    original.columns.push(column("alt", "int"));
    original.primary_key = Some(PrimaryKey {
        columns: vec!["note".into(), "code".into()],
        ..primary_key("id")
    });
    original.columns[1].nullable = false;
    let n1 = |t: &mut Table| {
        t.columns.retain(|c| c.name != "code");
        t.indexes.clear();
        t.primary_key = Some(PrimaryKey {
            columns: vec!["total".into(), "id".into()],
            ..primary_key("id")
        });
    };
    let rename = |t: &mut Table, from: &str, to: &str| {
        for c in t.columns.iter_mut().filter(|c| c.name == from) {
            c.name = to.into();
        }
    };
    let render = |draft: &Table, server: ServerVersion| {
        let diff = nc_diff::diff_table(Some(&original), draft, None);
        assert_eq!(key_issues(&diff, &server), []);
        let s = MySqlDialect
            .render_changes(&diff, &opts(server, 5))
            .unwrap();
        s.into_iter().map(|s| s.sql).collect::<Vec<_>>()
    };
    let head = "ALTER TABLE `shop`.`orders` DROP INDEX `ix_total`, DROP PRIMARY KEY, \
                DROP COLUMN `code`, ";
    let tail = ", ADD PRIMARY KEY (`total`, `id`), ALGORITHM=INPLACE, LOCK=NONE";

    // Renamed into the dropped name and retyped: N3 remainder (a).
    let mut draft = original.clone();
    n1(&mut draft);
    rename(&mut draft, "alt", "code");
    draft.columns[3].data_type = "bigint".into();
    for server in [v5_7(), v8_0_36()] {
        assert_eq!(
            render(&draft, server),
            [format!(
                "{head}CHANGE COLUMN `alt` `code` bigint NULL{tail}"
            )]
        );
    }

    // An old key column renamed, with a comment (I-1): the rename runs by
    // itself first, the new definition in the group.
    let mut draft = original.clone();
    n1(&mut draft);
    rename(&mut draft, "note", "memo");
    draft.columns[1].comment = Some("m".into());
    let group = format!("{head}MODIFY COLUMN `memo` varchar(20) NOT NULL COMMENT 'm'{tail}");
    assert_eq!(
        render(&draft, v8_0_36()),
        [
            "ALTER TABLE `shop`.`orders` RENAME COLUMN `note` TO `memo`, ALGORITHM=INSTANT"
                .to_owned(),
            group.clone()
        ]
    );
    assert_eq!(
        render(&draft, v5_7()),
        [
            "ALTER TABLE `shop`.`orders` CHANGE COLUMN `note` `memo` varchar(20) NOT NULL, \
             ALGORITHM=INPLACE, LOCK=NONE"
                .to_owned(),
            group
        ]
    );

    // Renamed and moved: the rename, the move, then the group.
    let mut draft = original.clone();
    n1(&mut draft);
    rename(&mut draft, "note", "memo");
    let memo = draft.columns.remove(1);
    draft.columns.insert(0, memo);
    let s = render(&draft, v8_0_36());
    assert_eq!(s.len(), 3, "{s:?}");
    assert!(s[1].contains("MODIFY COLUMN `memo` varchar(20) NOT NULL FIRST"));
    assert_eq!(s[2], format!("{}{tail}", head.trim_end_matches(", ")));

    // A foreign key's column renamed into the freed name: it cannot run
    // before the group (1060) nor in it, which drops its index (1553).
    let mut draft = original.clone();
    n1(&mut draft);
    rename(&mut draft, "total", "code");
    draft.primary_key = Some(PrimaryKey {
        columns: vec!["code".into(), "id".into()],
        ..primary_key("id")
    });
    draft.foreign_keys[0].columns = vec!["code".into()];
    let diff = nc_diff::diff_table(Some(&original), &draft, None);
    assert_eq!(
        key_issues(&diff, &v8_0_36()),
        [(codes::DDL_CHANGE_ORDER.to_owned(), "name=total".to_owned())]
    );
}

/// Re-review 3, I-2: an old key column made nullable in a group whose key
/// change drops no column (`ReplacePrimaryKey`) is accepted: the statement
/// leaves it out of the key.
#[test]
fn a_column_made_nullable_in_a_replaced_key_group() {
    let render = |original: &Table, draft: &Table| {
        let diff = nc_diff::diff_table(Some(original), draft, None);
        assert_eq!(key_issues(&diff, &v8_0_36()), []);
        let s = MySqlDialect
            .render_changes(&diff, &opts(v8_0_36(), 5))
            .unwrap();
        s.into_iter().map(|s| s.sql).collect::<Vec<_>>()
    };
    let key = |columns: &[&str]| PrimaryKey {
        columns: columns.iter().map(|c| (*c).to_owned()).collect(),
        ..primary_key("id")
    };
    // P4b: the key (total, note) backs the foreign key; an index does next.
    let mut original = keyed();
    original.columns[1].nullable = false;
    original.indexes.clear();
    original.primary_key = Some(key(&["total", "note"]));
    let mut draft = original.clone();
    draft.primary_key = Some(key(&["id"]));
    draft.indexes = vec![index("ix_t", "total")];
    draft.columns[1].nullable = true;
    assert_eq!(
        render(&original, &draft),
        [
            "ALTER TABLE `shop`.`orders` MODIFY COLUMN `note` varchar(20) NULL, \
          DROP PRIMARY KEY, ADD PRIMARY KEY (`id`), ADD INDEX `ix_t` (`total`), \
          ALGORITHM=INPLACE, LOCK=NONE"
        ]
    );
    // P5: `ix_total` backs it; the key (total, id) does next.
    let mut original = keyed();
    original.columns[1].nullable = false;
    original.indexes = vec![index("ix_total", "total")];
    original.primary_key = Some(key(&["note", "id"]));
    let mut draft = original.clone();
    draft.primary_key = Some(key(&["total", "id"]));
    draft.indexes.clear();
    draft.columns[1].nullable = true;
    assert_eq!(
        render(&original, &draft),
        ["ALTER TABLE `shop`.`orders` DROP INDEX `ix_total`, \
          MODIFY COLUMN `note` varchar(20) NULL, DROP PRIMARY KEY, \
          ADD PRIMARY KEY (`total`, `id`), ALGORITHM=INPLACE, LOCK=NONE"]
    );
}

/// Members of a statement that name one column or index twice in a way no
/// single clause says are refused, never rendered as two clauses.
#[test]
fn a_statement_never_names_an_element_twice() {
    let alt = column("alt", "int");
    let mut t = orders();
    t.columns.push(alt.clone());
    t.indexes = vec![index("ix_a", "alt"), index("ix_b", "total")];
    let render = |changes: Vec<TableChange>| {
        let diff = SchemaDiff {
            changes: changes.into_iter().map(|c| in_group(c, Some(1))).collect(),
            tables: vec![t.clone()],
        };
        MySqlDialect.render_changes(&diff, &opts(v8_0_36(), 5))
    };
    let drop = || TableChange::DropColumn {
        column: alt.clone(),
    };
    let refused = [
        vec![drop(), change(&alt, |c| c.data_type = "bigint".into())],
        vec![
            add(column("z", "int"), ColumnPosition::Last),
            change(&column("z", "int"), |c| c.data_type = "bigint".into()),
        ],
        vec![
            TableChange::DropIndex {
                index: index("ix_a", "alt"),
            },
            TableChange::RenameIndex {
                from: "ix_a".into(),
                index: index("ix_z", "alt"),
            },
        ],
    ];
    for changes in refused {
        assert!(render(changes.clone()).is_err(), "{changes:?}");
    }
    // A column swap through a temporary name is one clause per column.
    let rename_column = |from: &Column, to: &str| TableChange::RenameColumn {
        from: from.name.clone(),
        column: with(from.clone(), |c| c.name = to.into()),
    };
    let note = column("note", "varchar(20)");
    let tmp = with(note.clone(), |c| c.name = "__nc_tmp_1".into());
    let swap = vec![
        rename_column(&note, "__nc_tmp_1"),
        rename_column(&alt, "note"),
        rename_column(&tmp, "alt"),
    ];
    let diff = SchemaDiff {
        changes: swap.into_iter().map(|c| in_group(c, Some(1))).collect(),
        tables: vec![t.clone()],
    };
    for (server, sql) in [
        (
            v8_0_36(),
            "RENAME COLUMN `note` TO `alt`, RENAME COLUMN `alt` TO `note`, ALGORITHM=INSTANT",
        ),
        (
            v5_7(),
            "CHANGE COLUMN `note` `alt` varchar(20) NULL, CHANGE COLUMN `alt` `note` int NULL, \
             ALGORITHM=INPLACE, LOCK=NONE",
        ),
    ] {
        let s = MySqlDialect
            .render_changes(&diff, &opts(server, 5))
            .unwrap();
        assert_eq!(s[0].sql, format!("ALTER TABLE `shop`.`orders` {sql}"));
    }
    // An index swap through a temporary name is one clause per index.
    let rename = |from: &str, to: &str, column: &str| TableChange::RenameIndex {
        from: from.into(),
        index: index(to, column),
    };
    let s = render(vec![
        rename("ix_a", "__nc_tmp_1", "alt"),
        rename("ix_b", "ix_a", "total"),
        rename("__nc_tmp_1", "ix_b", "alt"),
    ])
    .unwrap();
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` RENAME INDEX `ix_a` TO `ix_b`, \
         RENAME INDEX `ix_b` TO `ix_a`, ALGORITHM=INPLACE, LOCK=NONE"
    );
}

/// Nothing known of the table: a foreign key is taken to lock it.
#[test]
fn a_foreign_key_on_an_unknown_table_locks() {
    let diff = SchemaDiff {
        changes: vec![alter_with_rows(
            TableChange::AddForeignKey {
                fk: foreign_key("fk_note", "note"),
            },
            Some(false),
        )],
        tables: vec![],
    };
    let s = MySqlDialect
        .render_changes(&diff, &opts(v8_0_36(), 5))
        .unwrap();
    assert!(s[0].sql.ends_with(COPY));
    assert!(s[0].requires_lock && s[0].impact == Impact::Locking);
    assert_eq!(s[0].explain_key, explain::MYSQL_UNKNOWN_TABLE);
}

/// A key that still holds a column, as in a group that replaces the key,
/// keeps `DROP COLUMN` from running instantly.
#[test]
fn dropping_a_column_a_key_holds_is_not_instant() {
    let drop = || TableChange::DropColumn {
        column: column("note", "varchar(20)"),
    };
    let plain = one_of(orders(), drop(), v8_0_36());
    assert!(plain.sql.ends_with(INSTANT), "{}", plain.sql);
    let mut t = orders();
    t.indexes = vec![index("ix_note", "note")];
    let held = one_of(t, drop(), v8_0_36());
    assert!(held.sql.ends_with(INPLACE), "{}", held.sql);
    assert_eq!(held.impact, Impact::Rewrite);
}

/// `nc-diff` replaces the last index of a foreign key in one group (1553).
#[test]
fn foreign_key_index_replacement_is_one_statement() {
    let original = keyed();
    let mut draft = original.clone();
    draft.indexes[0].parts.push(part("note", None, false));
    let diff = nc_diff::diff_table(Some(&original), &draft, None);
    let s = MySqlDialect
        .render_changes(&diff, &opts(v5_7(), 5))
        .unwrap();
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!(
        s[0].sql,
        "ALTER TABLE `shop`.`orders` DROP INDEX `ix_total`, ADD INDEX `ix_total` (`total`, `note`), \
         ALGORITHM=INPLACE, LOCK=NONE"
    );
    assert_eq!((s[0].impact, s[0].data_loss), (Impact::InPlace, false));
}

#[test]
fn key_explanations_name_what_they_are_about() {
    for (name, change, has_rows) in every_key_change() {
        let s = one_keyed(change, has_rows, v8_0_36());
        let key = &s.explain_key;
        let wanted = if key.contains("index") {
            "index"
        } else if key.contains("foreign_key") {
            "foreign_key"
        } else if key.contains("check") {
            "check"
        } else if key.contains("primary_key") && !key.contains("drop") {
            "columns"
        } else {
            continue;
        };
        assert!(s.params.contains_key(wanted), "{name}: {s:?}");
    }
    let s = one_keyed(every_key_change().remove(7).1, None, v8_0_36());
    assert_eq!(
        (&s.params["from"][..], &s.params["index"][..]),
        ("ix_both", "ix_pair")
    );
}

/// Every key change, per version: what each turns into.
#[test]
fn render_key_snapshots_mysql_57_80_84() {
    for (name, server) in [("5_7", v5_7()), ("8_0", v8_0_36()), ("8_4", mysql(8, 4, 3))] {
        let text: String = every_key_change()
            .into_iter()
            .filter_map(|(_, change, has_rows)| {
                render_keyed(
                    vec![alter_with_rows(change, has_rows)],
                    server.clone(),
                    LockMode::Safe,
                )
                .ok()
            })
            .flatten()
            .map(|s| {
                let loss = if s.data_loss { " data_loss" } else { "" };
                let lock = if s.requires_lock {
                    " requires_lock"
                } else {
                    ""
                };
                let params: Vec<String> =
                    s.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!(
                    "-- {:?}{loss}{lock} {} [{}]\n{};\n",
                    s.impact,
                    s.explain_key,
                    params.join(" "),
                    s.sql
                )
            })
            .collect();
        insta::assert_snapshot!(format!("mysql_keys_{name}"), text);
    }
}
