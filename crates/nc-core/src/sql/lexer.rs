//! One-pass SQL tokenizer.
//!
//! [`tokenize`] turns a script into a stream of [`Token`]s, each a
//! [`TokenKind`] plus a byte span into the source. The tokens tile the input:
//! they are contiguous, non-empty, on char boundaries and together cover every
//! byte, so `src[t.start..t.end]` is always valid. The lexer never fails;
//! unterminated strings and comments simply run to the end of the input.
//!
//! The lexer is the single place that knows where strings, quoted identifiers
//! and comments begin and end in each [`SqlFlavor`]. Code that needs keywords
//! (the statement splitter, the statement classifier) reads [`TokenKind::Word`]
//! tokens and skips [`TokenKind::StringLit`], [`TokenKind::Comment`] and
//! [`TokenKind::Whitespace`].
//!
//! Flavor rules:
//!
//! - **MySQL**: `'..'` and `".."` are strings (backslash escapes the next char,
//!   a doubled quote is a literal quote); `` `..` `` is a quoted identifier
//!   (doubled backtick only); comments are `#`, `-- ` (the dashes must be
//!   followed by ASCII whitespace, an ASCII control char or the end of input) and
//!   non-nesting `/* */`. `/*! .. */` and `/*M! .. */` are executable comments
//!   the server runs. The client directive `DELIMITER xx` (case-insensitive,
//!   at the start of a line after optional spaces/tabs, followed by blanks and a
//!   non-empty argument, and only while no statement is open, i.e. nothing but
//!   whitespace and comments since the start or the last terminator) changes
//!   the statement terminator from then on, as the `mysql` command-line client
//!   does. Inside an open statement `delimiter` is an ordinary word (a column
//!   may be called that). The active terminator is matched
//!   anywhere outside strings, identifiers and comments, even inside a word
//!   (`END$$`).
//! - **Postgres**: `'..'` (doubled quote only), `E'..'` (backslash escapes too),
//!   `".."` quoted identifiers, dollar quotes `$$..$$` / `$tag$..$tag$`
//!   (only where a token starts, so `a$b$` stays one identifier and `$1` is a
//!   parameter), `--` comments (ending at `\n` or `\r`) and nesting `/* */`
//!   comments. `;` always ends a statement.
//!
//! Character classes follow the servers' scanners, not Unicode: only ASCII
//! space, `\t`, `\n`, `\r`, `\x0b` and `\x0c` are whitespace, and every
//! non-ASCII character (NBSP, BOM, `€`, emoji, letters with diacritics) is an
//! identifier character. MySQL line comments (`#`, `-- `) end at `\n` only.
//! A byte order mark (U+FEFF) is whitespace only at the very start of the
//! input; anywhere else it is an identifier character too.
//!
//! The rules above are each flavor's defaults. Two server settings change
//! where strings end, and [`tokenize_with`] takes them as a [`LexerMode`]:
//!
//! - MySQL `NO_BACKSLASH_ESCAPES` (`backslash_escapes: false`): `\` is an
//!   ordinary character in `'..'` and `".."` strings.
//! - MySQL `ANSI_QUOTES` (`ansi_quotes: true`): `".."` is a quoted identifier
//!   (doubled `"` only), not a string.
//! - Postgres `standard_conforming_strings = off` (`backslash_escapes: true`):
//!   `\` escapes the next character in plain `'..'` strings too (as in
//!   `E'..'`); bit-string `B'..'`, hex `X'..'` and Unicode `U&'..'` literals
//!   still take no backslash escapes. `ansi_quotes` is ignored: `".."` is
//!   always an identifier.

use super::SqlFlavor;

