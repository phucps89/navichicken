use super::*;

fn issue_attributes(table: &Table, changes: Vec<TableChange>) -> Vec<(String, String)> {
    design_issues(&diff_of(table, changes))
        .into_iter()
        .map(|i| {
            let detail = i
                .params
                .get("attribute")
                .or(i.params.get("data_type"))
                .or(i.params.get("name"));
            (i.code, detail.cloned().unwrap_or_default())
        })
        .collect()
}

fn found(code: &str, detail: &str) -> (String, String) {
    (code.to_owned(), detail.to_owned())
}

#[test]
fn design_issues_refuse_what_would_be_lost() {
    let b = base();
    let unsupported = codes::DDL_UNSUPPORTED_ATTRIBUTE;
    // Types.
    for bad in [
        "serial",
        "bigserial",
        "integer primary key",
        "int; drop table t",
        "varchar(10) not null",
        "numeric(a)",
    ] {
        assert_eq!(
            issue_attributes(&b, vec![add_column(col("x", bad))]),
            [found(codes::DDL_INVALID_TYPE, bad)],
            "{bad}"
        );
    }
    for good in [
        "integer",
        "varchar(10)",
        "numeric(10,2)[]",
        "timestamp(3) with time zone",
        "interval day to second(2)",
        "public.mood",
        "\"Mood\"",
        "double precision",
    ] {
        let found = issue_attributes(&empty(), vec![add_column(col("x", good))]);
        assert_eq!(found, [], "{good}");
    }
    // Reordering.
    let moved = TableChange::AddColumn {
        column: col("x", "integer"),
        position: ColumnPosition::First,
    };
    assert_eq!(
        issue_attributes(&b, vec![moved]),
        [found(codes::DDL_REORDER_UNSUPPORTED, "")]
    );
    let after = |c: &str| ColumnPosition::After { column: c.into() };
    let inside = TableChange::AddColumn {
        column: col("x", "integer"),
        position: after("id"),
    };
    assert_eq!(
        issue_attributes(&b, vec![inside]),
        [found(codes::DDL_REORDER_UNSUPPORTED, "")]
    );
    let appended = vec![
        TableChange::AddColumn {
            column: col("x", "integer"),
            position: after("a"),
        },
        TableChange::AddColumn {
            column: col("y", "integer"),
            position: ColumnPosition::Last,
        },
    ];
    assert_eq!(issue_attributes(&b, appended), []);
    // A column the type change would reset.
    let mut stored = b.clone();
    stored.columns[5].unsupported = vec!["storage".into()];
    assert_eq!(
        issue_attributes(
            &stored,
            vec![alter_column(&stored, "a", |c| c.data_type = "bigint".into())]
        ),
        [found(unsupported, "storage")]
    );
    assert_eq!(
        issue_attributes(
            &stored,
            vec![alter_column(&stored, "a", |c| c.nullable = false)]
        ),
        []
    );
    // Table entries.
    let mut child = b.clone();
    child.unsupported = vec!["inheritance".into()];
    assert_eq!(
        issue_attributes(&child, vec![add_column(col("x", "integer"))]),
        [found(unsupported, "inheritance")]
    );
    let mut excluded = b.clone();
    excluded.unsupported = vec!["exclusion".into()];
    assert_eq!(
        issue_attributes(
            &excluded,
            vec![TableChange::DropColumn {
                column: column(&b, "a")
            }]
        ),
        [found(unsupported, "exclusion")]
    );
    assert_eq!(
        issue_attributes(&excluded, vec![add_column(col("x", "integer"))]),
        []
    );
    let retyped = alter_column(&b, "a", |c| c.data_type = "bigint".into());
    assert_eq!(issue_attributes(&excluded, vec![retyped.clone()]), []);
    let mut invalid = b.clone();
    invalid.unsupported = vec!["invalid_index".into()];
    assert_eq!(
        issue_attributes(&invalid, vec![retyped]),
        [found(unsupported, "invalid_index")]
    );
    let mut not_valid = b.clone();
    not_valid.unsupported = vec!["not_valid".into()];
    let readded = vec![
        TableChange::DropCheck {
            check: check("t_cv_check", "x"),
        },
        TableChange::AddCheck {
            check: check("t_cv_check", "(cv <> '')"),
        },
    ];
    assert_eq!(
        issue_attributes(&not_valid, readded),
        [found(unsupported, "not_valid")]
    );
    // Column attributes.
    let generated = alter_column(&b, "a", |c| {
        c.generated = Some(GeneratedColumn {
            expression: "(id * 2)".into(),
            stored: true,
        })
    });
    assert_eq!(
        issue_attributes(&b, vec![generated]),
        [found(unsupported, "generated")]
    );
    let identity = alter_column(&b, "id", |c| c.identity = Some(IdentityKind::Always));
    assert_eq!(
        issue_attributes(&b, vec![identity]),
        [found(unsupported, "identity")]
    );
    let nullable_identity = Column {
        identity: Some(IdentityKind::Always),
        ..col("x", "bigint")
    };
    assert_eq!(
        issue_attributes(&b, vec![add_column(nullable_identity)]),
        [found(unsupported, "nullability")]
    );
    for escape in [
        "1) NOT NULL, ADD COLUMN y int DEFAULT (1",
        "1 -- )",
        "1; DROP TABLE t",
        "'unclosed",
    ] {
        let c = Column {
            default: expression(escape),
            ..col("x", "integer")
        };
        assert_eq!(
            issue_attributes(&b, vec![add_column(c)]),
            [found(unsupported, "default")],
            "{escape}"
        );
    }
    // Keys.
    assert_eq!(
        issue_attributes(&b, vec![TableChange::AddPrimaryKey { key: pk(&["v"]) }]),
        [found(unsupported, "primary_key_nullable")]
    );
    assert_eq!(
        issue_attributes(&b, vec![TableChange::AddPrimaryKey { key: pk(&["id"]) }]),
        []
    );
    let prefixed = Index {
        parts: vec![IndexPart {
            length: Some(4),
            ..part("v", false)
        }],
        ..index("ix", &[])
    };
    assert_eq!(
        issue_attributes(&b, vec![TableChange::AddIndex { index: prefixed }]),
        [found(unsupported, "prefix_length")]
    );
    let descending = Index {
        parts: vec![part("v", true)],
        ..unique_constraint("ux", &[])
    };
    assert_eq!(
        issue_attributes(&b, vec![TableChange::AddIndex { index: descending }]),
        [found(unsupported, "unique_constraint")]
    );
    let odd = Index {
        method: Some("ivfflat".into()),
        ..index("ix", &["v"])
    };
    assert_eq!(
        issue_attributes(&b, vec![TableChange::AddIndex { index: odd }]),
        [found(unsupported, "index_type")]
    );
    // A dropped column a check or an index expression names.
    assert_eq!(
        issue_attributes(
            &b,
            vec![TableChange::DropColumn {
                column: column(&b, "cv")
            }]
        ),
        [found(codes::DDL_UNKNOWN_COLUMN, "t_cv_check")]
    );
    assert_eq!(
        issue_attributes(
            &b,
            vec![TableChange::DropColumn {
                column: column(&b, "e")
            }]
        ),
        [found(codes::DDL_UNKNOWN_COLUMN, "t_lower_e")]
    );
    // Names Postgres would truncate.
    let long = "x".repeat(64);
    assert_eq!(
        issue_attributes(&b, vec![add_column(col(&long, "integer"))]),
        [found(unsupported, "name_length")]
    );
    // MySQL options.
    let engine = TableChange::SetOption {
        option: TableOption::Engine {
            engine: "InnoDB".into(),
        },
    };
    assert_eq!(
        issue_attributes(&b, vec![engine]),
        [found(codes::DDL_READ_ONLY_ELEMENT, "engine")]
    );
    // Refused at render time too.
    let e = render(&diff_of(&b, vec![add_column(col("x", "serial"))])).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.params["count"].as_str()),
        (codes::DDL_VALIDATION_FAILED, "1")
    );
}

