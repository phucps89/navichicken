//! Postgres SQL rendering.
//!
//! Minimal version needed by Task 16 so that `PgConnection` implements
//! `SqlConnection`; Task 17 owns this file and completes it.

use nc_core::{SqlDialect, SqlFlavor, TableRef, Value};

#[derive(Debug, Default, Clone, Copy)]
pub struct PgDialect;

impl SqlDialect for PgDialect {
    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::Postgres
    }

    /// `"name"` with `"` doubled. Postgres identifiers cannot hold NUL, so it
    /// is replaced (U+FFFD) rather than passed through.
    fn quote_ident(&self, s: &str) -> String {
        format!("\"{}\"", s.replace('\0', "\u{FFFD}").replace('"', "\"\""))
    }

    /// Literal for `standard_conforming_strings = on` (the default since 9.1).
    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) if f.is_finite() => f.to_string(),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                format!("'\\x{hex}'::bytea")
            }
            other => quote_string(&other.to_display_string()),
        }
    }

    fn qualified(&self, t: &TableRef) -> String {
        match &t.schema {
            Some(schema) if !schema.is_empty() => {
                format!("{}.{}", self.quote_ident(schema), self.quote_ident(&t.name))
            }
            _ => self.quote_ident(&t.name),
        }
    }
}

fn quote_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_ident_doubles_quotes_and_neutralises_nul() {
        let d = PgDialect;
        assert_eq!(d.quote_ident("or\"der"), "\"or\"\"der\"");
        assert_eq!(d.quote_ident("a\0b"), "\"a\u{FFFD}b\"");
        assert_eq!(
            d.qualified(&TableRef {
                database: "shop".into(),
                schema: Some("public".into()),
                name: "order".into()
            }),
            "\"public\".\"order\""
        );
        assert_eq!(d.flavor(), SqlFlavor::Postgres);
    }

    #[test]
    fn render_literal_basics() {
        let d = PgDialect;
        assert_eq!(d.render_literal(&Value::Null), "NULL");
        assert_eq!(d.render_literal(&Value::Int(-3)), "-3");
        assert_eq!(
            d.render_literal(&Value::Bytes(vec![0xde, 0xad])),
            "'\\xdead'::bytea"
        );
        assert_eq!(
            d.render_literal(&Value::Text(r"it's \ ok".into())),
            r"'it''s \ ok'"
        );
    }
}
