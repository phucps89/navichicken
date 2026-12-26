//! Splitting a script into statements and picking the one under the cursor.

use super::SqlFlavor;
use super::lexer::{LexerMode, Token, TokenKind, tokenize_with};

/// One statement of a script.
///
/// `start..end` is a byte range of the original script and `text` is exactly
/// `script[start..end]`: it starts at the statement's first token that is
/// neither whitespace nor a comment and ends after its last such token, so it
/// is trimmed and carries no terminator (`;` or MySQL `DELIMITER` string).
/// Comments between those tokens are kept.
///
/// `line_end` is the byte offset of the end of the line the statement finishes
/// on, terminator included: the position of the next `\n` after the
/// terminator (after `end` when there is none), or the script length. It lets
/// [`statement_at`] tell "after this statement on its last line" from "on a
/// later line". `end <= line_end` always.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    pub start: usize,
    pub end: usize,
    pub line_end: usize,
    pub text: String,
}

/// Splits `script` into its statements, in order.
///
/// Statements end at a terminator outside strings, quoted identifiers and
/// comments (see [`super::lexer`] for each flavor's rules), or at the end of
/// the script. Statements with nothing but whitespace and comments are
/// dropped. A MySQL `DELIMITER` line ends any statement still open before it
/// and is never a statement itself. MySQL `/*! .. */` comments count as
/// statement content, because the server executes them.
///
/// Uses the flavor's default [`LexerMode`]; when the server's settings are
/// known, use [`split_with`].
pub fn split(script: &str, flavor: SqlFlavor) -> Vec<StatementSpan> {
    split_with(script, flavor, LexerMode::for_flavor(flavor))
}

/// Like [`split`], lexing strings as the server does under `mode`.
pub fn split_with(script: &str, flavor: SqlFlavor, mode: LexerMode) -> Vec<StatementSpan> {
    let mut spans = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    // `terminator_end`: end of the terminator closing the statement, if any.
    let mut flush = |open: &mut Option<(usize, usize)>, terminator_end: Option<usize>| {
        if let Some((start, end)) = open.take() {
            // Only an unterminated string/comment at the end of the script
            // can end in whitespace; drop it so `text` is always trimmed.
            let end = start + script[start..end].trim_end_matches(is_ascii_blank).len();
            let last = terminator_end.unwrap_or(end);
            let line_end = script[last..].find('\n').map_or(script.len(), |i| last + i);
            spans.push(StatementSpan {
                start,
                end,
                line_end,
                text: script[start..end].to_owned(),
            });
        }
    };
    for token in tokenize_with(script, flavor, mode) {
        match token.kind {
            TokenKind::Terminator => flush(&mut open, Some(token.end)),
            TokenKind::DelimiterDirective => flush(&mut open, None),
            TokenKind::Whitespace | TokenKind::Comment => {}
            _ => {
                let start = open.map_or(token.start, |(start, _)| start);
                open = Some((start, token.end));
            }
        }
    }
    flush(&mut open, None);
    spans
}

/// Like [`split_with`], for the text of an object editor: a MySQL routine,
/// trigger or event body stays one statement without `DELIMITER` lines.
///
/// For MySQL text without `DELIMITER` lines, a statement that starts
/// `CREATE [OR REPLACE] [DEFINER = user] [SQL SECURITY ..]
/// PROCEDURE|FUNCTION|TRIGGER|EVENT [IF NOT EXISTS] name` runs on past
/// each `;` until its `BEGIN .. END`, `IF .. END IF`, `CASE .. END CASE`
/// (a CASE expression ends with a plain `END`), `LOOP`, `REPEAT` and
/// `WHILE` blocks are all closed. Block keywords count only where a
/// statement can start: not after an operator, `(`, `,`, a word an
/// expression follows (`SELECT`, `RETURN`, `WHERE`, `IF`, `WHEN`, ..) or
/// the `THEN` / `ELSE` of a CASE expression, so `IF(..)`, `REPEAT(..)`
/// and a CASE expression do not open a statement block; nor does the `IF`
/// of `IF [NOT] EXISTS name`. Strings, comments and quoted names never
/// count. When the blocks do not balance (a stray `END`,
/// an `END IF` closing a `LOOP`, a block never closed), the rest of the
/// text is one statement for the server to refuse: a body is never cut.
///
/// Every other statement, all text with `DELIMITER` lines and all
/// Postgres text (dollar quotes already keep bodies whole) split as
/// [`split_with`] does.
pub fn split_object_statements(
    script: &str,
    flavor: SqlFlavor,
    mode: LexerMode,
) -> Vec<StatementSpan> {
    let spans = split_with(script, flavor, mode);
    if flavor != SqlFlavor::MySql {
        return spans;
    }
    let tokens: Vec<Token> = tokenize_with(script, flavor, mode)
        .filter(|t| !matches!(t.kind, TokenKind::Whitespace | TokenKind::Comment))
        .collect();
    if tokens
        .iter()
        .any(|t| t.kind == TokenKind::DelimiterDirective)
    {
        return spans;
    }
    // Without `DELIMITER`, statements end at each `;`, so consecutive
    // spans are separated by one.
    let tokens_of = |s: &StatementSpan| {
        let a = tokens.partition_point(|t| t.start < s.start);
        let b = tokens.partition_point(|t| t.start < s.end);
        &tokens[a..b]
    };
    let mut out = Vec::with_capacity(spans.len());
    let mut i = 0;
    while i < spans.len() {
        let mut j = i;
        if let Some(rest) = compound_header(tokens_of(&spans[i]), script) {
            let mut blocks = Blocks::default();
            let mut next = rest;
            loop {
                if !blocks.read(next, script) {
                    j = spans.len() - 1;
                    break;
                }
                if blocks.stack.is_empty() || j + 1 == spans.len() {
                    break;
                }
                j += 1;
                next = tokens_of(&spans[j]);
                blocks.at_start = true;
            }
        }
        let (first, last) = (&spans[i], &spans[j]);
        out.push(StatementSpan {
            start: first.start,
            end: last.end,
            line_end: last.line_end,
            text: script[first.start..last.end].to_owned(),
        });
        i = j + 1;
    }
    out
}

