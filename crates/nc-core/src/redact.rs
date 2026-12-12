//! Keeps passwords out of logs and query history.

use regex::Regex;
use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::LazyLock;

/// A single- or double-quoted string, honouring `\x` and doubled-quote escapes.
const QUOTED: &str = r#"(?:'(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.|"")*")"#;

/// `(pattern, replacement)` pairs, all case-insensitive and compiled once.
static RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let rules: [(String, &str); 6] = [
        // MySQL: IDENTIFIED [WITH plugin] BY 'x'
        (
            format!(r"(?i)(\bIDENTIFIED\s+(?:WITH\s+\w+\s+)?BY\s+){QUOTED}"),
            "${1}'***'",
        ),
        // PASSWORD 'x', PASSWORD = 'x', PASSWORD('x')
        (
            format!(r"(?i)(\bPASSWORD\s*(?:=\s*|\(\s*)?){QUOTED}"),
            "${1}'***'",
        ),
        // Redis AUTH [user] pass: only at the start of a line, so `SELECT auth FROM t`
        // is left alone. Everything after AUTH on that line is credentials.
        (r"(?im)^(\s*AUTH\s+)[^\r\n]+".to_owned(), "${1}'***'"),
        (
            format!(r"(?i)(\bCONFIG\s+SET\s+(?:requirepass|masterauth)\s+)(?:{QUOTED}|\S+)"),
            "${1}'***'",
        ),
        // scheme://user:pass@host. The password runs to the LAST `@` of the token, so
        // unencoded `@` and `/` inside it cannot leak. Conservative: a `host:port/..?x=a@b`
        // URL with a later `@` is over-redacted.
        (
            r"(?i)(\b[a-z][a-z0-9+.\-]*://[^\s:/@]*:)\S*@".to_owned(),
            "${1}***@",
        ),
        // ?password=... style URI parameters
        (
            r"(?i)([?&;](?:password|passwd|pwd)=)[^&;\s]*".to_owned(),
            "${1}***",
        ),
    ];
    rules
        .into_iter()
        .map(|(p, r)| (Regex::new(&p).expect("static redaction pattern"), r))
        .collect()
});

fn apply<'a>(rules: &[(Regex, &'static str)], text: &'a str) -> Cow<'a, str> {
    let mut cur = Cow::Borrowed(text);
    for (re, rep) in rules {
        let replaced = match re.replace_all(&cur, *rep) {
            Cow::Owned(s) => Some(s),
            Cow::Borrowed(_) => None,
        };
        if let Some(s) = replaced {
            cur = Cow::Owned(s);
        }
    }
    cur
}

/// Replaces secrets in `sql` with `'***'`. Returns the input untouched
/// (`Cow::Borrowed`) when nothing matched.
pub fn redact_sql(sql: &str) -> Cow<'_, str> {
    apply(&RULES, sql)
}

/// Masks the password of a connection URI (`scheme://user:pass@host`, `?password=`).
pub fn redact_uri(uri: &str) -> String {
    apply(&RULES[4..], uri).into_owned()
}

