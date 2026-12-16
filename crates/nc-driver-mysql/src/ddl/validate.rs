//! What the renderer refuses, reported per element before it is asked.

use nc_core::codes;
use nc_core::ddl::{ServerVersion, SqlProduct};
use nc_core::model::{
    Column, ColumnDefault, SchemaChange, SchemaDiff, TableChange, TableOption, ValidationIssue,
};

use super::columns::sets_default_only;
use super::online::{RENAME_COLUMN, supports};
use super::types::{ColumnType, base_of, label};
use crate::model::{inside, skip_quoted, unquoted};

/// What [`render`] refuses in `diff`: a column it must write out that has an
/// unknown type or something that cannot be repeated. A column the diff
/// leaves alone, or changes without restating it, may have both.
pub(crate) fn design_issues(diff: &SchemaDiff, server: &ServerVersion) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    for change in &diff.changes {
        match change {
            SchemaChange::CreateTable { table } => {
                for c in &table.columns {
                    column_issues(c, &[], server, &mut issues);
                }
                let options = [
                    table.options.partition.as_ref().map(|_| "partition"),
                    table.options.tablespace.as_ref().map(|_| "tablespace"),
                ];
                let names = options
                    .into_iter()
                    .flatten()
                    .chain(table.unsupported.iter().map(String::as_str));
                issues.extend(names.map(option_issue));
            }
            SchemaChange::AlterTable { change, .. } => match change {
                TableChange::AddColumn { column, .. } => {
                    column_issues(column, &[], server, &mut issues);
                }
                TableChange::RenameColumn { column, .. } if !supports(server, RENAME_COLUMN) => {
                    column_issues(column, &[], server, &mut issues);
                }
                TableChange::AlterColumn { from, to, position } => {
                    if sets_default_only(from, to, position.as_ref()) {
                        issues.extend(default_issue(to, server));
                        issues.extend(timestamp_issue(to, server));
                    } else {
                        column_issues(to, &from.unsupported, server, &mut issues);
                        // Reported with the column when `to` is NOT NULL.
                        if to.nullable && !from.nullable && hides_nullability(to, server) {
                            issues.push(attribute_issue(to, None, "nullability"));
                        }
                    }
                }
                TableChange::SetOption {
                    option: TableOption::Tablespace { .. },
                } => issues.push(option_issue("tablespace")),
                _ => {}
            },
            SchemaChange::DropTable { .. } | SchemaChange::RenameTable { .. } => {}
        }
    }
    issues
}

/// Whether a `TIMESTAMP NOT NULL` without a default may get one, and `ON
/// UPDATE`, from the server (`explicit_defaults_for_timestamp` is off by
/// default).
fn adds_timestamp_default(server: &ServerVersion) -> bool {
    match server.product {
        SqlProduct::MariaDb => !server.at_least(10, 10, 0),
        _ => !server.at_least(8, 0, 2),
    }
}

