use crate::ddl::expr::{fits, may_be_volatile, mentions};
use crate::ddl::types::{PgType, collatable, is_builtin, keeps_values, relabels};
use crate::model::normalize_pg_type;

#[test]
fn expressions_stay_inside_their_parentheses() {
    for ok in [
        "now()",
        "'a''b'",
        "E'it\\'s'",
        "$$x) ; --$$",
        "$tag$a$b$tag$",
        "(\"a\"\"b\" > 0)",
        "'{1,2}'::integer[]",
        "lower((e)::text)",
    ] {
        assert!(fits(ok), "{ok}");
    }
    for bad in [
        "1)",
        "(1",
        "1; select 2",
        "1 -- x",
        "1 /* x */",
        "'x",
        "\"x",
        "$$x",
        "E'x\\'",
    ] {
        assert!(!fits(bad), "{bad}");
    }
    assert!(mentions("(length((cv)::text) < 9)", &["cv"], "t"));
    assert!(!mentions("(length((cv)::text) < 9)", &["v"], "t"));
    assert!(mentions("(\"Tên\" > 0)", &["Tên"], "t"));
    assert!(!mentions("(\"Tên\" > 0)", &["tên"], "t"));
    assert!(mentions("(QTY > 0)", &["qty"], "t"));
    assert!(!mentions("('qty' <> x)", &["qty"], "t"));
    assert!(mentions("f(t.*)", &["qty"], "t"));
    for stable in [
        "now()",
        "CURRENT_TIMESTAMP",
        "'x'::character varying(10)",
        "lower('A')",
        "pg_catalog.now()",
        "('now'::text)::date",
        "42",
    ] {
        assert!(!may_be_volatile(stable), "{stable}");
    }
    for volatile in [
        "random()",
        "gen_random_uuid()",
        "nextval('s'::regclass)",
        "clock_timestamp()",
        "public.now()",
        "my_func(1)",
    ] {
        assert!(may_be_volatile(volatile), "{volatile}");
    }
}

#[test]
fn type_changes_by_kind() {
    let p = |t: &str| PgType::parse(&normalize_pg_type(t));
    for (from, to) in [
        ("varchar(10)", "varchar(20)"),
        ("varchar(10)", "varchar"),
        ("varchar(10)", "text"),
        ("text", "varchar"),
        ("numeric(10,2)", "numeric(12,2)"),
        ("numeric(10,2)", "numeric"),
        ("timestamp(3)", "timestamp"),
        ("timestamptz(2)", "timestamptz(5)"),
        ("time(2)", "time(5)"),
        ("varbit(4)", "varbit(8)"),
    ] {
        assert!(relabels(&p(from), &p(to)), "{from} -> {to}");
        assert!(keeps_values(&p(from), &p(to)), "{from} -> {to}");
    }
    for (from, to) in [
        ("varchar(10)", "varchar(5)"),
        ("text", "varchar(10)"),
        ("numeric(10,2)", "numeric(10,3)"),
        ("timestamp(3)", "timestamp(0)"),
        ("integer", "bigint"),
        ("char(5)", "text"),
        ("varchar(10)[]", "varchar(20)[]"),
    ] {
        assert!(!relabels(&p(from), &p(to)), "{from} -> {to}");
    }
    for (from, to, kept) in [
        ("integer", "bigint", true),
        ("bigint", "integer", false),
        ("integer", "numeric", true),
        ("numeric(10,2)", "numeric(12,4)", true),
        ("numeric(10,2)", "numeric(10,3)", false),
        ("real", "double precision", true),
        ("date", "timestamp", true),
        ("integer", "text", true),
        ("char(5)", "text", false),
        ("text", "integer", false),
        ("timestamp", "date", false),
    ] {
        assert_eq!(keeps_values(&p(from), &p(to)), kept, "{from} -> {to}");
    }
    assert!(collatable("character varying(10)") && collatable("mood") && !collatable("integer"));
    assert!(
        is_builtin("int4") && is_builtin("interval day to second") && !is_builtin("public.mood")
    );
}