/// What a [`Token`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Keyword or unquoted identifier: an ASCII letter, `_` or any non-ASCII
    /// character, followed by those, ASCII digits and `$`. Compare keywords
    /// case-insensitively.
    Word,
    /// Numeric literal. MySQL: an ASCII digit followed by word characters
    /// (no `$`) and `.`. Postgres: `digits[.digits][e[+-]digits]`, ending at
    /// the first identifier character (which starts a [`TokenKind::Word`]).
    Number,
    /// Quoted identifier, quotes included: MySQL `` `x` ``, Postgres `"x"`.
    QuotedIdent,
    /// String literal, quotes (and Postgres `E` prefix / dollar tags) included:
    /// `'x'`, MySQL `"x"`, Postgres `E'x'`, `$$x$$`, `$tag$x$tag$`.
    StringLit,
    /// Comment the server ignores: `-- x`, MySQL `# x`, `/* x */`. Line
    /// comments stop before the line break.
    Comment,
    /// MySQL `/*! .. */` / `/*M! .. */`: looks like a comment but the server
    /// executes its content (mysqldump output is full of them).
    ExecutableComment,
    /// Run of ASCII whitespace (space, `\t`, `\n`, `\r`, `\x0b`, `\x0c`).
    Whitespace,
    /// Statement terminator: `;`, or the MySQL delimiter set by the last
    /// `DELIMITER` directive (then a plain `;` is [`TokenKind::Punct`]).
    Terminator,
    /// One ASCII punctuation / operator character.
    Punct,
    /// MySQL client directive `DELIMITER xx`, up to the end of its line
    /// (line break and trailing blanks excluded). Never sent to the server.
    DelimiterDirective,
    /// One character that fits nowhere else (an ASCII control character
    /// outside a string or comment).
    Other,
}

/// The server settings that change how a script is tokenized (see the
/// module docs). [`LexerMode::for_flavor`] gives each flavor's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LexerMode {
    /// `\` escapes the next character in plain string literals. MySQL:
    /// `sql_mode` lacks `NO_BACKSLASH_ESCAPES` (default true). Postgres:
    /// `standard_conforming_strings = off` (default false).
    pub backslash_escapes: bool,
    /// MySQL `sql_mode` has `ANSI_QUOTES`: `".."` is an identifier (default
    /// false). Ignored for Postgres.
    pub ansi_quotes: bool,
}

impl LexerMode {
    /// The mode of a server with default settings: MySQL reads `\` as an
    /// escape and `".."` as a string; Postgres has
    /// `standard_conforming_strings = on`.
    pub fn for_flavor(flavor: SqlFlavor) -> Self {
        match flavor {
            SqlFlavor::MySql => Self {
                backslash_escapes: true,
                ansi_quotes: false,
            },
            SqlFlavor::Postgres => Self {
                backslash_escapes: false,
                ansi_quotes: false,
            },
        }
    }
}

/// Whether the lexer can read statements sent in client character set
/// `charset` (as the server names it: MySQL `@@character_set_client`,
/// Postgres `client_encoding`). It cannot when a multibyte character of that
/// charset may end in the byte of `\` (0x5C) or `'` (0x27): the server then
/// sees that byte as part of the character, not as an escape or a quote, and
/// string boundaries move. Those are MySQL `big5`, `cp932`, `gbk`,
/// `gb18030`, `sjis`, and Postgres `SJIS`, `SHIFT_JIS_2004`, `BIG5`, `GBK`,
/// `UHC`, `GB18030`, `JOHAB` (with their aliases). Matching ignores case,
/// `_` and `-`.
pub fn client_charset_is_ascii_safe(flavor: SqlFlavor, charset: &str) -> bool {
    const MYSQL: &[&str] = &["big5", "cp932", "gbk", "gb18030", "sjis"];
    const POSTGRES: &[&str] = &[
        "sjis",
        "shiftjis",
        "shiftjis2004",
        "mskanji",
        "win932",
        "windows932",
        "big5",
        "win950",
        "windows950",
        "gbk",
        "win936",
        "windows936",
        "uhc",
        "win949",
        "windows949",
        "gb18030",
        "johab",
    ];
    let name: String = charset
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let unsafe_list = match flavor {
        SqlFlavor::MySql => MYSQL,
        SqlFlavor::Postgres => POSTGRES,
    };
    !unsafe_list.contains(&name.as_str())
}

