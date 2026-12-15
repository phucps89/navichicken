//! Keeps passwords out of logs and query history.

use crate::kv::parse_command_line;
use regex::Regex;
use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::LazyLock;

/// A single- or double-quoted string, honouring `\x` and doubled-quote escapes.
const QUOTED: &str = r#"(?:'(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.|"")*")"#;

/// A PostgreSQL string-literal prefix: `E'…'` (escape string) or `U&'…'` (Unicode escapes).
const PG_PREFIX: &str = r"(?:[Ee]|[Uu]&)?";

/// One part of a MySQL account name: quoted, backticked or bare.
const ACCOUNT_PART: &str =
    r#"(?:'(?:[^'\\]|\\.|'')*'|"(?:[^"\\]|\\.|"")*"|`(?:[^`]|``)*`|[^\s=@'"`;]+)"#;

/// Redis `CONFIG SET` parameters whose value is a password or passphrase.
const CONFIG_SECRET_PARAMS: &str =
    "(?:requirepass|masterauth|primaryauth|tls-key-file-pass|tls-client-key-file-pass)";

/// A character that is not whitespace to redis-cli ([`parse_command_line`]
/// splits on C `isspace` only): a non-breaking or other Unicode space is part
/// of an argument.
const CLI_NON_SPACE: &str = r"[^ \t\n\x0B\x0C\r]";

/// Whitespace to redis-cli: [`CLI_NON_SPACE`]'s complement.
fn is_cli_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}

/// The length of the redis-cli whitespace `text` starts with.
fn cli_space_len(text: &str) -> usize {
    text.len() - text.trim_start_matches(is_cli_space).len()
}

/// Rules for SQL text and log lines, all case-insensitive and compiled once. They run
/// in order, so a later rule may rely on an earlier one having masked a literal.
static SQL_RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let rules: [(String, &str); 6] = [
        // MySQL: IDENTIFIED [WITH plugin] BY 'x'
        (
            format!(r"(?i)(\bIDENTIFIED\s+(?:WITH\s+\w+\s+)?BY\s+){QUOTED}"),
            "${1}'***'",
        ),
        // MySQL 8: SET PASSWORD FOR 'u'@'h' = 'x'
        (
            format!(
                r"(?i)(\bSET\s+PASSWORD\s+FOR\s+{ACCOUNT_PART}(?:\s*@\s*{ACCOUNT_PART})?\s*=\s*){QUOTED}"
            ),
            "${1}'***'",
        ),
        // PASSWORD 'x', PASSWORD = 'x', PASSWORD('x'), PG PASSWORD E'x' / U&'x'
        (
            format!(r"(?i)(\bPASSWORD\s*(?:=\s*|\(\s*)?){PG_PREFIX}{QUOTED}"),
            "${1}'***'",
        ),
        // MySQL 8: `… = '***' REPLACE 'old'` / `IDENTIFIED BY '***' REPLACE 'old'`. Runs
        // after the rules above, so it only fires on the current-password clause of a
        // statement whose new password was already masked.
        (
            format!(r"(?i)('\*\*\*'\)?\s+REPLACE\s+){QUOTED}"),
            "${1}'***'",
        ),
        // Redis AUTH [user] pass: only at the start of a line, so `SELECT auth FROM t`
        // is left alone. Everything after AUTH on that line is credentials.
        (r"(?im)^(\s*AUTH\s+)[^\r\n]+".to_owned(), "${1}'***'"),
        // Phase 1 single-pair form, kept for its `\s+` (which may span a line
        // break); multi-pair lines are handled by `redact_redis_commands`. The
        // value runs to the next ASCII space, as the console reads it.
        (
            format!(
                r"(?i)(\bCONFIG\s+SET\s+{CONFIG_SECRET_PARAMS}\s+)(?:{QUOTED}|{CLI_NON_SPACE}+)"
            ),
            "${1}'***'",
        ),
    ];
    compile(rules)
});

/// Rules for connection URIs; also applied to SQL text and log lines.
static URI_RULES: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    let rules: [(String, &str); 2] = [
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
    compile(rules)
});

/// The opening tag of a PG dollar-quoted password: `PASSWORD $$…$$` / `PASSWORD $tag$…$tag$`.
static PG_DOLLAR_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bPASSWORD(?:\s*=\s*|\s+)(\$(?:[A-Za-z_][A-Za-z0-9_]*)?\$)")
        .expect("static redaction pattern")
});

/// One console argument: bare, or `"…"` / `'…'` quoted (an unterminated quote
/// runs to the end of the text walked), or any run of these. Arguments are
/// separated by ASCII whitespace only, as [`parse_command_line`] splits them.
static REDIS_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:"(?:[^"\\]|\\.?)*"?|'(?:[^'\\]|\\.?)*'?|[^ \t\n\x0B\x0C\r"']+)+"#)
        .expect("static redaction pattern")
});

#[derive(Clone, Copy)]
enum RedisCredentialCommand {
    AclSetUser,
    Migrate,
    Hello,
    ConfigSet,
    /// Everything after the command is credentials: `AUTH`, and an `ACL` /
    /// `CONFIG` whose subcommand cannot be parsed (fail closed).
    Auth,
}

/// [`CONFIG_SECRET_PARAMS`] as a list, for the token walk.
const CONFIG_SECRET_PARAM_NAMES: [&str; 5] = [
    "requirepass",
    "masterauth",
    "primaryauth",
    "tls-key-file-pass",
    "tls-client-key-file-pass",
];

/// A console argument as redis-cli reads it ([`parse_command_line`]: quotes
/// removed, escapes decoded), lossily as text since only keywords and the
/// first character are compared. `None` when redis-cli could not parse it
/// either: a quote left open, or a closing quote followed by more text.
fn decode_token(token: &str) -> Option<String> {
    // A token has no bare whitespace, so it is at most one argument.
    match parse_command_line(token).ok()?.as_slice() {
        [arg] => Some(String::from_utf8_lossy(arg).into_owned()),
        _ => None,
    }
}

