//! Expression text: does it stay inside its parentheses, which names it
//! mentions, whether it may be volatile.

/// A token of an expression, as far as the checks here need one.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Token {
    /// An unquoted name or keyword, as written.
    Word(String),
    /// A double-quoted name, unescaped.
    Quoted(String),
    Punct(char),
    /// A string, number or other constant.
    Constant,
}

/// The tokens of `sql`, or `None` when it would not stay inside one pair of
/// parentheses: a comment (it would hide the closing one), a `;`, an
/// unclosed string, quoted name or dollar quote, or parentheses that do not
/// balance. `E'..'` strings take backslash escapes, other strings do not
/// (`standard_conforming_strings` on).
pub(super) fn tokens(sql: &str) -> Option<Vec<Token>> {
    let chars: Vec<char> = sql.chars().collect();
    let at = |i: usize| chars.get(i).copied();
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while let Some(c) = at(i) {
        match c {
            c if c.is_whitespace() => i += 1,
            '-' if at(i + 1) == Some('-') => return None,
            '/' if at(i + 1) == Some('*') => return None,
            ';' => return None,
            '\'' => {
                i = string_end(&chars, i + 1, false)?;
                out.push(Token::Constant);
            }
            '"' => {
                let mut name = String::new();
                i += 1;
                loop {
                    match at(i)? {
                        '"' if at(i + 1) == Some('"') => {
                            name.push('"');
                            i += 2;
                        }
                        '"' => break,
                        ch => {
                            name.push(ch);
                            i += 1;
                        }
                    }
                }
                i += 1;
                out.push(Token::Quoted(name));
            }
            '$' if !at(i + 1).is_some_and(|c| c.is_ascii_digit()) => {
                let mut end = i + 1;
                while at(end).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    end += 1;
                }
                if at(end) != Some('$') {
                    return None;
                }
                let tag: Vec<char> = chars[i..=end].to_vec();
                let body = end + 1;
                let close = (body..chars.len()).find(|&j| chars[j..].starts_with(&tag))?;
                i = close + tag.len();
                out.push(Token::Constant);
            }
            '(' => {
                depth += 1;
                out.push(Token::Punct('('));
                i += 1;
            }
            ')' => {
                depth = depth.checked_sub(1)?;
                out.push(Token::Punct(')'));
                i += 1;
            }
            c if c.is_ascii_digit() => {
                while at(i).is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_') {
                    i += 1;
                }
                out.push(Token::Constant);
            }
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while at(i).is_some_and(is_word) {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                if at(i) == Some('\'') {
                    // E'..', B'..', X'..', N'..'.
                    i = string_end(&chars, i + 1, word.eq_ignore_ascii_case("e"))?;
                    out.push(Token::Constant);
                } else {
                    out.push(Token::Word(word));
                }
            }
            c => {
                out.push(Token::Punct(c));
                i += 1;
            }
        }
    }
    (depth == 0).then_some(out)
}

/// The index after the quote that closes a string whose body starts at `i`.
pub(super) fn string_end(chars: &[char], mut i: usize, escapes: bool) -> Option<usize> {
    loop {
        match *chars.get(i)? {
            '\\' if escapes => i += 2,
            '\'' if chars.get(i + 1) == Some(&'\'') => i += 2,
            '\'' => return Some(i + 1),
            _ => i += 1,
        }
    }
}

/// Whether `sql` stays one expression inside the parentheses it is written
/// in.
pub(super) fn fits(sql: &str) -> bool {
    tokens(sql).is_some()
}

/// Whether `sql` names one of `names` (unquoted, as Postgres folds ASCII
/// letters, or quoted) or `table` (a whole-row reference). Text that does
/// not read as an expression counts as naming everything.
pub(super) fn mentions(sql: &str, names: &[&str], table: &str) -> bool {
    let Some(tokens) = tokens(sql) else {
        return true;
    };
    tokens.iter().any(|t| match t {
        Token::Word(w) => {
            let w = w.to_ascii_lowercase();
            names.contains(&w.as_str()) || w == table
        }
        Token::Quoted(q) => names.contains(&q.as_str()) || q == table,
        _ => false,
    })
}

/// Calls whose value does not change from row to row within a statement
/// (immutable or stable functions), which an added column's default may
/// use without a rewrite: Postgres stores the value once (probed: `now()`
/// is instant, `random()` rewrites). Also the SQL forms written like calls
/// and the type names a cast writes with a modifier (`numeric(10,2)`).
pub(super) const STABLE_CALLS: &[&str] = &[
    "now",
    "transaction_timestamp",
    "statement_timestamp",
    "current_timestamp",
    "current_time",
    "localtime",
    "localtimestamp",
    "date_trunc",
    "date_part",
    "extract",
    "make_date",
    "make_time",
    "make_timestamp",
    "make_timestamptz",
    "make_interval",
    "to_char",
    "to_date",
    "to_timestamp",
    "to_number",
    "timezone",
    "lower",
    "upper",
    "btrim",
    "ltrim",
    "rtrim",
    "trim",
    "substring",
    "substr",
    "replace",
    "concat",
    "length",
    "lpad",
    "rpad",
    "abs",
    "round",
    "floor",
    "ceil",
    "ceiling",
    "trunc",
    "coalesce",
    "nullif",
    "greatest",
    "least",
    "cast",
    "row",
    "jsonb_build_object",
    "json_build_object",
    "jsonb_build_array",
    "json_build_array",
    "numeric",
    "decimal",
    "varchar",
    "char",
    "character",
    "varying",
    "bpchar",
    "bit",
    "varbit",
    "timestamp",
    "timestamptz",
    "time",
    "timetz",
    "interval",
    "float",
];

/// Whether a default may call a function not known to be stable
/// ([`STABLE_CALLS`]): `nextval`, `random`, `gen_random_uuid`, any user
/// function or one named with a schema other than `pg_catalog`.
pub(super) fn may_be_volatile(sql: &str) -> bool {
    let Some(tokens) = tokens(sql) else {
        return true;
    };
    let stable = |name: &str| STABLE_CALLS.contains(&name);
    (0..tokens.len().saturating_sub(1)).any(|k| {
        if tokens[k + 1] != Token::Punct('(') {
            return false;
        }
        let name = match &tokens[k] {
            Token::Word(w) => w.to_ascii_lowercase(),
            Token::Quoted(q) => q.clone(),
            _ => return false,
        };
        let schema = k
            .checked_sub(2)
            .filter(|&j| tokens[j + 1] == Token::Punct('.'))
            .map(|j| &tokens[j]);
        match schema {
            None => !stable(&name),
            Some(Token::Word(s)) if s.eq_ignore_ascii_case("pg_catalog") => !stable(&name),
            Some(_) => true,
        }
    })
}