/// An index with `INCLUDE` columns may name any column (the model does not
/// list them): the server drops it with a dropped column it includes.
#[test]
fn a_dropped_column_an_index_includes_is_refused() {
    let mut b = base();
    b.indexes.push(Index {
        unsupported: vec!["include".into()],
        ..index("t_id_inc", &["id"])
    });
    let unsupported = codes::DDL_UNSUPPORTED_ATTRIBUTE;
    let drop = |name: &str| TableChange::DropColumn {
        column: column(&b, name),
    };
    assert_eq!(
        issue_attributes(&b, vec![drop("n")]),
        [found(unsupported, "include")]
    );
    // Keyed, or named by a check or an index expression: the same rule.
    assert_eq!(
        issue_attributes(&b, vec![drop("id")]),
        [found(codes::DDL_UNKNOWN_COLUMN, "t_id_inc")]
    );
    let mut keyed = base();
    keyed.foreign_keys.push(fk("t_a_fk", "a", "r", "id"));
    assert_eq!(
        issue_attributes(&keyed, vec![drop("a")]),
        [found(codes::DDL_UNKNOWN_COLUMN, "t_a_fk")]
    );
}

/// A table with an invalid index refuses what builds its indexes again,
/// which makes that index valid (probed), and nothing else.
#[test]
fn an_invalid_index_refuses_what_rebuilds_indexes() {
    let mut b = base();
    b.unsupported = vec!["invalid_index".into()];
    let refused = |changes: Vec<TableChange>| {
        issue_attributes(&b, changes) == [found(codes::DDL_UNSUPPORTED_ATTRIBUTE, "invalid_index")]
    };
    let volatile = Column {
        default: expression("random()"),
        ..col("x", "double precision")
    };
    assert!(refused(vec![add_column(volatile)]));
    assert!(refused(vec![
        alter_column(&b, "a", |c| c.data_type = "bigint".into())
    ]));
    // Keeps the values, but `v` is indexed.
    assert!(refused(vec![alter_column(&b, "v", |c| {
        c.data_type = "character varying(20)".into()
    })]));
    assert!(refused(vec![TableChange::SetOption {
        option: TableOption::Tablespace {
            tablespace: "fast".into(),
        },
    }]));
    let kept = [
        add_column(Column {
            default: literal("0"),
            ..col("x", "integer")
        }),
        alter_column(&b, "n", |c| c.data_type = "numeric(12,2)".into()),
        alter_column(&b, "a", |c| c.nullable = false),
        TableChange::AddPrimaryKey { key: pk(&["id"]) },
        TableChange::AddCheck {
            check: check("ck", "(a > 0)"),
        },
    ];
    for change in kept {
        assert_eq!(issue_attributes(&b, vec![change.clone()]), [], "{change:?}");
    }
}