/// Masks the credentials in the arguments of one command, keeping the text
/// between tokens as it is. Keywords are compared as redis-cli decodes them
/// (quotes and escapes resolved), in any case.
/// - `ACL SETUSER`: rules `>pass` / `<pass` / `#hash` / `!hash` become `>***` ….
/// - `MIGRATE`: the token after each `AUTH` and the two after each `AUTH2`
///   become `'***'`.
/// - `HELLO`: everything after the first `AUTH` becomes `'***'`.
/// - `CONFIG SET`: every token that follows a [`CONFIG_SECRET_PARAM_NAMES`]
///   token becomes `'***'`, whatever its position (a value spelled like a
///   parameter name over-masks rather than shifting the pairs).
///
/// Fails closed: when a token cannot be parsed (an open quote), everything
/// after the command becomes `'***'`.
fn mask_redis_args(command: RedisCredentialCommand, args: &str) -> String {
    let gap = cli_space_len(args);
    if let RedisCredentialCommand::Auth = command {
        return if gap < args.len() {
            format!("{}'***'", &args[..gap])
        } else {
            args.to_owned()
        };
    }
    let parsed: Option<Vec<_>> = REDIS_TOKEN
        .find_iter(args)
        .map(|m| decode_token(m.as_str()).map(|text| (m, text)))
        .collect();
    let Some(tokens) = parsed else {
        return format!("{}'***'", &args[..gap]);
    };
    let mut out = String::with_capacity(args.len());
    let mut pos = 0;
    // How many of the following tokens are credentials.
    let mut mask_next: u8 = 0;
    let mut after_secret_name = false;
    for (token, text) in tokens {
        out.push_str(&args[pos..token.start()]);
        pos = token.end();
        let is = |word: &str| text.eq_ignore_ascii_case(word);
        let mask = mask_next > 0 || after_secret_name;
        mask_next = mask_next.saturating_sub(1);
        if let RedisCredentialCommand::ConfigSet = command {
            after_secret_name = CONFIG_SECRET_PARAM_NAMES.iter().any(|n| is(n));
        }
        if mask {
            out.push_str("'***'");
            continue;
        }
        match command {
            RedisCredentialCommand::AclSetUser => {
                if let Some(c @ ('>' | '<' | '#' | '!')) = text.chars().next() {
                    out.push(c);
                    out.push_str("***");
                    continue;
                }
            }
            RedisCredentialCommand::Migrate if is("AUTH") => mask_next = 1,
            RedisCredentialCommand::Migrate if is("AUTH2") => mask_next = 2,
            RedisCredentialCommand::Hello if is("AUTH") => {
                let rest = &args[token.end()..];
                let gap = cli_space_len(rest);
                out.push_str(token.as_str());
                if gap < rest.len() {
                    out.push_str(&rest[..gap]);
                    out.push_str("'***'");
                } else {
                    out.push_str(rest);
                }
                return out;
            }
            _ => {}
        }
        out.push_str(token.as_str());
    }
    out.push_str(&args[pos..]);
    out
}

/// The credential command a console line starts with, and where its
/// arguments begin. Command and subcommand names are compared as redis-cli
/// decodes them ([`decode_token`]: quotes and escapes resolved), in any case,
/// so `"CONFIG" SET` or `ACL "SETUSER"` are found like the bare names. Only the
/// first token of the line counts, so SQL such as `UPDATE config SET …` is left
/// alone (the Phase 1 single-pair `CONFIG SET requirepass x` rule still applies
/// mid-line).
fn redis_credential_head(line: &str) -> Option<(RedisCredentialCommand, usize)> {
    let mut tokens = REDIS_TOKEN.find_iter(line);
    let first = tokens.next()?;
    let name = decode_token(first.as_str())?;
    let is = |text: &str, word: &str| text.eq_ignore_ascii_case(word);
    let (command, sub) = if is(&name, "MIGRATE") {
        return Some((RedisCredentialCommand::Migrate, first.end()));
    } else if is(&name, "HELLO") {
        return Some((RedisCredentialCommand::Hello, first.end()));
    } else if is(&name, "AUTH") {
        return Some((RedisCredentialCommand::Auth, first.end()));
    } else if is(&name, "ACL") {
        (RedisCredentialCommand::AclSetUser, "SETUSER")
    } else if is(&name, "CONFIG") {
        (RedisCredentialCommand::ConfigSet, "SET")
    } else {
        return None;
    };
    let second = tokens.next()?;
    match decode_token(second.as_str()) {
        Some(text) if is(&text, sub) => Some((command, second.end())),
        Some(_) => None,
        None => Some((RedisCredentialCommand::Auth, first.end())),
    }
}

/// What one Redis command spans in a text.
#[derive(Clone, Copy)]
enum CommandScope {
    /// Each line is a command (SQL scripts, log lines, pasted transcripts).
    Lines,
    /// The text is one console line: one command, whatever whitespace it holds.
    Whole,
}