fn issue(
    c: Option<&Column>,
    field: Option<&str>,
    code: &str,
    params: &[(&str, &str)],
) -> ValidationIssue {
    ValidationIssue {
        element: c.map(|c| c.id.clone()),
        field: field.map(str::to_owned),
        code: code.to_owned(),
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

fn option_issue(name: &str) -> ValidationIssue {
    let params = [("kind", "options"), ("name", name)];
    issue(None, Some("option"), codes::DDL_READ_ONLY_ELEMENT, &params)
}

fn attribute_issue(c: &Column, field: Option<&str>, attribute: &str) -> ValidationIssue {
    let params = [("column", c.name.as_str()), ("attribute", attribute)];
    issue(Some(c), field, codes::DDL_UNSUPPORTED_ATTRIBUTE, &params)
}

/// A default that would not stay a default in the statement.
fn default_issue(c: &Column, server: &ServerVersion) -> Option<ValidationIssue> {
    let fits = match &c.default {
        None => true,
        Some(ColumnDefault::Literal { value }) if base_of(&c.data_type) == "bit" => {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
        }
        Some(ColumnDefault::Literal { .. }) => true,
        Some(ColumnDefault::Expression { sql }) => is_default(sql, server.product),
    };
    (!fits).then(|| attribute_issue(c, Some("default"), "default"))
}

/// The issues of a column that is written out. `also` lists attributes the
/// column has on the server, should the draft no longer mention them.
fn column_issues(
    c: &Column,
    also: &[String],
    server: &ServerVersion,
    issues: &mut Vec<ValidationIssue>,
) {
    if ColumnType::parse(&c.data_type).is_none() {
        let params = [
            ("column", c.name.as_str()),
            ("data_type", c.data_type.as_str()),
        ];
        let code = codes::DDL_INVALID_TYPE;
        issues.push(issue(Some(c), Some("data_type"), code, &params));
    }
    let forgotten = also.iter().filter(|a| !c.unsupported.contains(a));
    for attribute in c.unsupported.iter().chain(forgotten) {
        issues.push(attribute_issue(c, None, attribute));
    }
    if c.identity.is_some() {
        issues.push(attribute_issue(c, None, "identity"));
    }
    issues.extend(default_issue(c, server));
    let generated = c.generated.as_ref().map(|g| g.expression.as_str());
    if generated.is_some_and(|sql| !is_one_expression(sql)) {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if c.on_update.as_deref().is_some_and(|s| !is_current_time(s)) {
        issues.push(attribute_issue(c, None, "on_update"));
    }
    if !c.nullable && hides_nullability(c, server) {
        issues.push(attribute_issue(c, None, "nullability"));
    }
    issues.extend(timestamp_issue(c, server));
}

/// A `TIMESTAMP NOT NULL` left without a default where the server then adds
/// attributes, also when only the default is dropped.
fn timestamp_issue(c: &Column, server: &ServerVersion) -> Option<ValidationIssue> {
    let is_bare = base_of(&c.data_type) == "timestamp"
        && !c.nullable
        && c.default.is_none()
        && c.generated.is_none();
    let attribute = "timestamp_without_default";
    (is_bare && adds_timestamp_default(server))
        .then(|| attribute_issue(c, Some("default"), attribute))
}

/// MariaDB takes no `NULL` or `NOT NULL` for a generated column, so that one
/// cannot be asked for.
fn hides_nullability(c: &Column, server: &ServerVersion) -> bool {
    server.product == SqlProduct::MariaDb && c.generated.is_some()
}

/// Whether `sql` is a default and nothing more: what follows one would be read
/// as further attributes of the column (`0 NOT NULL`, `1 UNIQUE`), which the
/// labels do not know of. That leaves one group in parentheses, one constant,
/// the current time and, on MariaDB, one function call or one column.
fn is_default(sql: &str, product: SqlProduct) -> bool {
    let sql = sql.trim();
    if !is_one_expression(sql) {
        return false;
    }
    let word = sql.to_ascii_lowercase();
    matches!(word.as_str(), "null" | "true" | "false")
        || is_group(sql)
        || is_constant(sql)
        || is_current_time(sql)
        || product == SqlProduct::MariaDb && (is_call(sql) || is_name(sql))
}

/// `( .. )` from the first character to the last.
fn is_group(sql: &str) -> bool {
    inside(sql.as_bytes()).is_some_and(|i| i.len() + 2 == sql.len())
}

/// A number or a string, which may be hexadecimal or binary and may name its
/// character set.
fn is_constant(sql: &str) -> bool {
    let is_string = |sql: &str| {
        let prefix = sql.get(..1).unwrap_or_default().to_ascii_lowercase();
        let bytes = matches!(prefix.as_str(), "b" | "x");
        let is_hex =
            |digits: &str| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit());
        label(if bytes { &sql[1..] } else { sql }).is_some()
            || sql.strip_prefix("0x").is_some_and(is_hex)
    };
    let in_charset = || {
        let name = sql.strip_prefix('_')?;
        let end = name.find(|c: char| !c.is_ascii_alphanumeric())?;
        (end > 0).then(|| name[end..].trim_start())
    };
    is_number(sql) || is_string(sql) || in_charset().is_some_and(is_string)
}

/// `[+-]digits[.digits][e[+-]digits]`
fn is_number(sql: &str) -> bool {
    let sql = sql.strip_prefix(['+', '-']).unwrap_or(sql);
    sql.starts_with(|c: char| c.is_ascii_digit() || c == '.') && sql.parse::<f64>().is_ok()
}

/// The current time with an optional precision, in any of its names. `NOW`
/// needs its parentheses.
fn is_current_time(sql: &str) -> bool {
    let sql = sql.trim().to_ascii_lowercase();
    let (name, precision) = match sql.find('(') {
        Some(open) => (sql[..open].trim_end(), Some(&sql[open..])),
        None => (sql.as_str(), None),
    };
    let is_precision = |p: &str| {
        let digits = p.strip_prefix('(').and_then(|p| p.strip_suffix(')'));
        digits.is_some_and(|d| d.trim().bytes().all(|b| b.is_ascii_digit()))
    };
    match name {
        "current_timestamp" | "localtime" | "localtimestamp" => precision.is_none_or(is_precision),
        "now" => precision.is_some_and(is_precision),
        _ => false,
    }
}

/// `name( .. )`, as MariaDB shows a default that is one function call.
fn is_call(sql: &str) -> bool {
    let in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let end = sql.find(|c: char| !in_name(c)).unwrap_or(sql.len());
    end > 0 && is_group(&sql[end..])
}

/// A name in backticks, as MariaDB shows a default that is another column.
fn is_name(sql: &str) -> bool {
    sql.starts_with('`') && skip_quoted(format!("{sql} ").as_bytes(), 0) == sql.len()
}

/// Whether `sql` stays one expression wherever it is put: its quotes and
/// parentheses are closed, and it has no comment (which could hide the rest
/// of the statement), `;` or list.
fn is_one_expression(sql: &str) -> bool {
    // After `--`, any control character starts a comment.
    let is_blank = |b: Option<&u8>| b.is_none_or(|b| *b <= b' ' || *b == 0x7F);
    let padded = format!("{sql} ");
    let s = padded.as_bytes();
    let mut open = 0usize;
    for (i, _) in unquoted(s) {
        match s[i] {
            b'\'' | b'"' | b'`' if skip_quoted(s, i) > sql.len() => return false,
            // With `ANSI_QUOTES` a backslash does not escape in here, and the
            // text ends elsewhere. No server prints such a string.
            b'"' if s[i..skip_quoted(s, i)].contains(&b'\\') => return false,
            b'(' => open += 1,
            b')' if open == 0 => return false,
            b')' => open -= 1,
            b',' if open == 0 => return false,
            b';' | b'#' => return false,
            b'/' if s[i..].starts_with(b"/*") => return false,
            b'-' if s[i..].starts_with(b"--") && is_blank(s.get(i + 2)) => {
                return false;
            }
            _ => {}
        }
    }
    open == 0 && !sql.trim().is_empty()
}
