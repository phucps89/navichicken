//! Minimal dialect used by unit tests until the real drivers exist.

use crate::driver::SqlDialect;
use crate::schema::TableRef;
use crate::sql::SqlFlavor;
use crate::value::Value;

pub(crate) struct TestDialect(pub SqlFlavor);

impl SqlDialect for TestDialect {
    fn flavor(&self) -> SqlFlavor {
        self.0
    }

    fn quote_ident(&self, s: &str) -> String {
        let q = match self.0 {
            SqlFlavor::MySql => '`',
            SqlFlavor::Postgres => '"',
        };
        let doubled = format!("{q}{q}");
        format!("{q}{}{q}", s.replace(q, &doubled))
    }

    fn render_literal(&self, v: &Value) -> String {
        match v {
            Value::Null => "NULL".into(),
            Value::Bool(b) => b.to_string().to_uppercase(),
            Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Decimal(_) => {
                v.to_display_string()
            }
            other => {
                let s = other.to_display_string();
                let s = match self.0 {
                    SqlFlavor::MySql => s.replace('\\', "\\\\").replace('\'', "\\'"),
                    SqlFlavor::Postgres => s.replace('\'', "''"),
                };
                format!("'{s}'")
            }
        }
    }

    fn qualified(&self, t: &TableRef) -> String {
        match (&self.0, &t.schema) {
            (SqlFlavor::Postgres, Some(s)) => {
                format!("{}.{}", self.quote_ident(s), self.quote_ident(&t.name))
            }
            (SqlFlavor::Postgres, None) => self.quote_ident(&t.name),
            (SqlFlavor::MySql, _) => format!(
                "{}.{}",
                self.quote_ident(&t.database),
                self.quote_ident(&t.name)
            ),
        }
    }
}