/// Masks the credentials of `AUTH`, `ACL SETUSER`, `MIGRATE … AUTH/AUTH2`,
/// `HELLO … AUTH` and multi-pair `CONFIG SET` lines, with the command name
/// quoted or not. The `regex` crate cannot mask a variable number of tokens
/// per line, so each line that starts with such a command is walked token by
/// token, split into arguments as [`parse_command_line`] splits them (ASCII
/// whitespace only, so a non-breaking space stays inside its argument).
///
/// With [`CommandScope::Lines`] a line ends at `\n` (a `\r` right before it is
/// the line end too); a `\r` inside the line separates arguments, as it does
/// for the console. With [`CommandScope::Whole`] the whole text is one
/// command, `\n` included.
///
/// Every line is checked: there is no keyword pre-filter, because redis-cli
/// joins bare and quoted parts into one argument (`CON"FIG"` is `CONFIG`), so
/// a credential command need not spell any keyword whole. Only the first one
/// or two tokens of a line are decoded unless it is such a command.
fn redact_redis_commands(text: Cow<'_, str>, scope: CommandScope) -> Cow<'_, str> {
    let mut out = String::new();
    // How much of `text` is already in `out`; `None` while nothing changed.
    let mut copied: Option<usize> = None;
    let mut line_start = 0;
    let lines: Vec<&str> = match scope {
        CommandScope::Lines => text.split_inclusive('\n').collect(),
        CommandScope::Whole => vec![&text],
    };
    for line in lines {
        let content = match scope {
            CommandScope::Lines => {
                let line = line.strip_suffix('\n').unwrap_or(line);
                line.strip_suffix('\r').unwrap_or(line)
            }
            CommandScope::Whole => line,
        };
        if let Some((command, args)) = redis_credential_head(content) {
            let masked = mask_redis_args(command, &content[args..]);
            if masked != content[args..] {
                out.push_str(&text[copied.unwrap_or(0)..line_start + args]);
                out.push_str(&masked);
                copied = Some(line_start + content.len());
            }
        }
        line_start += line.len();
    }
    match copied {
        None => text,
        Some(copied) => {
            out.push_str(&text[copied..]);
            Cow::Owned(out)
        }
    }
}

fn compile<const N: usize>(rules: [(String, &'static str); N]) -> Vec<(Regex, &'static str)> {
    rules
        .into_iter()
        .map(|(p, r)| (Regex::new(&p).expect("static redaction pattern"), r))
        .collect()
}

fn apply<'a>(rules: &[(Regex, &'static str)], text: Cow<'a, str>) -> Cow<'a, str> {
    let mut cur = text;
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

/// Masks PG dollar-quoted passwords. The `regex` crate has no back-references, so the
/// closing tag is found by hand; an unterminated quote masks the rest of the text.
fn redact_dollar_quoted(text: Cow<'_, str>) -> Cow<'_, str> {
    if !PG_DOLLAR_PASSWORD.is_match(&text) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(caps) = PG_DOLLAR_PASSWORD.captures_at(&text, pos) {
        let tag = caps.get(1).expect("group 1 always participates");
        out.push_str(&text[pos..tag.start()]);
        out.push_str("'***'");
        pos = match text[tag.end()..].find(tag.as_str()) {
            Some(close) => tag.end() + close + tag.len(),
            None => text.len(),
        };
    }
    out.push_str(&text[pos..]);
    Cow::Owned(out)
}

/// Replaces secrets in `sql` with `'***'`. Returns the input untouched
/// (`Cow::Borrowed`) when nothing matched.
pub fn redact_sql(sql: &str) -> Cow<'_, str> {
    redact(sql, CommandScope::Lines)
}

/// Like [`redact_sql`], for one Redis console line (a history entry): the
/// line is one command even when it holds `\r` or `\n`, which the console
/// reads as spaces ([`parse_command_line`]), so a credential command's
/// arguments run to the end of the text.
pub fn redact_redis_line(line: &str) -> Cow<'_, str> {
    redact(line, CommandScope::Whole)
}

fn redact(text: &str, scope: CommandScope) -> Cow<'_, str> {
    let text = redact_dollar_quoted(Cow::Borrowed(text));
    let text = redact_redis_commands(text, scope);
    let text = apply(&SQL_RULES, text);
    apply(&URI_RULES, text)
}

/// Masks the password of a connection URI (`scheme://user:pass@host`, `?password=`).
pub fn redact_uri(uri: &str) -> String {
    apply(&URI_RULES, Cow::Borrowed(uri)).into_owned()
}

/// Longest partial line held back before it is redacted and written anyway, so a
/// runaway line without `\n` cannot grow the buffer without bound.
const MAX_PENDING: usize = 64 * 1024;

