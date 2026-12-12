//! MySQL SQL rendering.
//!
//! Minimal version needed by Task 14 so that `MySqlConnection` implements
//! `SqlConnection`; Task 15 owns this file and completes it (literal
//! rendering, `NO_BACKSLASH_ESCAPES` handling, tests).

use nc_core::{SqlDialect, SqlFlavor, TableRef, Value};

#[derive(Debug, Default, Clone, Copy)]
pub struct MySqlDialect;

impl SqlDialect for MySqlDialect {
    fn flavor(&self) -> SqlFlavor {
        SqlFlavor::MySql
    }

    fn quote_ident(&self, s: &str) -> String {
        format!("`{}`", s.replace('`', "``"))
    }

    /// Literal for the default `sql_mode` (backslash escapes enabled).
    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Value::Int(i) => i.to_string(),
            Value::UInt(u) => u.to_string(),
            Value::Float(f) if f.is_finite() => f.to_string(),
            Value::Bytes(b) => {
                let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
                format!("X'{hex}'")
            }
            other => quote_string(&other.to_display_string()),
        }
    }

    fn qualified(&self, t: &TableRef) -> String {
        if t.database.is_empty() {
            self.quote_ident(&t.name)
        } else {
            format!(
                "{}.{}",
                self.quote_ident(&t.database),
                self.quote_ident(&t.name)
            )
        }
    }
}

fn quote_string(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_ident_doubles_backticks() {
        assert_eq!(MySqlDialect.quote_ident("or`der"), "`or``der`");
        assert_eq!(
            MySqlDialect.qualified(&TableRef {
                database: "shop".into(),
                schema: None,
                name: "order".into()
            }),
            "`shop`.`order`"
        );
        assert_eq!(MySqlDialect.flavor(), SqlFlavor::MySql);
    }

    #[test]
    fn render_literal_basics() {
        let d = MySqlDialect;
        assert_eq!(d.render_literal(&Value::Null), "NULL");
        assert_eq!(d.render_literal(&Value::Int(-3)), "-3");
        assert_eq!(d.render_literal(&Value::Bytes(vec![0xde, 0xad])), "X'DEAD'");
        assert_eq!(
            d.render_literal(&Value::Text(r"it's \ ok".into())),
            r"'it''s \\ ok'"
        );
    }
}