/// One token: its kind and its byte span `start..end` in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    /// The token's source text. `src` must be the string that was tokenized.
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }
}

/// Iterator over the tokens of a script; see [`tokenize`].
#[derive(Debug, Clone)]
pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    flavor: SqlFlavor,
    mode: LexerMode,
    /// Active MySQL terminator; never empty.
    delimiter: &'a str,
    /// Only blanks seen since the start of the current line.
    at_line_start: bool,
    /// A token other than whitespace/comments was seen since the start or
    /// the last terminator / `DELIMITER` directive.
    statement_open: bool,
}

/// Tokenizes `src` as `flavor` with the flavor's default [`LexerMode`], in a
/// single pass. See the module docs for the rules and guarantees.
pub fn tokenize(src: &str, flavor: SqlFlavor) -> Lexer<'_> {
    tokenize_with(src, flavor, LexerMode::for_flavor(flavor))
}

/// Like [`tokenize`], with the server settings in `mode`.
pub fn tokenize_with(src: &str, flavor: SqlFlavor, mode: LexerMode) -> Lexer<'_> {
    Lexer {
        src,
        pos: 0,
        flavor,
        mode,
        delimiter: ";",
        at_line_start: true,
        statement_open: false,
    }
}

impl Iterator for Lexer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if self.pos >= self.src.len() {
            return None;
        }
        let start = self.pos;
        let kind = self.scan();
        debug_assert!(self.pos > start, "lexer must make progress");
        let token = Token {
            kind,
            start,
            end: self.pos,
        };
        if kind == TokenKind::Whitespace {
            if token.text(self.src).contains('\n') {
                self.at_line_start = true;
            }
        } else {
            self.at_line_start = false;
        }
        match kind {
            TokenKind::Whitespace | TokenKind::Comment => {}
            TokenKind::Terminator | TokenKind::DelimiterDirective => self.statement_open = false,
            _ => self.statement_open = true,
        }
        Some(token)
    }
}

/// Whitespace as both servers see it: ASCII space, `\t`, `\n`, `\r`, `\x0b`,
/// `\x0c` only. Unicode spaces (NBSP, BOM, ..) are identifier characters to
/// the server, so they are word characters here too.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Both servers treat every non-ASCII character as an identifier character
/// (Postgres: any byte >= 0x80; MySQL: U+0080 and up).
fn is_word_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || !c.is_ascii()
}

fn is_word_continue(c: char) -> bool {
    c == '$' || c.is_ascii_digit() || is_word_start(c)
}

/// Postgres dollar-quote tags follow identifier rules, without `$`.
fn is_tag_start(c: char) -> bool {
    is_word_start(c)
}