/// Wraps a log writer and redacts every complete line before it is written.
/// A partial line is held back until its newline arrives, on `flush`, on drop, or
/// once it reaches [`MAX_PENDING`] bytes. A failed write keeps the bytes buffered
/// before it, so nothing is lost when the caller retries.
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

    fn emit(inner: &mut W, bytes: &[u8]) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        inner.write_all(redact_sql(&text).as_bytes())
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let before = self.pending.len();
        self.pending.extend_from_slice(buf);
        let cut = match self.pending.iter().rposition(|&b| b == b'\n') {
            Some(last_nl) => last_nl + 1,
            None if self.pending.len() >= MAX_PENDING => self.pending.len(),
            None => return Ok(buf.len()),
        };
        if let Err(e) = Self::emit(&mut self.inner, &self.pending[..cut]) {
            // Report `buf` as not written and keep what was buffered before it.
            self.pending.truncate(before);
            return Err(e);
        }
        self.pending.drain(..cut);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            Self::emit(&mut self.inner, &self.pending)?;
            self.pending.clear();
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
    fn redact_mysql8_set_password_for_and_replace() {
        for (sql, want) in [
            (
                "SET PASSWORD FOR 'app'@'%' = 'Secr3t!'",
                "SET PASSWORD FOR 'app'@'%' = '***'",
            ),
            (
                "set password for `app`@`localhost`='Secr3t!'; select 1",
                "set password for `app`@`localhost`='***'; select 1",
            ),
            (
                "SET PASSWORD FOR app = \"Secr3t!\"",
                "SET PASSWORD FOR app = '***'",
            ),
            (
                "SET PASSWORD FOR 'a=b'@'%' = 'Secr3t!'",
                "SET PASSWORD FOR 'a=b'@'%' = '***'",
            ),
            ("SET PASSWORD = 'Secr3t!'", "SET PASSWORD = '***'"),
            (
                "SET PASSWORD FOR 'app'@'%' = 'Secr3t!' REPLACE 'oldOne'",
                "SET PASSWORD FOR 'app'@'%' = '***' REPLACE '***'",
            ),
            (
                "SET PASSWORD = 'Secr3t!' REPLACE 'oldOne' RETAIN CURRENT PASSWORD",
                "SET PASSWORD = '***' REPLACE '***' RETAIN CURRENT PASSWORD",
            ),
            (
                "ALTER USER CURRENT_USER() IDENTIFIED BY 'Secr3t!' REPLACE 'oldOne'",
                "ALTER USER CURRENT_USER() IDENTIFIED BY '***' REPLACE '***'",
            ),
        ] {
            let out = redact_sql(sql);
            assert_eq!(out, want, "{sql}");
            assert!(!out.contains("Secr3t") && !out.contains("oldOne"), "{sql}");
        }
    }

    #[test]
    fn redact_pg_password_literal_forms() {
        for (sql, want) in [
            (
                "ALTER ROLE bob PASSWORD $$hunter2$$",
                "ALTER ROLE bob PASSWORD '***'",
            ),
            (
                "ALTER ROLE bob PASSWORD $pw$hun$$ter2$pw$ VALID UNTIL 'x'",
                "ALTER ROLE bob PASSWORD '***' VALID UNTIL 'x'",
            ),
            (
                "ALTER ROLE bob PASSWORD $pw$unterminated hunter2",
                "ALTER ROLE bob PASSWORD '***'",
            ),
            (
                "ALTER ROLE bob PASSWORD E'hun\\'ter2' LOGIN",
                "ALTER ROLE bob PASSWORD '***' LOGIN",
            ),
            (
                "CREATE ROLE r PASSWORD U&'hunter\\0032'",
                "CREATE ROLE r PASSWORD '***'",
            ),
            (
                "ALTER ROLE a PASSWORD $$x1$$; ALTER ROLE b PASSWORD $$x2$$",
                "ALTER ROLE a PASSWORD '***'; ALTER ROLE b PASSWORD '***'",
            ),
        ] {
            let out = redact_sql(sql);
            assert_eq!(out, want, "{sql}");
            assert!(!out.contains("hun") && !out.contains("x1"), "{sql}");
        }
    }

    #[test]
    fn redact_replace_function_left_alone() {
        let sql = "UPDATE t SET a = REPLACE(a, 'x', 'y')";
        assert!(matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql));
        let sql = "REPLACE INTO t VALUES ('a')";
        assert!(matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql));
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
    fn redact_mongo_multi_host_uri() {
        let out = redact_uri("mongodb://u:s3cr3t@h1:1,h2:2/x");
        assert!(!out.contains("s3cr3t"), "{out}");
        assert_eq!(out, "mongodb://u:***@h1:1,h2:2/x");
        let out = redact_sql("connect mongodb+srv://u:s3cr3t@cluster0.example.net/?w=1 failed");
        assert!(!out.contains("s3cr3t"), "{out}");
    }

    #[test]
    fn redact_redis_hello_acl_migrate_config() {
        for line in [
            "HELLO 3 AUTH alice s3cr3t",
            "acl setuser bob on >s3cr3t ~* +@all",
            "MIGRATE h 6379 k 0 5000 AUTH s3cr3t",
            "MIGRATE h 6379 k 0 5000 AUTH2 bob s3cr3t",
            "CONFIG SET maxmemory 1gb requirepass s3cr3t",
        ] {
            assert!(!redact_sql(line).contains("s3cr3t"), "{line}");
        }
        assert_eq!(redact_sql("HGET user:1 auth"), "HGET user:1 auth"); // not a credential
    }

    #[test]
    fn redact_redis_credential_commands_exact() {
        for (line, want) in [
            ("HELLO 3 AUTH alice s3cr3t", "HELLO 3 AUTH '***'"),
            (
                "hello 3 auth alice s3cr3t setname app",
                "hello 3 auth '***'",
            ),
            ("HELLO 3", "HELLO 3"),
            ("HELLO 3 AUTH\nPING", "HELLO 3 AUTH\nPING"),
            (
                "PING\nHELLO 3 AUTH alice s3cr3t\nPING",
                "PING\nHELLO 3 AUTH '***'\nPING",
            ),
            (
                "acl setuser bob on >s3cr3t ~* +@all",
                "acl setuser bob on >*** ~* +@all",
            ),
            (
                "ACL SETUSER bob reset <old1 >new1 #a1b2 !c3d4 nopass",
                "ACL SETUSER bob reset <*** >*** #*** !*** nopass",
            ),
            (
                "ACL SETUSER bob on \">s3cr3t with spaces\" '>s3cr3t2' +get",
                "ACL SETUSER bob on >*** >*** +get",
            ),
            ("ACL GETUSER bob", "ACL GETUSER bob"),
            (
                "MIGRATE h 6379 k 0 5000 AUTH s3cr3t",
                "MIGRATE h 6379 k 0 5000 AUTH '***'",
            ),
            (
                "MIGRATE h 6379 k 0 5000 AUTH2 bob s3cr3t",
                "MIGRATE h 6379 k 0 5000 AUTH2 '***' '***'",
            ),
            (
                "migrate h 6379 \"\" 0 5000 COPY auth \"s3 cr3t\" KEYS a b",
                "migrate h 6379 \"\" 0 5000 COPY auth '***' KEYS a b",
            ),
            // A key named `auth` must not shield the real AUTH clause.
            (
                "MIGRATE h 6379 auth 0 5000 AUTH s3cr3t",
                "MIGRATE h 6379 auth '***' 5000 AUTH '***'",
            ),
            (
                "CONFIG SET maxmemory 1gb requirepass s3cr3t",
                "CONFIG SET maxmemory 1gb requirepass '***'",
            ),
            (
                "config set requirepass s3cr3t masterauth \"s3cr3t2\" maxmemory 1gb",
                "config set requirepass '***' masterauth '***' maxmemory 1gb",
            ),
            (
                "CONFIG SET masterauth requirepass maxmemory 1gb",
                "CONFIG SET masterauth '***' '***' 1gb",
            ),
            ("CONFIG SET maxmemory 1gb", "CONFIG SET maxmemory 1gb"),
        ] {
            let out = redact_sql(line);
            assert_eq!(out, want, "{line}");
            assert!(!out.contains("s3"), "{line}");
        }
    }

    fn assert_redacted(cases: &[(&str, &str)]) {
        for (line, want) in cases {
            let out = redact_sql(line);
            assert_eq!(out, *want, "{line}");
            assert!(!out.contains("s3"), "{line}");
        }
    }

    #[test]
    fn redact_redis_config_set_walks_pairs() {
        // Every token after a credential name is masked, at any position and even
        // when that name was itself masked as a value: over-masking, never a leak.
        assert_redacted(&[
            (
                "CONFIG SET dbfilename requirepass masterauth s3cr3t",
                "CONFIG SET dbfilename requirepass '***' '***'",
            ),
            (
                "CONFIG SET requirepass masterauth masterauth s3cr3t",
                "CONFIG SET requirepass '***' '***' '***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_config_set_odd_token_count() {
        assert_redacted(&[
            (
                "CONFIG SET save 3600 1 requirepass s3cr3t",
                "CONFIG SET save 3600 1 requirepass '***'",
            ),
            (
                "CONFIG SET maxmemory requirepass s3cr3t",
                "CONFIG SET maxmemory requirepass '***'",
            ),
            (
                "CONFIG SET dbfilename requirepass masterauth s3cr3t",
                "CONFIG SET dbfilename requirepass '***' '***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_unterminated_quote_fails_closed() {
        assert_redacted(&[
            ("HELLO 3 \"AUTH alice s3cr3t", "HELLO '***'"),
            ("hello 3 'auth alice s3cr3t", "hello '***'"),
            ("MIGRATE h 6379 k 0 5000 \"AUTH s3cr3t", "MIGRATE '***'"),
            (
                "ACL SETUSER bob on \">unterminated s3cr3t",
                "ACL SETUSER '***'",
            ),
            ("CONFIG SET requirepass \"s3cr3t", "CONFIG SET '***'"),
            ("CONFIG SET \"requirepass s3cr3t", "CONFIG SET '***'"),
            (
                "PING\nHELLO 3 \"AUTH alice s3cr3t\nPING",
                "PING\nHELLO '***'\nPING",
            ),
        ]);
    }

    #[test]
    fn redact_redis_escaped_keywords() {
        // redis-cli decodes `\xHH` and `\c` escapes inside double quotes.
        assert_redacted(&[
            (
                r#"CONFIG SET "\x72equirepass" s3cr3t"#,
                r#"CONFIG SET "\x72equirepass" '***'"#,
            ),
            (
                r#"HELLO 3 "\x41UTH" alice s3cr3t"#,
                r#"HELLO 3 "\x41UTH" '***'"#,
            ),
            (
                r#"MIGRATE h 6379 k 0 5000 "AU\TH" s3cr3t"#,
                r#"MIGRATE h 6379 k 0 5000 "AU\TH" '***'"#,
            ),
            (
                r#"ACL SETUSER bob on "\x3es3cr3t""#,
                "ACL SETUSER bob on >***",
            ),
        ]);
    }

    #[test]
    fn redact_redis_config_set_mid_line_single_pair() {
        // The token walk is anchored at line start; the Phase 1 single-pair rule
        // still masks a CONFIG SET credential further along a line.
        assert_redacted(&[
            (
                "redis> CONFIG SET requirepass s3cr3t",
                "redis> CONFIG SET requirepass '***'",
            ),
            (
                "  CONFIG SET maxmemory 1gb requirepass s3cr3t",
                "  CONFIG SET maxmemory 1gb requirepass '***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_config_set_tls_passphrases() {
        assert_redacted(&[
            (
                "CONFIG SET tls-key-file-pass s3cr3t tls-client-key-file-pass s3cr3t2",
                "CONFIG SET tls-key-file-pass '***' tls-client-key-file-pass '***'",
            ),
            (
                "config set TLS-KEY-FILE-PASS \"s3 cr3t\"",
                "config set TLS-KEY-FILE-PASS '***'",
            ),
            (
                "CONFIG SET tls-client-key-file-pass\ns3cr3t",
                "CONFIG SET tls-client-key-file-pass\n'***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_quoted_auth_keyword() {
        assert_redacted(&[
            ("HELLO 3 \"AUTH\" alice s3cr3t", "HELLO 3 \"AUTH\" '***'"),
            (
                "hello 3 'auth' alice s3cr3t setname app",
                "hello 3 'auth' '***'",
            ),
            (
                "MIGRATE h 6379 k 0 5000 \"AUTH\" s3cr3t",
                "MIGRATE h 6379 k 0 5000 \"AUTH\" '***'",
            ),
            (
                "MIGRATE h 6379 k 0 5000 'auth2' bob s3cr3t",
                "MIGRATE h 6379 k 0 5000 'auth2' '***' '***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_quoted_command_names() {
        // redis-cli (and the console's parser) accept quoted and escaped
        // command and subcommand names, so the command is recognised as decoded.
        assert_redacted(&[
            (
                "\"CONFIG\" SET requirepass s3cr3t",
                "\"CONFIG\" SET requirepass '***'",
            ),
            (
                "CONFIG \"SET\" requirepass s3cr3t",
                "CONFIG \"SET\" requirepass '***'",
            ),
            (
                "'config' set masterauth s3cr3t",
                "'config' set masterauth '***'",
            ),
            (
                r#""\x43ONFIG" "S\x45T" maxmemory 1gb requirepass s3cr3t"#,
                r#""\x43ONFIG" "S\x45T" maxmemory 1gb requirepass '***'"#,
            ),
            (
                "\"ACL\" SETUSER bob on >s3cr3t",
                "\"ACL\" SETUSER bob on >***",
            ),
            (
                "ACL \"SETUSER\" bob on >s3cr3t",
                "ACL \"SETUSER\" bob on >***",
            ),
            (
                r#"'acl' "set\x75ser" bob on '>s3cr3t'"#,
                r#"'acl' "set\x75ser" bob on >***"#,
            ),
            (
                "\"MIGRATE\" h 6379 k 0 5000 AUTH s3cr3t",
                "\"MIGRATE\" h 6379 k 0 5000 AUTH '***'",
            ),
            (
                r#""MI\x47RATE" h 6379 k 0 5000 AUTH2 bob s3cr3t"#,
                r#""MI\x47RATE" h 6379 k 0 5000 AUTH2 '***' '***'"#,
            ),
            ("'hello' 3 AUTH alice s3cr3t", "'hello' 3 AUTH '***'"),
            ("\"AUTH\" s3cr3t", "\"AUTH\" '***'"),
            (r#"'auth' alice "s3 cr3t""#, "'auth' '***'"),
            (r#""\x41UTH" s3cr3t"#, r#""\x41UTH" '***'"#),
            (
                "PING\n  \"CONFIG\" SET requirepass s3cr3t\r\nPING",
                "PING\n  \"CONFIG\" SET requirepass '***'\r\nPING",
            ),
            // A subcommand redis-cli could not parse: fail closed.
            ("\"ACL\" \"SETUSER bob >s3cr3t", "\"ACL\" '***'"),
        ]);
        for sql in [
            "\"CONFIG\" GET requirepass",
            "'acl' getuser bob",
            "\"CONFIG\"SET requirepass x",
        ] {
            assert!(
                matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql),
                "{sql}"
            );
        }
    }

    #[test]
    fn redact_redis_keywords_split_by_quotes() {
        // redis-cli and `parse_command_line` join bare and quoted parts into
        // one argument, so `CON"FIG"` is CONFIG: no keyword appears whole in
        // the text, yet the server runs the credential command.
        assert_redacted(&[
            (
                "CON\"FIG\" SET requirepass s3cr3t",
                "CON\"FIG\" SET requirepass '***'",
            ),
            (
                "con'fig' s'et' masterauth s3cr3t",
                "con'fig' s'et' masterauth '***'",
            ),
            (
                "AC\"L\" SETUSER bob on >s3cr3t",
                "AC\"L\" SETUSER bob on >***",
            ),
            (
                "a'cl' set'user' bob on '>s3cr3t'",
                "a'cl' set'user' bob on >***",
            ),
            (
                "MIG\"RATE\" h 6379 k 0 1000 A\"UTH\" s3cr3t",
                "MIG\"RATE\" h 6379 k 0 1000 A\"UTH\" '***'",
            ),
            (
                "mig'rate' h 6379 k 0 1000 au'th2' bob s3cr3t",
                "mig'rate' h 6379 k 0 1000 au'th2' '***' '***'",
            ),
            (
                "HEL\"LO\" 3 A\"UTH\" u s3cr3t",
                "HEL\"LO\" 3 A\"UTH\" '***'",
            ),
            ("hel'lo' 3 a'uth' u s3cr3t", "hel'lo' 3 a'uth' '***'"),
            ("A\"UTH\" s3cr3t", "A\"UTH\" '***'"),
            ("a'uth' alice s3cr3t", "a'uth' '***'"),
            // Escapes inside double quotes are decoded too: `\I` is `I`.
            (
                r#"CON"F\IG" SET requirepass s3cr3t"#,
                r#"CON"F\IG" SET requirepass '***'"#,
            ),
            (
                r#"CON"F\x49G" SET requirepass s3cr3t"#,
                r#"CON"F\x49G" SET requirepass '***'"#,
            ),
            (
                "PING\nCON\"FIG\" SET requirepass s3cr3t\r\nPING",
                "PING\nCON\"FIG\" SET requirepass '***'\r\nPING",
            ),
        ]);
        for line in [
            // A bare backslash is kept by redis-cli: the server gets the
            // unknown command `CONF\IG`, which sets nothing.
            r"CONF\IG SET requirepass x",
            // SQL with CONFIG / AUTH as words further along the line.
            "UPDATE services SET config = 'on' WHERE name = 'auth'",
            "SELECT \"config\", 'acl' FROM t WHERE note = 'CONFIG SET maxmemory 1gb'",
            "SELECT 'CON''FIG' AS a, \"au\"\"th\" AS b",
        ] {
            assert!(
                matches!(redact_sql(line), Cow::Borrowed(s) if s == line),
                "{line}"
            );
        }
    }

    #[test]
    fn redact_redis_config_set_primaryauth() {
        // Valkey 8 names `masterauth` `primaryauth` (the old name is an alias).
        assert_redacted(&[
            (
                "CONFIG SET primaryauth s3cr3t",
                "CONFIG SET primaryauth '***'",
            ),
            (
                "config set maxmemory 1gb PRIMARYAUTH \"s3 cr3t\"",
                "config set maxmemory 1gb PRIMARYAUTH '***'",
            ),
            (
                "redis> CONFIG SET primaryauth s3cr3t",
                "redis> CONFIG SET primaryauth '***'",
            ),
        ]);
    }

    #[test]
    fn redact_redis_token_decoding_edges() {
        assert_redacted(&[
            // A closing quote followed by text is unparsable: fail closed.
            (r#"CONFIG SET "require"pass s3cr3t"#, "CONFIG SET '***'"),
            // A trailing backslash leaves the quote open.
            (r#"HELLO 3 "AUTH\"#, "HELLO '***'"),
            (
                r#"HELLO 3 'it\'s' AUTH u s3cr3t"#,
                r#"HELLO 3 'it\'s' AUTH '***'"#,
            ),
            (
                r#"HELLO 3 "\n\r\t\b\a\xZZ" "AUTH" u s3cr3t"#,
                r#"HELLO 3 "\n\r\t\b\a\xZZ" "AUTH" '***'"#,
            ),
            (
                r#"MIGRATE h 6379 k 0 5000 "AUTH" "s3 \"cr3t\"""#,
                r#"MIGRATE h 6379 k 0 5000 "AUTH" '***'"#,
            ),
        ]);
    }

    /// Non-ASCII whitespace: one character of an argument to redis-cli and
    /// [`parse_command_line`], which split only on C `isspace`.
    const UNICODE_SPACES: [char; 19] = [
        '\u{85}', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}',
        '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{2028}',
        '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}',
    ];

    #[test]
    fn redact_redis_token_splits_like_the_console() {
        // The token walk and `parse_command_line` agree on what separates two
        // arguments: ASCII whitespace only.
        let separators: Vec<char> = (0u8..=0x7f).map(char::from).chain(UNICODE_SPACES).collect();
        for c in separators {
            let line = format!("a{c}b");
            let console = parse_command_line(&line).map(|args| args.len()).ok();
            let walk = REDIS_TOKEN.find_iter(&line).count();
            if console.is_some() {
                assert_eq!(console, Some(walk), "{c:?}");
            }
        }
    }

    #[test]
    fn redact_redis_unicode_space_inside_a_secret() {
        // A non-breaking space (Option+Space on macOS) or another Unicode
        // space is part of the argument the server gets, so the whole
        // argument is the secret.
        for sp in UNICODE_SPACES {
            for (line, want) in [
                (
                    format!("CONFIG SET requirepass s3{sp}cr3t"),
                    "CONFIG SET requirepass '***'".to_owned(),
                ),
                (
                    format!("config set requirepass s3{sp}cr3t maxmemory 1gb"),
                    "config set requirepass '***' maxmemory 1gb".to_owned(),
                ),
                (
                    format!("CONFIG SET masterauth \"s3 x\"{sp}cr3t"),
                    "CONFIG SET '***'".to_owned(),
                ),
                (format!("AUTH s3{sp}cr3t"), "AUTH '***'".to_owned()),
                (format!("AUTH alice s3{sp}cr3t"), "AUTH '***'".to_owned()),
                (
                    format!("ACL SETUSER u on >s3{sp}cr3t ~* +@all"),
                    "ACL SETUSER u on >*** ~* +@all".to_owned(),
                ),
                (
                    format!("ACL SETUSER u on <s3{sp}cr3t #s3{sp}a1"),
                    "ACL SETUSER u on <*** #***".to_owned(),
                ),
                (
                    format!("MIGRATE h 6379 k 0 5000 AUTH s3{sp}cr3t"),
                    "MIGRATE h 6379 k 0 5000 AUTH '***'".to_owned(),
                ),
                (
                    format!("MIGRATE h 6379 k 0 5000 AUTH2 bob s3{sp}cr3t KEYS a"),
                    "MIGRATE h 6379 k 0 5000 AUTH2 '***' '***' KEYS a".to_owned(),
                ),
                (
                    format!("HELLO 3 AUTH alice s3{sp}cr3t"),
                    "HELLO 3 AUTH '***'".to_owned(),
                ),
                // Mid-line: the Phase 1 single-pair rule.
                (
                    format!("redis> CONFIG SET requirepass s3{sp}cr3t"),
                    "redis> CONFIG SET requirepass '***'".to_owned(),
                ),
            ] {
                for (input, expected) in [
                    (line.clone(), want.clone()),
                    (format!("PING\n{line}\nPING"), format!("PING\n{want}\nPING")),
                ] {
                    let out = redact_sql(&input);
                    assert_eq!(out, expected, "{input:?}");
                    assert!(!out.contains("cr3t"), "{input:?}");
                }
                assert!(!redact_redis_line(&line).contains("cr3t"), "{line:?}");
            }
        }
    }

    #[test]
    fn redact_redis_carriage_return_inside_a_line() {
        // The console reads `\r` as a space: it does not end the arguments.
        assert_redacted(&[
            (
                "CONFIG SET maxmemory 1gb\rrequirepass s3cr3t",
                "CONFIG SET maxmemory 1gb\rrequirepass '***'",
            ),
            (
                "CONFIG SET requirepass\rs3cr3t maxmemory 1gb",
                "CONFIG SET requirepass\r'***' maxmemory 1gb",
            ),
            ("ACL SETUSER bob on\r>s3cr3t", "ACL SETUSER bob on\r>***"),
            (
                "MIGRATE h 6379 k 0 5000 AUTH\rs3cr3t",
                "MIGRATE h 6379 k 0 5000 AUTH\r'***'",
            ),
            (
                "MIGRATE h 6379 k 0 5000 AUTH2 bob\rs3cr3t",
                "MIGRATE h 6379 k 0 5000 AUTH2 '***'\r'***'",
            ),
            ("HELLO 3 AUTH\ralice s3cr3t", "HELLO 3 AUTH\r'***'"),
            ("HELLO 3\rAUTH alice s3cr3t", "HELLO 3\rAUTH '***'"),
            ("AUTH alice\rs3cr3t", "AUTH '***'"),
            (
                "CONFIG\rSET requirepass s3cr3t",
                "CONFIG\rSET requirepass '***'",
            ),
            // CRLF line ends are kept.
            ("AUTH s3cr3t\r\nPING", "AUTH '***'\r\nPING"),
            (
                "HELLO 3 AUTH u s3cr3t\r\nPING\r\n",
                "HELLO 3 AUTH '***'\r\nPING\r\n",
            ),
            (
                "ACL SETUSER bob on >s3cr3t\r\nPING",
                "ACL SETUSER bob on >***\r\nPING",
            ),
        ]);
    }

    #[test]
    fn redact_redis_line_is_one_command() {
        // A console line is one command even when it holds `\n`: the console
        // reads `\n` as a space, so the arguments run on past it.
        for (line, want) in [
            (
                "CONFIG SET maxmemory 1gb\nrequirepass s3cr3t",
                "CONFIG SET maxmemory 1gb\nrequirepass '***'",
            ),
            (
                "CONFIG SET requirepass\ns3cr3t\nmaxmemory 1gb",
                "CONFIG SET requirepass\n'***'\nmaxmemory 1gb",
            ),
            (
                "ACL SETUSER bob on\n>s3cr3t\n+@all",
                "ACL SETUSER bob on\n>***\n+@all",
            ),
            ("ACL\nSETUSER bob on >s3cr3t", "ACL\nSETUSER bob on >***"),
            (
                "MIGRATE h 6379 k 0 5000 AUTH2\nbob\ns3cr3t",
                "MIGRATE h 6379 k 0 5000 AUTH2\n'***'\n'***'",
            ),
            ("HELLO 3 AUTH\nalice s3cr3t", "HELLO 3 AUTH\n'***'"),
            ("HELLO\n3 AUTH alice s3cr3t", "HELLO\n3 AUTH '***'"),
            ("AUTH alice\ns3cr3t", "AUTH '***'"),
            ("AUTH\ns3cr3t", "AUTH\n'***'"),
            ("\n  auth s3cr3t\n", "\n  auth '***'"),
            (
                "CONFIG SET maxmemory 1gb\r\nrequirepass s3cr3t",
                "CONFIG SET maxmemory 1gb\r\nrequirepass '***'",
            ),
            // An open quote may span `\n`: fail closed.
            (
                "CONFIG SET maxmemory \"1\ngb requirepass s3cr3t",
                "CONFIG SET '***'",
            ),
            (
                "ACL SETUSER bob on \">s3\ncr3t\"",
                "ACL SETUSER bob on >***",
            ),
        ] {
            let out = redact_redis_line(line);
            assert_eq!(out, want, "{line:?}");
            assert!(!out.contains("s3"), "{line:?}");
        }
    }

    #[test]
    fn redact_redis_line_agrees_with_redact_sql_on_one_line() {
        for line in [
            "AUTH hunter2",
            "HELLO 3 AUTH alice s3cr3t setname app",
            "acl setuser bob on >s3cr3t ~* +@all",
            "MIGRATE h 6379 k 0 5000 AUTH2 bob s3cr3t",
            "config set requirepass s3cr3t masterauth \"s3cr3t2\" maxmemory 1gb",
            "CON\"FIG\" SET requirepass s3cr3t",
            "CONFIG SET requirepass \"s3cr3t",
            "HGET user:1 auth",
            "SET k \"ACL SETUSER bob >x\"",
            "GET hello",
            "SET url redis://u:s3cr3t@h:6379/0",
        ] {
            assert_eq!(redact_redis_line(line), redact_sql(line), "{line}");
        }
        for line in [
            "HGET user:1 auth",
            "SCAN 0 MATCH config:* COUNT 100",
            "GET k",
        ] {
            assert!(
                matches!(redact_redis_line(line), Cow::Borrowed(s) if s == line),
                "{line}"
            );
        }
    }

    #[test]
    fn redact_sql_history_lines_unchanged_by_unicode_spaces() {
        // Ordinary SQL, also with non-ASCII spaces and line breaks, is left as it is.
        for sql in [
            "SELECT * FROM users WHERE name = 'a\u{a0}b'",
            "SELECT\u{a0}auth,\u{2003}config FROM t",
            "UPDATE config SET value = 'x\u{a0}y' WHERE key = 'requirepass'",
            "UPDATE config\u{a0}SET value = 1",
            "SELECT 1;\r\nSELECT 2;\r\n",
            "INSERT INTO t(a) VALUES ('x')\r\n  ON CONFLICT DO NOTHING",
            "-- note: CONFIG SET requires admin\nSELECT 1",
            "SELECT 'acl'\nFROM t\rWHERE 1 = 1",
        ] {
            assert!(
                matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql),
                "{sql:?}"
            );
        }
        assert_eq!(
            redact_sql("SELECT 1;\nCREATE USER a IDENTIFIED BY 's3\u{a0}cr3t';\nSELECT 2"),
            "SELECT 1;\nCREATE USER a IDENTIFIED BY '***';\nSELECT 2"
        );
    }

    #[test]
    fn redact_redis_lookalikes_left_alone() {
        for sql in [
            "HGET user:1 auth",
            "SELECT hello, auth FROM t",
            "SELECT migrate, auth FROM t",
            "SET k \"ACL SETUSER bob >x\"",
            "GET hello",
            // A SQL table named `config` is not a Redis CONFIG SET.
            "UPDATE config SET value = 'on', updated_at = now() WHERE key = 'k'",
            "UPDATE config SET value = 'it''s' WHERE id = 1",
            "UPDATE config SET data = '{\"a\":1}'::jsonb WHERE id = 1",
            "INSERT INTO docs(body) VALUES ('Use CONFIG SET to change it')",
        ] {
            assert!(
                matches!(redact_sql(sql), Cow::Borrowed(s) if s == sql),
                "{sql}"
            );
        }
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
            "SELECT $$PASSWORD$$",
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

    /// Fails the first `failures` writes, then appends to `out`.
    struct Flaky {
        failures: usize,
        out: Vec<u8>,
    }

    impl Write for Flaky {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.failures > 0 {
                self.failures -= 1;
                return Err(io::Error::other("disk full"));
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn redacting_writer_keeps_bytes_when_inner_write_fails() {
        let mut w = RedactingWriter::new(Flaky {
            failures: 1,
            out: Vec::new(),
        });
        w.write_all(b"first ").unwrap();
        // The emit for this line fails: the call reports nothing written…
        assert!(w.write(b"line\n").is_err());
        // …and keeps the earlier partial, so a retry loses nothing and duplicates nothing.
        w.write_all(b"line\n").unwrap();
        assert_eq!(w.inner.out, b"first line\n");

        let mut w = RedactingWriter::new(Flaky {
            failures: 1,
            out: Vec::new(),
        });
        w.write_all(b"PASSWORD 'p' tail").unwrap();
        assert!(w.flush().is_err());
        w.flush().unwrap();
        assert_eq!(w.inner.out, b"PASSWORD '***' tail");
    }

    #[test]
    fn redacting_writer_caps_pending_partial_line() {
        let mut w = RedactingWriter::new(Vec::new());
        let chunk = vec![b'a'; 1024];
        for _ in 0..(MAX_PENDING / chunk.len() - 1) {
            w.write_all(&chunk).unwrap();
        }
        assert!(w.inner.is_empty());
        w.write_all(&chunk).unwrap();
        assert_eq!(w.inner.len(), MAX_PENDING);
        assert!(w.pending.is_empty());
        w.write_all(b" PASSWORD 'p'").unwrap();
        assert_eq!(w.pending.len(), 13);
        w.flush().unwrap();
        assert!(w.inner.ends_with(b" PASSWORD '***'"));
    }
}