/// No rewrite, retype or `SET NOT NULL` validates a `NOT VALID` constraint
/// (probed); only re-adding one by its name would.
#[test]
fn a_not_valid_constraint_refuses_only_its_replacement() {
    let mut b = base();
    b.unsupported = vec!["not_valid".into()];
    let volatile = Column {
        default: expression("random()"),
        ..col("x", "double precision")
    };
    for change in [
        add_column(volatile),
        alter_column(&b, "a", |c| c.data_type = "bigint".into()),
        alter_column(&b, "a", |c| c.nullable = false),
    ] {
        assert_eq!(issue_attributes(&b, vec![change.clone()]), [], "{change:?}");
    }
    let readded = vec![
        TableChange::DropForeignKey {
            fk: fk("t_fk", "a", "r", "id"),
        },
        TableChange::AddForeignKey {
            fk: fk("t_fk", "a", "r", "id"),
        },
    ];
    assert_eq!(
        issue_attributes(&b, readded),
        [found(codes::DDL_UNSUPPORTED_ATTRIBUTE, "not_valid")]
    );
}

/// Constraint names are unique per table across kinds: a clash would fail
/// with 42710, and a cleanup after it must not drop the other one.
#[test]
fn a_name_another_constraint_or_index_has_is_refused() {
    let mut b = base();
    b.primary_key = Some(pk(&["id"]));
    let duplicate = |name: &str| found(codes::DDL_DUPLICATE_NAME, name);
    // Constraints share one namespace, indexes (also behind a primary key
    // or unique constraint) another; a plain index and a check may share a
    // name (probed).
    let refused = [
        (
            TableChange::AddForeignKey {
                fk: fk("t_cv_check", "a", "r", "id"),
            },
            "t_cv_check",
        ),
        (
            TableChange::AddCheck {
                check: check("t_pkey", "(a > 0)"),
            },
            "t_pkey",
        ),
        (
            TableChange::AddIndex {
                index: index("t_pkey", &["a"]),
            },
            "t_pkey",
        ),
        (
            TableChange::AddIndex {
                index: unique_constraint("t_cv_check", &["a"]),
            },
            "t_cv_check",
        ),
        (
            TableChange::AddIndex {
                index: index("t_v", &["a"]),
            },
            "t_v",
        ),
    ];
    for (change, name) in refused {
        assert_eq!(
            issue_attributes(&b, vec![change]),
            [duplicate(name)],
            "{name}"
        );
    }
    let accepted = [
        TableChange::AddCheck {
            check: check("t_v", "(a > 0)"),
        },
        TableChange::AddIndex {
            index: index("t_cv_check", &["a"]),
        },
        TableChange::RenameIndex {
            from: "t_v".into(),
            index: index("t_cv_check", &["v"]),
        },
    ];
    for change in accepted {
        assert_eq!(issue_attributes(&b, vec![change.clone()]), [], "{change:?}");
    }
    // A name the diff frees first, and a primary key replaced under its own.
    let freed = vec![
        TableChange::DropIndex {
            index: index("t_v", &["v"]),
        },
        TableChange::AddCheck {
            check: check("t_v", "(a > 0)"),
        },
    ];
    assert_eq!(issue_attributes(&b, freed), []);
    let replaced = TableChange::ReplacePrimaryKey {
        from: pk(&["id"]),
        to: pk(&["id", "a"]),
    };
    let mut keyed = b.clone();
    keyed.columns[5].nullable = false;
    assert_eq!(issue_attributes(&keyed, vec![replaced]), []);
    // Within a new table.
    let created = Table {
        indexes: vec![index("dup", &["a"]), unique_constraint("dup2", &["v"])],
        checks: vec![check("dup", "(a > 0)"), check("dup2", "(v <> '')")],
        has_rows: None,
        ..base()
    };
    let diff = SchemaDiff {
        changes: vec![SchemaChange::CreateTable { table: created }],
        tables: vec![],
    };
    let codes: Vec<String> = design_issues(&diff).into_iter().map(|i| i.code).collect();
    assert_eq!(codes, [codes::DDL_DUPLICATE_NAME]);
}