/// The tokens after `CREATE .. PROCEDURE|FUNCTION|TRIGGER|EVENT [IF NOT
/// EXISTS] name` (see [`split_object_statements`]), or `None` when
/// `tokens` do not start so.
fn compound_header<'t>(tokens: &'t [Token], src: &str) -> Option<&'t [Token]> {
    let mut at = 0;
    let is = |at: usize, kw: &str| {
        tokens
            .get(at)
            .is_some_and(|t| t.kind == TokenKind::Word && t.text(src).eq_ignore_ascii_case(kw))
    };
    let punct = |at: usize, p: &str| {
        tokens
            .get(at)
            .is_some_and(|t| t.kind == TokenKind::Punct && t.text(src) == p)
    };
    if !is(0, "create") {
        return None;
    }
    at += 1;
    if is(at, "or") && is(at + 1, "replace") {
        at += 2;
    }
    if is(at, "definer") && punct(at + 1, "=") {
        // `user[@host]` or `CURRENT_USER[()]`.
        at += 3;
        if punct(at, "(") && punct(at + 1, ")") {
            at += 2;
        }
        if punct(at, "@") {
            at += 2;
        }
    }
    if is(at, "sql") && is(at + 1, "security") {
        at += 3;
    }
    if !["procedure", "function", "trigger", "event"]
        .iter()
        .any(|k| is(at, k))
    {
        return None;
    }
    at += 1;
    if is(at, "if") && is(at + 1, "not") && is(at + 2, "exists") {
        at += 3;
    }
    // The name: one part, or `db.name`.
    at += if punct(at + 1, ".") { 3 } else { 1 };
    tokens.get(at..).or(Some(&[]))
}

/// A block of a MySQL compound statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Begin,
    If,
    CaseStatement,
    CaseExpression,
    Loop,
    Repeat,
    While,
}

/// The open blocks of a routine body (see [`split_object_statements`]).
#[derive(Debug, Default)]
struct Blocks {
    stack: Vec<Block>,
    /// The next token starts a statement.
    at_start: bool,
}

/// Words after which an expression, not a statement, follows.
const EXPRESSION_WORDS: &[&str] = &[
    "all", "and", "between", "by", "case", "default", "distinct", "div", "elseif", "escape",
    "having", "if", "interval", "is", "like", "mod", "not", "on", "or", "regexp", "return",
    "rlike", "select", "until", "when", "where", "while", "xor",
];

impl Blocks {
    /// Reads one statement's `tokens`; `false` when an `END` closes no
    /// open block of its kind.
    fn read(&mut self, tokens: &[Token], src: &str) -> bool {
        let word = |t: Option<&Token>| {
            t.filter(|t| t.kind == TokenKind::Word)
                .map(|t| t.text(src).to_ascii_lowercase())
        };
        let mut k = 0;
        while k < tokens.len() {
            let t = tokens[k];
            let w = word(Some(&t));
            let start = std::mem::replace(&mut self.at_start, false);
            match w.as_deref() {
                Some("end") => {
                    let closes = match word(tokens.get(k + 1)).as_deref() {
                        Some("if") => Some(Block::If),
                        Some("case") => Some(Block::CaseStatement),
                        Some("loop") => Some(Block::Loop),
                        Some("repeat") => Some(Block::Repeat),
                        Some("while") => Some(Block::While),
                        _ => None,
                    };
                    let top = self.stack.pop();
                    let ok = match closes {
                        Some(b) => {
                            k += 1;
                            top == Some(b)
                        }
                        None => matches!(top, Some(Block::Begin | Block::CaseExpression)),
                    };
                    if !ok {
                        return false;
                    }
                    // A label may follow; nothing after `END` opens a block.
                    k += 1;
                    continue;
                }
                Some("case") if start => self.stack.push(Block::CaseStatement),
                Some("case") => self.stack.push(Block::CaseExpression),
                Some("begin") if start => self.stack.push(Block::Begin),
                Some("loop") if start => self.stack.push(Block::Loop),
                Some("repeat") if start => self.stack.push(Block::Repeat),
                Some("while") if start => self.stack.push(Block::While),
                Some("if") if start && !if_exists_clause(&tokens[k + 1..], src) => {
                    self.stack.push(Block::If)
                }
                _ => {}
            }
            self.at_start = match (t.kind, w.as_deref()) {
                (TokenKind::Word, Some("then" | "else")) => {
                    self.stack.last() != Some(&Block::CaseExpression)
                }
                (TokenKind::Word, Some(w)) => !EXPRESSION_WORDS.contains(&w),
                (TokenKind::Punct, _) => matches!(t.text(src), ")" | ":"),
                (TokenKind::Other, _) => false,
                _ => true,
            };
            k += 1;
        }
        true
    }
}