/// Wraps a log writer and redacts every complete line before it is written.
/// A partial line is held back until its newline arrives, on `flush`, or on drop.
pub struct RedactingWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            pending: Vec::new(),
        }
    }

    fn emit(&mut self, bytes: &[u8]) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        self.inner.write_all(redact_sql(&text).as_bytes())
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        if let Some(last_nl) = self.pending.iter().rposition(|&b| b == b'\n') {
            let rest = self.pending.split_off(last_nl + 1);
            let complete = std::mem::replace(&mut self.pending, rest);
            self.emit(&complete)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let partial = std::mem::take(&mut self.pending);
            self.emit(&partial)?;
        }
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_create_user() {
        let out = redact_sql("CREATE USER 'a'@'%' IDENTIFIED BY 's3cr3t'");
        assert!(!out.contains("s3cr3t"));
        assert_eq!(out, "CREATE USER 'a'@'%' IDENTIFIED BY '***'");
        let out =
            redact_sql("create user x identified with mysql_native_password by \"p'w\"; select 1");
        assert!(!out.contains("p'w"));
        assert!(out.ends_with("; select 1"));
        let out = redact_sql("ALTER USER x IDENTIFIED BY 'it''s \\' tricky'");
        assert_eq!(out, "ALTER USER x IDENTIFIED BY '***'");
    }

    #[test]
    fn redact_pg_password() {
        assert_eq!(
            redact_sql("ALTER ROLE bob WITH LOGIN PASSWORD 'hunter2'"),
            "ALTER ROLE bob WITH LOGIN PASSWORD '***'"
        );
        assert_eq!(
            redact_sql("create role r password = 'hunter2'"),
            "create role r password = '***'"
        );
        assert_eq!(
            redact_sql("SET PASSWORD FOR 'a'@'%' = PASSWORD('hunter2')"),
            "SET PASSWORD FOR 'a'@'%' = PASSWORD('***')"
        );
        assert_eq!(
            redact_sql("CREATE ROLE r ENCRYPTED PASSWORD 'hunter2' NOSUPERUSER"),
            "CREATE ROLE r ENCRYPTED PASSWORD '***' NOSUPERUSER"
        );
    }

    #[test]
    fn redact_redis_auth() {
        assert_eq!(redact_sql("AUTH hunter2"), "AUTH '***'");
        assert_eq!(redact_sql("auth admin hunter2"), "auth '***'");
        assert_eq!(
            redact_sql("PING\nAUTH hunter2\nPING"),
            "PING\nAUTH '***'\nPING"
        );
        assert_eq!(
            redact_sql("CONFIG SET requirepass hunter2"),
            "CONFIG SET requirepass '***'"
        );
        assert_eq!(
            redact_sql("config set requirepass \"hunter2\""),
            "config set requirepass '***'"
        );
    }

    #[test]
    fn redact_uri_userinfo() {
        assert_eq!(
            redact_sql("connecting to mysql://root:hunter2@db.local:3306/app ok"),
            "connecting to mysql://root:***@db.local:3306/app ok"
        );
        assert_eq!(
            redact_uri("postgres://bob:p%40ss@host/db?sslmode=require"),
            "postgres://bob:***@host/db?sslmode=require"
        );
        assert_eq!(
            redact_uri("postgres://host/db?user=a&password=hunter2&x=1"),
            "postgres://host/db?user=a&password=***&x=1"
        );
        assert_eq!(
            redact_uri("postgres://bob@host:5432/db"),
            "postgres://bob@host:5432/db"
        );
        assert_eq!(redact_uri("not a uri"), "not a uri");
    }

    #[test]
    fn redact_uri_password_with_at_sign() {
        let out = redact_uri("postgres://bob:p@ss@host/db");
        assert_eq!(out, "postgres://bob:***@host/db");
        assert_eq!(
            redact_sql("dial postgres://bob:p@ss@host/db failed"),
            "dial postgres://bob:***@host/db failed"
        );
    }

    #[test]
    fn redact_uri_password_with_slash() {
        let out = redact_uri("mysql://bob:p/ss@host/db");
        assert_eq!(out, "mysql://bob:***@host/db");
        assert!(!out.contains("ss"));
    }

    #[test]
    fn redact_leaves_normal_sql_untouched() {
        for sql in [
            "SELECT * FROM users WHERE id = 1",
            "SELECT auth FROM t",
            "UPDATE t SET note = 'password policy'",
            "SELECT 'http://example.com/a:b'",
        ] {
            assert!(
                matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql),
                "{sql}"
            );
        }
    }

    #[test]
    fn redacting_writer_redacts_per_line_and_buffers_partial() {
        let mut w = RedactingWriter::new(Vec::new());
        assert_eq!(w.write(b"login IDENTIFIED BY 'sec").unwrap(), 24);
        assert!(w.inner.is_empty());
        w.write_all(b"ret' done\nsecond ").unwrap();
        assert_eq!(w.inner, b"login IDENTIFIED BY '***' done\n");
        w.write_all(b"line PASSWORD 'x'").unwrap();
        w.flush().unwrap();
        let text = String::from_utf8(w.inner.clone()).unwrap();
        assert_eq!(
            text,
            "login IDENTIFIED BY '***' done\nsecond line PASSWORD '***'"
        );
        assert!(!text.contains("secret"));
    }

    #[test]
    fn redacting_writer_flushes_partial_on_drop_and_handles_invalid_utf8() {
        let mut sink = Vec::new();
        {
            let mut w = RedactingWriter::new(&mut sink);
            w.write_all(b"a \xff b\nPASSWORD 'p'").unwrap();
        }
        assert_eq!(
            String::from_utf8_lossy(&sink),
            "a \u{fffd} b\nPASSWORD '***'"
        );
    }
}
