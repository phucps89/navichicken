//! What the renderer refuses, reported per element before it is asked.

use nc_core::codes;
use nc_core::ddl::{ServerVersion, SqlProduct};
use nc_core::model::{
    Column, ColumnDefault, SchemaChange, SchemaDiff, TableChange, TableOption, ValidationIssue,
};

use super::columns::sets_default_only;
use super::online::{RENAME_COLUMN, supports};
use super::types::ColumnType;
use crate::model::{base_type, skip_quoted, unquoted};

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
                        issues.extend(default_issue(to));
                    } else {
                        column_issues(to, &from.unsupported, server, &mut issues);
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
fn default_issue(c: &Column) -> Option<ValidationIssue> {
    let fits = match &c.default {
        None => true,
        Some(ColumnDefault::Literal { value }) if base_type(&c.data_type) == "bit" => {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
        }
        Some(ColumnDefault::Literal { .. }) => true,
        Some(ColumnDefault::Expression { sql }) => is_one_expression(sql),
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
    issues.extend(default_issue(c));
    let generated = c.generated.as_ref().map(|g| g.expression.as_str());
    if generated.is_some_and(|sql| !is_one_expression(sql)) {
        issues.push(attribute_issue(c, Some("expression"), "generated"));
    }
    if c.on_update
        .as_deref()
        .is_some_and(|s| !is_one_expression(s))
    {
        issues.push(attribute_issue(c, None, "on_update"));
    }
    if base_type(&c.data_type) == "timestamp"
        && !c.nullable
        && c.default.is_none()
        && c.generated.is_none()
        && adds_timestamp_default(server)
    {
        issues.push(attribute_issue(
            c,
            Some("default"),
            "timestamp_without_default",
        ));
    }
}

/// Whether `sql` stays one expression wherever it is put: its quotes and
/// parentheses are closed, and it has no comment (which could hide the rest
/// of the statement), `;` or list.
fn is_one_expression(sql: &str) -> bool {
    let padded = format!("{sql} ");
    let s = padded.as_bytes();
    let mut open = 0usize;
    for (i, _) in unquoted(s) {
        match s[i] {
            b'\'' | b'"' | b'`' if skip_quoted(s, i) > sql.len() => return false,
            b'(' => open += 1,
            b')' if open == 0 => return false,
            b')' => open -= 1,
            b',' if open == 0 => return false,
            b';' | b'#' => return false,
            b'/' if s[i..].starts_with(b"/*") => return false,
            b'-' if s[i..].starts_with(b"--") && s.get(i + 2).is_none_or(|b| *b <= b' ') => {
                return false;
            }
            _ => {}
        }
    }
    open == 0 && !sql.trim().is_empty()
}