fn is_tag_continue(c: char) -> bool {
    c.is_ascii_digit() || is_word_start(c)
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn byte_at(&self, offset: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + offset).copied()
    }

    fn bump(&mut self) {
        if let Some(c) = self.peek() {
            self.pos += c.len_utf8();
        }
    }

    fn at_mysql_delimiter(&self) -> bool {
        self.flavor == SqlFlavor::MySql && self.rest().starts_with(self.delimiter)
    }

    /// Consumes chars while `pred` holds, stopping early at the MySQL
    /// terminator (which may follow a word directly, as in `END$$`).
    fn eat_while(&mut self, pred: fn(char) -> bool) {
        while let Some(c) = self.peek() {
            if !pred(c) || self.at_mysql_delimiter() {
                break;
            }
            self.pos += c.len_utf8();
        }
    }

    /// A line comment: MySQL's ends at `\n`, Postgres' at `\n` or `\r`
    /// (as each server's scanner does). The line break is not consumed.
    fn eat_line(&mut self) {
        let rest = self.rest();
        let len = match self.flavor {
            SqlFlavor::MySql => rest.find('\n'),
            SqlFlavor::Postgres => rest.find(['\n', '\r']),
        };
        self.pos += len.unwrap_or(rest.len());
    }

    fn scan(&mut self) -> TokenKind {
        let mysql = self.flavor == SqlFlavor::MySql;
        if mysql {
            if self.at_line_start && !self.statement_open && self.delimiter_directive() {
                return TokenKind::DelimiterDirective;
            }
            if self.at_mysql_delimiter() {
                self.pos += self.delimiter.len();
                return TokenKind::Terminator;
            }
        }
        let Some(c) = self.peek() else {
            return TokenKind::Other;
        };
        // A byte order mark at the very start is editor noise, not SQL.
        if self.pos == 0 && c == '\u{FEFF}' {
            self.pos += c.len_utf8();
            return TokenKind::Whitespace;
        }
        let next = self.byte_at(1);
        match c {
            ';' if !mysql => {
                self.pos += 1;
                TokenKind::Terminator
            }
            c if is_blank(c) => {
                self.eat_while(is_blank);
                TokenKind::Whitespace
            }
            '\'' => {
                self.quoted(b'\'', self.mode.backslash_escapes);
                TokenKind::StringLit
            }
            '"' if mysql && !self.mode.ansi_quotes => {
                self.quoted(b'"', self.mode.backslash_escapes);
                TokenKind::StringLit
            }
            '"' => {
                self.quoted(b'"', false);
                TokenKind::QuotedIdent
            }
            '`' if mysql => {
                self.quoted(b'`', false);
                TokenKind::QuotedIdent
            }
            'E' | 'e' if !mysql && next == Some(b'\'') => {
                self.pos += 1;
                self.quoted(b'\'', true);
                TokenKind::StringLit
            }
            // With `standard_conforming_strings = off` a plain '..' takes
            // backslash escapes, but these literals never do.
            'B' | 'b' | 'X' | 'x'
                if !mysql && self.mode.backslash_escapes && next == Some(b'\'') =>
            {
                self.pos += 1;
                self.quoted(b'\'', false);
                TokenKind::StringLit
            }
            'U' | 'u'
                if !mysql
                    && self.mode.backslash_escapes
                    && next == Some(b'&')
                    && self.byte_at(2) == Some(b'\'') =>
            {
                self.pos += 2;
                self.quoted(b'\'', false);
                TokenKind::StringLit
            }
            '-' if next == Some(b'-') && (!mysql || self.mysql_dash_comment()) => {
                self.eat_line();
                TokenKind::Comment
            }
            '#' if mysql => {
                self.eat_line();
                TokenKind::Comment
            }
            '/' if next == Some(b'*') => self.block_comment(),
            '$' if !mysql && self.dollar_quote() => TokenKind::StringLit,
            '0'..='9' if mysql => {
                // MySQL identifiers may start with a digit (`1a`), so the
                // whole run is one token.
                self.pos += 1;
                self.eat_while(|c| c == '.' || (c != '$' && is_word_continue(c)));
                TokenKind::Number
            }
            '0'..='9' => {
                self.pg_number();
                TokenKind::Number
            }
            c if is_word_start(c) => {
                self.pos += c.len_utf8();
                self.eat_while(is_word_continue);
                TokenKind::Word
            }
            c if c.is_ascii_punctuation() => {
                self.pos += 1;
                TokenKind::Punct
            }
            _ => {
                self.bump();
                TokenKind::Other
            }
        }
    }

    /// Postgres number: `digits[.digits][e[+-]digits]`. It ends at the first
    /// identifier character, which then starts a word (PG 12–14 read `1a$b$`
    /// as `1` and the identifier `a$b$`; newer servers reject it). PG 16 `_`
    /// separators and hex/octal/binary prefixes are deliberately not read:
    /// `1_000$a$` lexes as `1` + `_000$a$` and `0x1a$b$` as `0` + `x1a$b$`,
    /// as older servers do; that reading exposes every `;` under either
    /// server version.
    fn pg_number(&mut self) {
        let digits = |l: &mut Self| {
            while l.byte_at(0).is_some_and(|b| b.is_ascii_digit()) {
                l.pos += 1;
            }
        };
        digits(self);
        if self.byte_at(0) == Some(b'.') && self.byte_at(1) != Some(b'.') {
            self.pos += 1;
            digits(self);
        }
        if matches!(self.byte_at(0), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(self.byte_at(1), Some(b'+' | b'-')));
            if self.byte_at(1 + sign).is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1 + sign;
                digits(self);
            }
        }
    }

    /// MySQL only treats `--` as a comment when followed by whitespace, a
    /// control character or the end of input.
    fn mysql_dash_comment(&self) -> bool {
        self.byte_at(2)
            .is_none_or(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    }

    /// Consumes a quoted run starting at the opening `quote`. A doubled quote
    /// is a literal quote; with `backslash`, `\` escapes the next char.
    /// Unterminated runs end at the end of input.
    fn quoted(&mut self, quote: u8, backslash: bool) {
        self.pos += 1;
        while let Some(b) = self.byte_at(0) {
            if backslash && b == b'\\' {
                self.pos += 1;
                self.bump();
            } else if b == quote {
                self.pos += 1;
                if self.byte_at(0) != Some(quote) {
                    return;
                }
                self.pos += 1;
            } else {
                self.bump();
            }
        }
    }

    /// `/* .. */`, nesting in Postgres. Unterminated comments end at the end
    /// of input.
    fn block_comment(&mut self) -> TokenKind {
        let mysql = self.flavor == SqlFlavor::MySql;
        let executable =
            mysql && (self.rest().starts_with("/*!") || self.rest().starts_with("/*M!"));
        self.pos += 2;
        let mut depth = 1usize;
        while depth > 0 {
            let rest = self.rest();
            if rest.is_empty() {
                break;
            }
            if rest.starts_with("*/") {
                self.pos += 2;
                depth -= 1;
            } else if !mysql && rest.starts_with("/*") {
                self.pos += 2;
                depth += 1;
            } else {
                self.bump();
            }
        }
        if executable {
            TokenKind::ExecutableComment
        } else {
            TokenKind::Comment
        }
    }

    /// Postgres `$tag$ .. $tag$` (tag empty or an identifier without `$`).
    /// Returns false, consuming nothing, if no valid opening tag starts here.
    fn dollar_quote(&mut self) -> bool {
        let rest = self.rest();
        let Some(close) = rest[1..].find('$') else {
            return false;
        };
        let tag = &rest[1..=close];
        let mut chars = tag.chars();
        let valid = chars
            .next()
            .is_none_or(|c| is_tag_start(c) && chars.all(is_tag_continue));
        if !valid {
            return false;
        }
        let opener = &rest[..close + 2];
        let body = &rest[opener.len()..];
        let len = match body.find(opener) {
            Some(i) => opener.len() + i + opener.len(),
            None => rest.len(),
        };
        self.pos += len;
        true
    }

    /// MySQL `DELIMITER xx` at the start of a line, outside any open
    /// statement (the caller checks both). On a match consumes the
    /// directive (up to the end of the line, trailing blanks excluded), makes
    /// `xx` the terminator and returns true; otherwise consumes nothing.
    fn delimiter_directive(&mut self) -> bool {
        const KEYWORD: &str = "delimiter";
        let rest = self.rest();
        let Some(head) = rest.get(..KEYWORD.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(KEYWORD) {
            return false;
        }
        let after = &rest[KEYWORD.len()..];
        let arg = after.trim_start_matches([' ', '\t']);
        if arg.len() == after.len() {
            return false;
        }
        let arg_len = arg.find(is_blank).unwrap_or(arg.len());
        if arg_len == 0 {
            return false;
        }
        let arg_start = rest.len() - arg.len();
        let line_len = rest.find('\n').unwrap_or(rest.len());
        let directive = rest[..line_len].trim_end_matches(is_blank);
        self.delimiter = &rest[arg_start..arg_start + arg_len];
        self.pos += directive.len();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::TokenKind::*;
    use super::*;
    use proptest::prelude::*;

    /// Tokens of `src` as `(kind, text)`, whitespace dropped.
    fn toks(src: &str, flavor: SqlFlavor) -> Vec<(TokenKind, &str)> {
        tokenize(src, flavor)
            .filter(|t| t.kind != Whitespace)
            .map(|t| (t.kind, t.text(src)))
            .collect()
    }

    #[test]
    fn lex_mysql_quotes_and_comments() {
        let src = "SELECT `a``b`, 'it''s', \"x\\\"y\", 1.5 -- c\n# h\n/* b */ /*!40101 SET x=1 */;";
        assert_eq!(
            toks(src, SqlFlavor::MySql),
            vec![
                (Word, "SELECT"),
                (QuotedIdent, "`a``b`"),
                (Punct, ","),
                (StringLit, "'it''s'"),
                (Punct, ","),
                (StringLit, "\"x\\\"y\""),
                (Punct, ","),
                (Number, "1.5"),
                (Comment, "-- c"),
                (Comment, "# h"),
                (Comment, "/* b */"),
                (ExecutableComment, "/*!40101 SET x=1 */"),
                (Terminator, ";"),
            ]
        );
    }

    #[test]
    fn lex_mysql_double_dash_needs_whitespace() {
        // `1--1` is arithmetic in MySQL, not a comment.
        assert_eq!(
            toks("SELECT 1--1;", SqlFlavor::MySql),
            vec![
                (Word, "SELECT"),
                (Number, "1"),
                (Punct, "-"),
                (Punct, "-"),
                (Number, "1"),
                (Terminator, ";"),
            ]
        );
        assert_eq!(toks("--", SqlFlavor::MySql), vec![(Comment, "--")]);
    }

    #[test]
    fn lex_pg_quotes_comments_and_dollar() {
        let src =
            "SELECT \"a\"\"b\", 'c:\\', E'x\\'y', $t$ ; $$ $t$, $1, a$b --c\n/* x /* y */ z */;";
        assert_eq!(
            toks(src, SqlFlavor::Postgres),
            vec![
                (Word, "SELECT"),
                (QuotedIdent, "\"a\"\"b\""),
                (Punct, ","),
                (StringLit, "'c:\\'"),
                (Punct, ","),
                (StringLit, "E'x\\'y'"),
                (Punct, ","),
                (StringLit, "$t$ ; $$ $t$"),
                (Punct, ","),
                (Punct, "$"),
                (Number, "1"),
                (Punct, ","),
                (Word, "a$b"),
                (Comment, "--c"),
                (Comment, "/* x /* y */ z */"),
                (Terminator, ";"),
            ]
        );
    }

    #[test]
    fn lex_pg_hash_is_an_operator() {
        assert_eq!(
            toks("SELECT 1 # 2", SqlFlavor::Postgres),
            vec![(Word, "SELECT"), (Number, "1"), (Punct, "#"), (Number, "2")]
        );
    }

    #[test]
    fn lex_mysql_delimiter_directive_changes_terminator() {
        let src = "  delimiter $$\nSELECT 1; SELECT 2$$\nDELIMITER ;\nSELECT 3;";
        assert_eq!(
            toks(src, SqlFlavor::MySql),
            vec![
                (DelimiterDirective, "delimiter $$"),
                (Word, "SELECT"),
                (Number, "1"),
                (Punct, ";"),
                (Word, "SELECT"),
                (Number, "2"),
                (Terminator, "$$"),
                (DelimiterDirective, "DELIMITER ;"),
                (Word, "SELECT"),
                (Number, "3"),
                (Terminator, ";"),
            ]
        );
    }

    #[test]
    fn lex_mysql_delimiter_only_at_line_start() {
        // Mid-line: plain words.
        assert_eq!(
            toks("SELECT 1; DELIMITER $$", SqlFlavor::MySql)[3..],
            [(Word, "DELIMITER"), (Punct, "$"), (Punct, "$")]
        );
        // A column called `delimiter` at the start of a line is not a directive.
        assert_eq!(
            toks("SELECT\ndelimiter, x FROM t", SqlFlavor::MySql)[..3],
            [(Word, "SELECT"), (Word, "delimiter"), (Punct, ",")]
        );
        // After a terminator a new line may hold a directive again.
        assert_eq!(
            toks("SELECT 1;\nDELIMITER $$", SqlFlavor::MySql)[3],
            (DelimiterDirective, "DELIMITER $$")
        );
        // Comments do not open a statement.
        assert_eq!(
            toks("-- c\n/* d */\nDELIMITER $$", SqlFlavor::MySql)[2],
            (DelimiterDirective, "DELIMITER $$")
        );
        // Postgres has no DELIMITER directive.
        assert_eq!(
            toks("DELIMITER $$", SqlFlavor::Postgres)[0],
            (Word, "DELIMITER")
        );
    }

    #[test]
    fn delimiter_word_inside_open_statement_is_not_directive() {
        let src = "SELECT id,\n       delimiter AS d\nFROM t;";
        let kinds = toks(src, SqlFlavor::MySql);
        assert!(kinds.iter().all(|(k, _)| *k != DelimiterDirective));
        assert_eq!(kinds[3], (Word, "delimiter"));
        assert_eq!(kinds.last(), Some(&(Terminator, ";")));
    }

    #[test]
    fn lex_unterminated_constructs_run_to_end() {
        assert_eq!(toks("'abc", SqlFlavor::MySql), vec![(StringLit, "'abc")]);
        assert_eq!(toks("/* abc", SqlFlavor::MySql), vec![(Comment, "/* abc")]);
        assert_eq!(
            toks("$x$ abc $x", SqlFlavor::Postgres),
            vec![(StringLit, "$x$ abc $x")]
        );
        assert_eq!(
            toks("/* /* */", SqlFlavor::Postgres),
            vec![(Comment, "/* /* */")]
        );
    }

    #[test]
    fn lex_unicode_words_and_other() {
        for flavor in [SqlFlavor::Postgres, SqlFlavor::MySql] {
            assert_eq!(
                toks("SELECT đơn_hàng 🐔 \u{1}", flavor),
                vec![
                    (Word, "SELECT"),
                    (Word, "đơn_hàng"),
                    (Word, "🐔"),
                    (Other, "\u{1}")
                ]
            );
        }
    }

    #[test]
    fn lex_only_ascii_whitespace_is_blank() {
        for flavor in [SqlFlavor::Postgres, SqlFlavor::MySql] {
            // NBSP, BOM and ideographic space are identifier characters.
            assert_eq!(
                toks("a\u{A0}b \u{FEFF}c \u{3000}", flavor),
                vec![(Word, "a\u{A0}b"), (Word, "\u{FEFF}c"), (Word, "\u{3000}")]
            );
            let blanks: Vec<_> = tokenize(" \t\n\r\x0b\x0c", flavor).collect();
            assert_eq!(blanks.len(), 1);
            assert_eq!(blanks[0].kind, Whitespace);
        }
    }

    #[test]
    fn lex_non_ascii_never_opens_a_postgres_dollar_quote() {
        // The server reads `€$a$` / `\u{A0}$a$` as one identifier.
        for ident in ["€$a$", "\u{A0}$a$", "đ$a$"] {
            let src = format!("SELECT 1 AS {ident}; DROP TABLE t");
            let kinds = toks(&src, SqlFlavor::Postgres);
            assert!(kinds.contains(&(Word, ident)), "{kinds:?}");
            assert!(kinds.contains(&(Terminator, ";")), "{kinds:?}");
        }
        // Tags may hold non-ASCII letters, like identifiers.
        assert_eq!(
            toks("$đ$ x $đ$", SqlFlavor::Postgres),
            vec![(StringLit, "$đ$ x $đ$")]
        );
    }

    #[test]
    fn lex_leading_bom_is_whitespace_only_at_the_start() {
        for flavor in [SqlFlavor::Postgres, SqlFlavor::MySql] {
            assert_eq!(
                toks("\u{FEFF}SELECT a\u{FEFF}", flavor),
                vec![(Word, "SELECT"), (Word, "a\u{FEFF}")]
            );
        }
    }

    #[test]
    fn lex_pg_number_ends_at_identifier_chars() {
        let pg = SqlFlavor::Postgres;
        assert_eq!(toks("1a$b$", pg), vec![(Number, "1"), (Word, "a$b$")]);
        assert_eq!(toks("1€$a$", pg), vec![(Number, "1"), (Word, "€$a$")]);
        assert_eq!(toks("1.x$a$", pg), vec![(Number, "1."), (Word, "x$a$")]);
        assert_eq!(toks("1e$a$", pg), vec![(Number, "1"), (Word, "e$a$")]);
        assert_eq!(toks("0x1a$b$", pg), vec![(Number, "0"), (Word, "x1a$b$")]);
        assert_eq!(
            toks("1.5e-3 2E+4 3.", pg),
            vec![(Number, "1.5e-3"), (Number, "2E+4"), (Number, "3.")]
        );
        // `_` separators (PG 16) are not read: PG 12–15 see `1` + `_000$a$`.
        assert_eq!(toks("1_000$a$", pg), vec![(Number, "1"), (Word, "_000$a$")]);
        assert_eq!(toks("1_$a$", pg), vec![(Number, "1"), (Word, "_$a$")]);
        assert_eq!(toks("1.5_0$a$", pg), vec![(Number, "1.5"), (Word, "_0$a$")]);
        assert_eq!(toks("1e5_$a$", pg), vec![(Number, "1e5"), (Word, "_$a$")]);
        // MySQL keeps digit-led identifiers in one token.
        assert_eq!(toks("1a", SqlFlavor::MySql), vec![(Number, "1a")]);
    }

    #[test]
    fn lex_line_comment_ends_like_the_server() {
        // Postgres: `--` ends at `\r` as well as `\n`.
        assert_eq!(
            toks("SELECT 1 -- x\r; DROP TABLE t", SqlFlavor::Postgres),
            vec![
                (Word, "SELECT"),
                (Number, "1"),
                (Comment, "-- x"),
                (Terminator, ";"),
                (Word, "DROP"),
                (Word, "TABLE"),
                (Word, "t"),
            ]
        );
        // MySQL: `-- ` / `#` end at `\n` only.
        assert_eq!(
            toks("SELECT 1 -- x\r; DROP TABLE t", SqlFlavor::MySql),
            vec![
                (Word, "SELECT"),
                (Number, "1"),
                (Comment, "-- x\r; DROP TABLE t")
            ]
        );
        assert_eq!(
            toks("SELECT 1 # x\r; DROP TABLE t\n;", SqlFlavor::MySql),
            vec![
                (Word, "SELECT"),
                (Number, "1"),
                (Comment, "# x\r; DROP TABLE t"),
                (Terminator, ";"),
            ]
        );
        // MySQL `--` followed by NBSP is not a comment.
        assert_eq!(
            toks("SELECT 1 --\u{A0}; DELETE FROM t", SqlFlavor::MySql),
            vec![
                (Word, "SELECT"),
                (Number, "1"),
                (Punct, "-"),
                (Punct, "-"),
                (Word, "\u{A0}"),
                (Terminator, ";"),
                (Word, "DELETE"),
                (Word, "FROM"),
                (Word, "t"),
            ]
        );
    }

    proptest! {
        /// Tokens are non-empty, contiguous, on char boundaries and cover the
        /// whole input, for any input.
        #[test]
        fn proptest_tokens_tile_the_input(
            s in prop_oneof![
                any::<String>(),
                "(DELIMITER |delimiter )?[a-zE$;'\"`#/*\\\\\\- \n\r\t🐔đ]{0,40}",
            ],
            pg in any::<bool>(),
        ) {
            let flavor = if pg { SqlFlavor::Postgres } else { SqlFlavor::MySql };
            let mut pos = 0;
            for t in tokenize(&s, flavor) {
                prop_assert_eq!(t.start, pos);
                prop_assert!(t.end > t.start);
                prop_assert!(s.is_char_boundary(t.end));
                pos = t.end;
            }
            prop_assert_eq!(pos, s.len());
        }
    }
}