/// A partition's own checks and indexes are not in the model
/// (`partition_objects`): a dropped column could take them along, a type
/// change checks or rebuilds them, and with an invalid one among them a type
/// change would make it valid.
#[test]
fn partition_objects_guard_drops_and_retypes() {
    let mut p = partitioned();
    p.unsupported = vec!["partition_objects".into()];
    p.columns.push(col("w", "character varying(10)"));
    let drop = TableChange::DropColumn {
        column: column(&p, "w"),
    };
    assert_eq!(
        issue_attributes(&p, vec![drop]),
        [found(codes::DDL_UNSUPPORTED_ATTRIBUTE, "partition_objects")]
    );
    // No index of the parent uses `w`, yet the retype is Locking.
    let retype = alter_column(&p, "w", |c| c.data_type = "character varying(20)".into());
    assert_eq!(
        rendered(&p, vec![retype.clone()])[0].impact,
        Impact::Locking
    );
    p.unsupported.push("invalid_index".into());
    assert_eq!(
        issue_attributes(&p, vec![retype]),
        [found(codes::DDL_UNSUPPORTED_ATTRIBUTE, "invalid_index")]
    );
    // Without the entry, the same retype keeps the rows.
    let mut plain = partitioned();
    plain.columns.push(col("w", "character varying(10)"));
    let retype = alter_column(&plain, "w", |c| {
        c.data_type = "character varying(20)".into()
    });
    assert_eq!(rendered(&plain, vec![retype])[0].impact, Impact::Instant);
}

/// `serial` on a column of the same integer type renders nothing, so it is
/// refused rather than shown as applied.
#[test]
fn serial_on_an_existing_column_is_refused() {
    let b = base();
    let change = alter_column(&b, "a", |c| c.data_type = "serial".into());
    assert_eq!(
        issue_attributes(&b, vec![change]),
        [found(codes::DDL_INVALID_TYPE, "serial")]
    );
}
