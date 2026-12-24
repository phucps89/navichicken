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