/// Whether the tokens after an `IF` are the `[NOT] EXISTS name` of a
/// `DROP .. IF EXISTS` / `CREATE .. IF NOT EXISTS`, not the condition of an
/// IF statement (`IF [NOT] EXISTS (SELECT ..) THEN`).
fn if_exists_clause(after: &[Token], src: &str) -> bool {
    let is = |i: usize, kw: &str| {
        after
            .get(i)
            .is_some_and(|t| t.kind == TokenKind::Word && t.text(src).eq_ignore_ascii_case(kw))
    };
    let exists = if is(0, "not") { 1 } else { 0 };
    is(exists, "exists")
        && after
            .get(exists + 1)
            .is_none_or(|t| !(t.kind == TokenKind::Punct && t.text(src) == "("))
}

/// The lexer's whitespace (ASCII only, like the servers').
fn is_ascii_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// The statement to run for a cursor at `byte_offset` (convert a UTF-16
/// offset from the editor with [`super::utf16_to_byte`] first).
///
/// `spans` must come from [`split`] (sorted, non-overlapping). Picks:
///
/// - the statement containing the cursor (`start..=end`);
/// - in the gap between two statements (whitespace, comments, terminator):
///   the previous statement while the cursor is still on the line where it
///   finishes (e.g. right after its `;`, or in a trailing `-- note`), otherwise
///   the next statement (a comment line above a statement runs that
///   statement); with no next statement, the previous one;
/// - before the first statement: the first one.
///
/// `None` only when `spans` is empty.
pub fn statement_at(spans: &[StatementSpan], byte_offset: usize) -> Option<&StatementSpan> {
    let next = spans.partition_point(|s| s.start <= byte_offset);
    let Some(prev) = next.checked_sub(1).map(|i| &spans[i]) else {
        return spans.first();
    };
    if byte_offset <= prev.line_end {
        return Some(prev);
    }
    spans.get(next).or(Some(prev))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{byte_to_utf16, utf16_to_byte};
    use proptest::prelude::*;

    const FLAVORS: [SqlFlavor; 2] = [SqlFlavor::MySql, SqlFlavor::Postgres];

    fn texts(script: &str, flavor: SqlFlavor) -> Vec<String> {
        split(script, flavor).into_iter().map(|s| s.text).collect()
    }

    /// Scripts where a Unicode-minded lexer would see one statement but the
    /// server sees several (or the reverse); the split must match the server.
    #[test]
    fn split_matches_the_server_on_hidden_statements() {
        use SqlFlavor::{MySql, Postgres};
        let euro = "SELECT 1 AS €$a$; DROP TABLE t; SELECT 1 AS €$a$";
        let nbsp = "SELECT 1 AS \u{A0}$a$; DROP TABLE t; SELECT 1 AS \u{A0}$a$";
        for flavor in FLAVORS {
            for script in [euro, nbsp] {
                let t = texts(script, flavor);
                assert_eq!(t.len(), 3, "{flavor:?} {script:?}: {t:?}");
                assert_eq!(t[1], "DROP TABLE t");
            }
        }
        // `--` comments end at `\r` in Postgres, at `\n` only in MySQL.
        let cr = "SELECT 1 -- x\r; DROP TABLE t";
        assert_eq!(texts(cr, Postgres), vec!["SELECT 1", "DROP TABLE t"]);
        assert_eq!(texts(cr, MySql), vec!["SELECT 1"]);
        // MySQL `--` + NBSP is no comment; Postgres `--` always is.
        let dash = "SELECT 1 --\u{A0}; DELETE FROM t";
        assert_eq!(
            texts(dash, MySql),
            vec!["SELECT 1 --\u{A0}", "DELETE FROM t"]
        );
        assert_eq!(texts(dash, Postgres), vec!["SELECT 1"]);
        // A trailing NBSP is part of the statement (an identifier character).
        assert_eq!(texts("SELECT a\u{A0}", Postgres), vec!["SELECT a\u{A0}"]);
    }

    #[test]
    fn split_skips_leading_bom() {
        for flavor in FLAVORS {
            let spans = split("\u{FEFF}SELECT 1; SELECT 2", flavor);
            assert_eq!(spans[0].text, "SELECT 1", "{flavor:?}");
            assert_eq!(spans[0].start, '\u{FEFF}'.len_utf8());
            assert_eq!(spans[1].text, "SELECT 2");
        }
    }

    /// PG 12–14 read `1a$b$` as `1` + identifier `a$b$`: no dollar quote.
    #[test]
    fn split_pg_number_followed_by_identifier() {
        for script in [
            "SELECT 1a$b$; DROP TABLE t; SELECT 1a$b$",
            "SELECT 1€$a$; DROP TABLE t; SELECT 1€$a$",
            "SELECT 1.x$a$; DROP TABLE t; SELECT 1.x$a$",
            "SELECT 1_000$a$; DROP TABLE t; SELECT 1_000$a$",
            "SELECT 1_$a$; DROP TABLE t; SELECT 1_$a$",
            "SELECT 1.5_0$a$; DROP TABLE t; SELECT 1.5_0$a$",
            "SELECT 1e5_$a$; DROP TABLE t; SELECT 1e5_$a$",
        ] {
            let t = texts(script, SqlFlavor::Postgres);
            assert!(t.len() >= 3, "{script:?}: {t:?}");
            assert!(t.contains(&"DROP TABLE t".to_owned()), "{t:?}");
        }
    }

    #[test]
    fn split_semicolon_inside_string_and_comment() {
        let mysql = "SELECT 'a;b', \"c;d\", `e;f` FROM t -- x;y\n\
                     # p;q\n\
                     /* r;s */ WHERE a = 'it''s;' AND b = 'x\\';y';\n\
                     SELECT 2";
        let spans = split(mysql, SqlFlavor::MySql);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].text.ends_with("b = 'x\\';y'"));
        assert_eq!(spans[1].text, "SELECT 2");
        insta::assert_debug_snapshot!("split_semicolon_mysql", spans);

        let pg = "SELECT 'a;b', E'c\\';d', \"e;f\" FROM t -- x;y\n\
                  /* r; /* nested; */ s; */ WHERE a = 'it''s;' AND b = $$;$$;\n\
                  SELECT 2;";
        let spans = split(pg, SqlFlavor::Postgres);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].text.ends_with("b = $$;$$"));
        assert_eq!(spans[1].text, "SELECT 2");
        insta::assert_debug_snapshot!("split_semicolon_pg", spans);

        // In a standard Postgres string a backslash is an ordinary character,
        // in MySQL it escapes the quote.
        assert_eq!(
            texts("SELECT 'C:\\';SELECT 3", SqlFlavor::Postgres),
            ["SELECT 'C:\\'", "SELECT 3"]
        );
        assert_eq!(
            texts("SELECT 'C:\\';SELECT 3", SqlFlavor::MySql),
            ["SELECT 'C:\\';SELECT 3"]
        );
    }

    #[test]
    fn split_mysql_delimiter_procedure() {
        let script = "DELIMITER $$\n\
                      CREATE PROCEDURE p()\n\
                      BEGIN\n  \
                        SELECT 1;\n  \
                        SELECT 'x;$$';\n\
                      END$$\n\
                      DELIMITER ;\n\
                      SELECT 1;\n";
        let spans = split(script, SqlFlavor::MySql);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].text.starts_with("CREATE PROCEDURE p()"));
        assert!(spans[0].text.ends_with("END"));
        assert_eq!(spans[1].text, "SELECT 1");
        insta::assert_debug_snapshot!("split_mysql_delimiter_procedure", spans);

        // Lower case, indented, other delimiter, and a delimiter line without
        // a statement before it.
        let script = "SELECT 0;\n  delimiter //\nSELECT 1; SELECT 2//\n//\ndelimiter ;\nSELECT 3";
        assert_eq!(
            texts(script, SqlFlavor::MySql),
            ["SELECT 0", "SELECT 1; SELECT 2", "SELECT 3"]
        );

        // Inside an open statement `delimiter` is just a word.
        assert_eq!(
            texts("SELECT 0\n  delimiter //\nFROM t;", SqlFlavor::MySql),
            ["SELECT 0\n  delimiter //\nFROM t"]
        );
    }

    #[test]
    fn split_pg_dollar_quoted_function() {
        let script = "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $fn$\n\
                      BEGIN\n  \
                        PERFORM 1; -- not a comment end: $$ ;\n  \
                        RAISE NOTICE 'a;b';\n  \
                        RETURN 1;\n\
                      END;\n\
                      $fn$;";
        let spans = split(script, SqlFlavor::Postgres);
        assert_eq!(spans.len(), 1);
        assert!(spans[0].text.ends_with("END;\n$fn$"));
        insta::assert_debug_snapshot!("split_pg_dollar_quoted_function", spans);

        assert_eq!(
            texts(
                "DO $$ BEGIN PERFORM 1; END $$; SELECT $1; SELECT a$b$; SELECT 4",
                SqlFlavor::Postgres
            ),
            [
                "DO $$ BEGIN PERFORM 1; END $$",
                "SELECT $1",
                "SELECT a$b$",
                "SELECT 4"
            ]
        );
    }

    #[test]
    fn split_pg_nested_block_comment() {
        let script =
            "/* outer /* inner; */ still comment; */ SELECT 1; SELECT /* a /* b; */ c; */ 2;";
        assert_eq!(
            texts(script, SqlFlavor::Postgres),
            ["SELECT 1", "SELECT /* a /* b; */ c; */ 2"]
        );
    }

    #[test]
    fn split_trailing_statement_without_semicolon() {
        for flavor in FLAVORS {
            let script = "SELECT 1;\n  SELECT 2  \n";
            let spans = split(script, flavor);
            assert_eq!(
                spans,
                [
                    StatementSpan {
                        start: 0,
                        end: 8,
                        line_end: 9,
                        text: "SELECT 1".into()
                    },
                    StatementSpan {
                        start: 12,
                        end: 20,
                        line_end: 22,
                        text: "SELECT 2".into()
                    },
                ]
            );
        }
    }

    #[test]
    fn split_crlf_line_endings() {
        for flavor in FLAVORS {
            assert_eq!(
                texts("SELECT 1;\r\n-- c\r\nSELECT 2\r\n;\r\n", flavor),
                ["SELECT 1", "SELECT 2"]
            );
        }
        let script = "DELIMITER $$\r\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\r\nDELIMITER ;\r\nSELECT 2;\r\n";
        assert_eq!(
            texts(script, SqlFlavor::MySql),
            ["CREATE PROCEDURE p() BEGIN SELECT 1; END", "SELECT 2"]
        );
    }

    #[test]
    fn split_empty_and_whitespace_only() {
        for flavor in FLAVORS {
            for script in [
                "",
                "   \n\t\r\n",
                ";;;",
                " ; \n ; ",
                "-- only a comment",
                "/* c */ ; -- d",
            ] {
                assert!(split(script, flavor).is_empty(), "{flavor:?} {script:?}");
            }
        }
        assert!(split("DELIMITER $$\n$$ $$\nDELIMITER ;\n", SqlFlavor::MySql).is_empty());
        assert!(split("# c", SqlFlavor::MySql).is_empty());
    }

    #[test]
    fn split_keeps_mysql_executable_comment_statements() {
        // mysqldump output: these run on the server, they are not empty.
        assert_eq!(
            texts(
                "/*!40101 SET NAMES utf8 */;\n/* plain */;",
                SqlFlavor::MySql
            ),
            ["/*!40101 SET NAMES utf8 */"]
        );
    }

    #[test]
    fn statement_at_cursor_between_statements_picks_previous() {
        // The gap is on the line where the previous statement finishes.
        let script = "  SELECT 1;   -- note\nSELECT 2;  SELECT 3;  \n\n";
        let spans = split(script, SqlFlavor::MySql);
        let at = |off: usize| statement_at(&spans, off).map(|s| s.text.as_str());
        let note = script.find("--").unwrap();
        let newline = script.find('\n').unwrap();
        let third = script.rfind("SELECT").unwrap();

        assert_eq!(at(0), Some("SELECT 1"), "before the first statement");
        assert_eq!(at(2), Some("SELECT 1"));
        assert_eq!(at(10), Some("SELECT 1"), "on the `;`");
        assert_eq!(at(11), Some("SELECT 1"), "right after the `;`");
        assert_eq!(at(12), Some("SELECT 1"), "spaces after the `;`");
        assert_eq!(at(note + 3), Some("SELECT 1"), "in a trailing comment");
        assert_eq!(at(newline), Some("SELECT 1"), "end of that line");
        assert_eq!(at(newline + 1), Some("SELECT 2"));
        assert_eq!(at(third - 1), Some("SELECT 2"), "between two on one line");
        assert_eq!(at(third), Some("SELECT 3"));
        assert_eq!(at(script.len()), Some("SELECT 3"), "nothing follows");
        assert_eq!(at(script.len() + 10), Some("SELECT 3"));
        assert_eq!(statement_at(&[], 0), None);
    }

    #[test]
    fn statement_at_cursor_on_leading_comment_picks_next() {
        let script = "SELECT 1;\n\n-- the second one\n  SELECT 2;\nSELECT 3\n;\n-- tail";
        let spans = split(script, SqlFlavor::Postgres);
        let at = |off: usize| statement_at(&spans, off).map(|s| s.text.as_str());
        let blank = script.find("\n\n").unwrap() + 1;
        let comment = script.find("-- the").unwrap();
        let second = script.find("SELECT 2").unwrap();
        let semicolon_line = script.rfind(';').unwrap();

        assert_eq!(at(blank), Some("SELECT 2"), "blank line above");
        assert_eq!(at(comment), Some("SELECT 2"), "start of the comment line");
        assert_eq!(at(comment + 5), Some("SELECT 2"), "inside the comment");
        assert_eq!(at(second - 1), Some("SELECT 2"), "indent");
        // The terminator's line counts as the statement's last line.
        assert_eq!(at(semicolon_line + 1), Some("SELECT 3"));
        // A comment after the last statement has nothing below: previous.
        assert_eq!(at(script.len()), Some("SELECT 3"));
    }

    #[test]
    fn statement_at_utf16_with_vietnamese_and_emoji() {
        let script = "-- Truy vấn đơn hàng 🐔\nSELECT 1;\nSELECT 2;";
        let spans = split(script, SqlFlavor::MySql);

        // What CodeMirror sends: the UTF-16 offset of the `2`.
        let byte_of_2 = script.rfind('2').unwrap();
        let utf16_of_2 = script[..byte_of_2].encode_utf16().count() as u32;
        assert!(
            (utf16_of_2 as usize) < byte_of_2,
            "the test needs multi-byte chars"
        );

        let byte = utf16_to_byte(script, utf16_of_2);
        assert_eq!(byte, byte_of_2);
        assert_eq!(byte_to_utf16(script, byte), utf16_of_2);
        assert_eq!(statement_at(&spans, byte).unwrap().text, "SELECT 2");

        // Every cursor position inside `SELECT 2`, as sent by the editor, picks
        // it. Using UTF-16 offsets as bytes would not (7 bytes off here).
        let second = script.rfind("SELECT").unwrap();
        let mut naive_wrong = false;
        for byte in second..script.len() {
            let utf16 = byte_to_utf16(script, byte);
            let picked = statement_at(&spans, utf16_to_byte(script, utf16)).unwrap();
            assert_eq!(picked.text, "SELECT 2", "cursor at byte {byte}");
            naive_wrong |= statement_at(&spans, utf16 as usize).unwrap().text != "SELECT 2";
        }
        assert!(
            naive_wrong,
            "the test must catch a missing UTF-16 conversion"
        );
    }

    const MYSQL: LexerMode = LexerMode {
        backslash_escapes: true,
        ansi_quotes: false,
    };

    fn object_texts(script: &str) -> Vec<String> {
        split_object_statements(script, SqlFlavor::MySql, MYSQL)
            .into_iter()
            .map(|s| s.text)
            .collect()
    }

    /// The shape of the Task 21 MySQL procedure template: no `DELIMITER`.
    const PROCEDURE_TEMPLATE: &str = "CREATE PROCEDURE `shop`.`new_procedure`(IN p_id INT)\n\
         BEGIN\n  \
           DECLARE v_count INT DEFAULT 0;\n  \
           SELECT COUNT(*) INTO v_count FROM orders WHERE customer_id = p_id;\n  \
           SELECT v_count;\n\
         END";

    #[test]
    fn split_object_keeps_mysql_compound_body_whole() {
        assert_eq!(object_texts(PROCEDURE_TEMPLATE), [PROCEDURE_TEMPLATE]);
        let with_tail = format!("{PROCEDURE_TEMPLATE};\nSELECT 1;");
        assert_eq!(object_texts(&with_tail), [PROCEDURE_TEMPLATE, "SELECT 1"]);
        // The header variants that open a compound body.
        for header in [
            "CREATE OR REPLACE PROCEDURE p()",
            "CREATE DEFINER = `root`@`%` PROCEDURE p()",
            "CREATE DEFINER='app'@'10.0.0.%' FUNCTION f() RETURNS INT DETERMINISTIC",
            "CREATE DEFINER=CURRENT_USER() PROCEDURE p()",
            "CREATE DEFINER = app@localhost PROCEDURE IF NOT EXISTS db.p()",
            "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO",
            "create procedure `begin`()",
        ] {
            let body = format!("{header} BEGIN SET @a = 1; SET @b = 2; END");
            assert_eq!(
                object_texts(&format!("{body};\nGRANT EXECUTE ON PROCEDURE p TO u;")),
                [body.as_str(), "GRANT EXECUTE ON PROCEDURE p TO u"],
                "{header}"
            );
        }
    }

    #[test]
    fn split_object_roundtrips_show_create_procedure() {
        let create = "CREATE DEFINER=`root`@`%` PROCEDURE `fill`(IN n INT)\n\
             BEGIN\n  \
               DECLARE i INT DEFAULT 0;\n  \
               DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN ROLLBACK; RESIGNAL; END;\n  \
               outer_loop: LOOP\n    \
                 SET i = i + 1;\n    \
                 IF i > n THEN\n      \
                   LEAVE outer_loop;\n    \
                 ELSEIF MOD(i, 2) = 0 THEN\n      \
                   ITERATE outer_loop;\n    \
                 END IF;\n    \
                 INSERT INTO t VALUES (i, IF(i > 5, 'big', 'small'), REPEAT('x', i));\n  \
               END LOOP outer_loop;\n  \
               WHILE i > 0 DO SET i = i - 1; END WHILE;\n  \
               REPEAT SET i = i + 1; UNTIL i >= 3 END REPEAT;\n  \
               DROP TEMPORARY TABLE IF EXISTS tmp;\n  \
               IF NOT EXISTS (SELECT 1 FROM t) THEN SELECT 0; END IF;\n\
             END";
        let script = format!("{create};\nGRANT EXECUTE ON PROCEDURE `fill` TO 'app'@'%';\n");
        let spans = split_object_statements(&script, SqlFlavor::MySql, MYSQL);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0].text, create);
        assert_eq!((spans[0].start, spans[0].end), (0, create.len()));
        assert_eq!(spans[0].line_end, create.len() + 1);
        assert_eq!(
            spans[1].text,
            "GRANT EXECUTE ON PROCEDURE `fill` TO 'app'@'%'"
        );
    }

    /// A CASE expression ends with `END`, a CASE statement with `END CASE`.
    #[test]
    fn split_object_tells_case_expressions_from_case_statements() {
        for body in [
            // Expression inside IF and LOOP blocks.
            "BEGIN IF a THEN SET x = CASE WHEN b THEN 1 ELSE 2 END; END IF; END",
            "BEGIN l: LOOP SELECT CASE b WHEN 1 THEN 'a' END INTO x; LEAVE l; END LOOP l; END",
            // Statement inside IF and LOOP blocks.
            "BEGIN IF a THEN CASE b WHEN 1 THEN SELECT 1; ELSE SELECT 2; END CASE; END IF; END",
            "BEGIN LOOP CASE WHEN b THEN LEAVE x; ELSE SET y = CASE WHEN c THEN 1 END; END CASE; END LOOP; END",
            // A statement CASE whose WHEN holds an expression CASE.
            "BEGIN CASE WHEN CASE WHEN a THEN 1 END = 1 THEN SELECT 1; END CASE; END",
            // Single-statement bodies.
            "RETURN CASE WHEN a THEN 1 ELSE 0 END",
            "CASE WHEN a THEN SELECT 1; ELSE SELECT 2; END CASE",
        ] {
            let create = format!("CREATE FUNCTION f(a INT) RETURNS INT {body}");
            assert_eq!(
                object_texts(&format!("{create};\nSELECT 9;")),
                [create.as_str(), "SELECT 9"],
                "{body}"
            );
        }
    }

    #[test]
    fn split_object_leaves_other_statements_alone() {
        // Transactions outside a routine header still split at `;`.
        for script in [
            "BEGIN; INSERT INTO t VALUES (1); COMMIT;",
            "BEGIN WORK; UPDATE t SET a = CASE WHEN b THEN 1 END; COMMIT",
            "START TRANSACTION; SELECT IF(1, 2, 3); COMMIT",
        ] {
            assert_eq!(
                object_texts(script),
                texts(script, SqlFlavor::MySql),
                "{script}"
            );
            assert_eq!(object_texts(script).len(), 3);
        }
        // A single-statement trigger or routine body ends at `;`.
        assert_eq!(
            object_texts(
                "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1;\nSELECT 1;"
            ),
            [
                "CREATE TRIGGER trg BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1",
                "SELECT 1"
            ]
        );
        assert_eq!(
            object_texts("CREATE FUNCTION f() RETURNS INT RETURN IF(1, 2, 3); SELECT 1"),
            [
                "CREATE FUNCTION f() RETURNS INT RETURN IF(1, 2, 3)",
                "SELECT 1"
            ]
        );
        // Views and tables have no compound body.
        assert_eq!(
            object_texts("CREATE VIEW v AS SELECT 1; SELECT 2"),
            ["CREATE VIEW v AS SELECT 1", "SELECT 2"]
        );
        // Postgres: dollar quotes already keep bodies whole.
        let pg = "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql; SELECT 1";
        assert_eq!(
            split_object_statements(
                pg,
                SqlFlavor::Postgres,
                LexerMode::for_flavor(SqlFlavor::Postgres)
            ),
            split(pg, SqlFlavor::Postgres)
        );
    }

    /// Keywords in strings, comments and backtick names, labels and `END
    /// lbl` do not count.
    #[test]
    fn split_object_ignores_keywords_outside_code() {
        let create = "CREATE PROCEDURE p()\n\
             lbl: BEGIN\n  \
               SELECT 'END; BEGIN', \"END IF;\", `end`, `begin` FROM `if`; -- END;\n  \
               /* END; END */ # END;\n  \
               SET @x = 'CASE';\n\
             END lbl";
        assert_eq!(
            object_texts(&format!("{create};\nSELECT 2")),
            [create, "SELECT 2"]
        );
    }

    /// Nesting that does not balance leaves the rest of the text as one
    /// statement, for the server to refuse; a body is never cut.
    #[test]
    fn split_object_unbalanced_keeps_the_rest_whole() {
        for script in [
            // A stray END.
            "CREATE PROCEDURE p() BEGIN SELECT 1; END END; SELECT 2",
            // END IF closing a LOOP.
            "CREATE PROCEDURE p() BEGIN LOOP SELECT 1; END IF; END; SELECT 2",
            // Never closed.
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2",
        ] {
            let spans = split_object_statements(script, SqlFlavor::MySql, MYSQL);
            assert_eq!(spans.len(), 1, "{script}: {spans:?}");
            assert_eq!(spans[0].text, script.trim_end_matches(';'));
        }
        // Before the broken routine, statements still split.
        assert_eq!(
            object_texts("SELECT 0; CREATE PROCEDURE p() BEGIN END IF; SELECT 2;"),
            ["SELECT 0", "CREATE PROCEDURE p() BEGIN END IF; SELECT 2"]
        );
    }

    #[test]
    fn split_object_with_delimiter_matches_split_with() {
        let script = "DELIMITER $$\n\
                      CREATE PROCEDURE p()\n\
                      BEGIN\n  \
                        SELECT 1;\n  \
                        IF 1 THEN SELECT 2; END IF;\n\
                      END$$\n\
                      DELIMITER ;\n\
                      GRANT EXECUTE ON PROCEDURE p TO u;\n";
        let spans = split_object_statements(script, SqlFlavor::MySql, MYSQL);
        assert_eq!(spans, split_with(script, SqlFlavor::MySql, MYSQL));
        assert_eq!(spans.len(), 2);
        assert!(spans[0].text.ends_with("END IF;\nEND"));
    }

    /// Script fragments that stress the lexer when glued together at random.
    fn sql_fragment() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec![
            "SELECT 1",
            ";",
            " ",
            "\n",
            "\r\n",
            "'",
            "\"",
            "`",
            "\\",
            "$$",
            "$t$",
            "$",
            "--",
            "-- ",
            "#",
            "/*",
            "*/",
            "/*!",
            "E'",
            "DELIMITER $$\n",
            "delimiter //\n",
            "DELIMITER ;\n",
            "//",
            "đơn",
            "🐔",
            "END",
            "a$b",
        ])
    }

    /// Fragments of routine bodies, with and without a `CREATE` header.
    fn object_fragment(with_header: bool) -> impl Strategy<Value = &'static str> {
        let mut v = vec![
            "BEGIN",
            " ",
            ";",
            "\n",
            "END",
            "END IF",
            "END CASE",
            "END LOOP",
            "END WHILE",
            "END REPEAT",
            "IF",
            "IF(",
            ")",
            "(",
            "THEN",
            "ELSE",
            "CASE",
            "WHEN",
            "LOOP",
            "REPEAT",
            "WHILE",
            "DO",
            "UNTIL",
            "lbl:",
            "lbl",
            "'",
            "`",
            "\"",
            "-- ",
            "/*",
            "*/",
            "#",
            "SELECT 1",
            "EXISTS",
            "NOT",
            "TABLE",
            "PROCEDURE",
            "TRIGGER",
            "DEFINER",
            "=",
            "@",
            "đơn",
            "DELIMITER $$\n",
            "$$",
        ];
        if with_header {
            v.extend([
                "CREATE PROCEDURE p()",
                "CREATE ",
                "create trigger t",
                "CREATE FUNCTION",
            ]);
        }
        prop::sample::select(v)
    }

    proptest! {
        #[test]
        fn split_object_never_panics_and_equals_split_without_headers(
            soup in prop::collection::vec(object_fragment(false), 0..32).prop_map(|v| v.concat()),
            with_header in prop::collection::vec(object_fragment(true), 0..32).prop_map(|v| v.concat()),
            mode in (any::<bool>(), any::<bool>()),
        ) {
            let mode = LexerMode { backslash_escapes: mode.0, ansi_quotes: mode.1 };
            prop_assert_eq!(
                split_object_statements(&soup, SqlFlavor::MySql, mode),
                split_with(&soup, SqlFlavor::MySql, mode)
            );
            for s in [&soup, &with_header] {
                let spans = split_object_statements(s, SqlFlavor::MySql, mode);
                let mut prev_end = 0;
                for span in &spans {
                    prop_assert!(prev_end <= span.start && span.start < span.end);
                    prop_assert!(span.end <= span.line_end && span.line_end <= s.len());
                    prop_assert_eq!(span.text.as_str(), &s[span.start..span.end]);
                    prev_end = span.end;
                }
            }
        }

        #[test]
        fn proptest_split_never_panics_and_spans_in_bounds(
            s in prop_oneof![
                any::<String>(),
                prop::collection::vec(sql_fragment(), 0..24).prop_map(|v| v.concat()),
            ],
        ) {
            for flavor in FLAVORS {
                let spans = split(&s, flavor);
                let mut prev_end = 0;
                for span in &spans {
                    prop_assert!(prev_end <= span.start);
                    prop_assert!(span.start < span.end);
                    prop_assert!(span.end <= s.len());
                    prop_assert!(s.is_char_boundary(span.start));
                    prop_assert!(s.is_char_boundary(span.end));
                    prop_assert_eq!(span.text.as_str(), &s[span.start..span.end]);
                    prop_assert_eq!(span.text.trim_matches(is_ascii_blank), span.text.as_str());
                    prop_assert!(span.end <= span.line_end && span.line_end <= s.len());
                    prev_end = span.end;
                }
                for off in 0..=s.len() + 1 {
                    let picked = statement_at(&spans, off);
                    prop_assert_eq!(picked.is_some(), !spans.is_empty());
                }
            }
        }
    }
}
