//! Shell-JSON: the text users type into the filter, projection, sort,
//! pipeline and document editors, and the text the app shows back.
//!
//! [`parse`] accepts Extended JSON v2 (canonical and relaxed) plus what users
//! paste from Compass and mongosh: unquoted keys (`[A-Za-z_$][A-Za-z0-9_$]*`),
//! single-quoted strings, trailing commas, `//` and `/* */` comments,
//! regular-expression literals and the mongosh constructors (`ObjectId("…")`,
//! `ISODate("…")`, `new Date(…)`, `NumberLong(…)`, `NumberInt(…)`,
//! `NumberDecimal(…)`, `UUID("…")`, `BinData(…)`, `Timestamp(…)`, `MinKey()`,
//! `MaxKey()`, and mongosh's `Long`, `Int32` and `Decimal128` spellings). It
//! is data only: nothing is evaluated, and anything outside that grammar is
//! `mongo.json_invalid` with the 1-based line and column (in characters).
//!
//! [`format`] is its inverse: every BSON value prints in a form [`parse`]
//! reads back to the same BSON, constructor forms where mongosh has one and
//! canonical Extended JSON objects otherwise (NaN and infinite doubles,
//! dates outside years 0–9999, symbols, code, undefined, DB pointers, regular
//! expressions a `/…/` literal cannot spell).
//!
//! A document whose own keys are Extended JSON wrapper keys (`$oid`,
//! `$numberLong`, …) reads as that wrapper, as in every Extended JSON reader.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bson::oid::ObjectId;
use bson::spec::BinarySubtype;
use bson::{Binary, Bson, Decimal128, Document, Regex, Timestamp, doc};
use chrono::{DateTime, Datelike as _, NaiveDate, NaiveDateTime};
use nc_core::document::JsonInput;
use nc_core::{NcError, NcResult, codes};
use serde_json::Value as Json;

/// Deepest nesting of documents, arrays and constructor arguments `parse`
/// accepts. MongoDB stores at most 100 levels, so every stored document fits;
/// the limit keeps hostile text from exhausting the stack.
pub const MAX_DEPTH: usize = 128;

/// The keys that make an object an Extended JSON wrapper (the ones the bson
/// crate's Extended JSON reader recognises).
const WRAPPER_KEYS: [&str; 16] = [
    "$oid",
    "$symbol",
    "$regularExpression",
    "$numberInt",
    "$numberLong",
    "$numberDouble",
    "$numberDecimal",
    "$binary",
    "$uuid",
    "$code",
    "$timestamp",
    "$date",
    "$minKey",
    "$maxKey",
    "$dbPointer",
    "$undefined",
];

/// Parses `text` as `what`: `Filter`, `Projection`, `Sort`, `Document` and
/// `IndexKeys` must be a document (empty text is `{}`); `Pipeline` an array
/// of documents; `Documents` an array of documents or one document (always
/// returned as an array); `Value` anything.
pub fn parse(text: &str, what: JsonInput) -> NcResult<Bson> {
    let mut p = Parser::new(text, what);
    p.skip_blank()?;
    if p.peek().is_none() {
        return match what {
            JsonInput::Filter
            | JsonInput::Projection
            | JsonInput::Sort
            | JsonInput::Document
            | JsonInput::IndexKeys => Ok(Bson::Document(Document::new())),
            _ => Err(p.error_here("expected a value")),
        };
    }
    let top = p.value(0)?;
    p.skip_blank()?;
    if p.peek().is_some() {
        return Err(p.error_here("unexpected text after the value"));
    }
    match what {
        JsonInput::Filter
        | JsonInput::Projection
        | JsonInput::Sort
        | JsonInput::Document
        | JsonInput::IndexKeys => p.document(top),
        JsonInput::Pipeline | JsonInput::Documents => match top.node {
            Node::Array(items) => items
                .into_iter()
                .map(|item| p.document(item))
                .collect::<NcResult<Vec<_>>>()
                .map(Bson::Array),
            _ if what == JsonInput::Documents => Ok(Bson::Array(vec![p.document(top)?])),
            _ => Err(p.error_at(top.at, "expected an array of stages")),
        },
        JsonInput::Value => p.convert(top),
    }
}

/// Formats `v` as shell-JSON that [`parse`] reads back to the same BSON
/// (see the module docs). `pretty` puts each field and element on its own
/// line, indented by two spaces; otherwise everything is on one line.
pub fn format(v: &Bson, pretty: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, v, pretty.then_some(0));
    out
}

/// Canonical Extended JSON v2 of `d`.
pub fn to_canonical(d: &Bson) -> Json {
    d.clone().into_canonical_extjson()
}

/// The BSON of a canonical (or relaxed) Extended JSON value;
/// `mongo.json_invalid` (`what` = `value`, line and column 1) when it is not
/// valid Extended JSON.
pub fn from_canonical(v: &Json) -> NcResult<Bson> {
    Bson::try_from(v.clone()).map_err(|e| {
        invalid(JsonInput::Value, Pos { line: 1, column: 1 })
            .with_detail(format!("invalid Extended JSON: {e}"))
    })
}

/// Whether `v` survives [`format`] then [`parse`] unchanged: same types,
/// values and field order. NaN doubles and NaN Decimal128s of any sign or
/// payload count as equal (only their bits differ, not their value).
///
/// It is false for the documents shell-JSON cannot spell: a sub-document
/// shaped exactly like an Extended JSON wrapper (`{"$oid": "…"}`,
/// `{"$numberLong": "5"}`, `{"$date": …}`) reads back as that type, and one
/// with a wrapper key beside other keys does not read back at all (or not
/// as itself). The driver's `ReplaceById` reads the stored document raw and
/// refuses to replace one for which this is false
/// (`mongo.document_not_editable`), so an unchanged save can never alter
/// it; the editor saves changed fields with `SetFields`, which never
/// rewrites the fields it does not name. The canonical Extended JSON the
/// driver streams cannot tell such a sub-document from the wrapped value,
/// so this check belongs on the BSON, in the driver.
pub fn round_trips(v: &Bson) -> bool {
    parse(&format(v, true), JsonInput::Value).is_ok_and(|back| same_value(v, &back))
}

/// Exact equality of BSON values, except that all NaNs are equal.
fn same_value(a: &Bson, b: &Bson) -> bool {
    match (a, b) {
        (Bson::Double(x), Bson::Double(y)) => {
            (x.is_nan() && y.is_nan()) || x.to_bits() == y.to_bits()
        }
        (Bson::Decimal128(x), Bson::Decimal128(y)) => {
            (decimal_is_nan(x) && decimal_is_nan(y)) || x.bytes() == y.bytes()
        }
        (Bson::Array(x), Bson::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_value(x, y))
        }
        (Bson::Document(x), Bson::Document(y)) => same_document(x, y),
        (Bson::JavaScriptCodeWithScope(x), Bson::JavaScriptCodeWithScope(y)) => {
            x.code == y.code && same_document(&x.scope, &y.scope)
        }
        // The remaining variants hold no floats or documents, so the derived
        // equality is exact (and it never equates different variants).
        _ => a == b,
    }
}

/// Field order matters (`Document`'s own equality ignores it).
fn same_document(a: &Document, b: &Document) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((ka, va), (kb, vb))| ka == kb && same_value(va, vb))
}

/// A Decimal128 NaN (quiet or signalling, any sign): combination bits 11111.
fn decimal_is_nan(d: &Decimal128) -> bool {
    // Little-endian: the sign and combination field are in the last byte.
    d.bytes()[15] & 0x7c == 0x7c
}

// ---------------------------------------------------------------------------
// Parser

#[derive(Debug, Clone, Copy)]
struct Pos {
    line: usize,
    column: usize,
}

/// A parsed value before it becomes BSON: objects stay field lists so an
/// Extended JSON wrapper can be read as a whole.
enum Node {
    Null,
    Bool(bool),
    /// The literal's text, typed when converted (`Int32`, `Int64`, `Double`).
    Number(String),
    String(String),
    Array(Vec<Spanned>),
    Object(Vec<(String, Spanned)>),
    /// A constructor or regular-expression literal.
    Typed(Bson),
}

struct Spanned {
    at: Pos,
    node: Node,
}

fn invalid(what: JsonInput, at: Pos) -> NcError {
    NcError::new(codes::MONGO_JSON_INVALID)
        .with_param("what", what_name(what))
        .with_param("line", at.line)
        .with_param("column", at.column)
}

fn what_name(what: JsonInput) -> &'static str {
    match what {
        JsonInput::Filter => "filter",
        JsonInput::Projection => "projection",
        JsonInput::Sort => "sort",
        JsonInput::Pipeline => "pipeline",
        JsonInput::Document => "document",
        JsonInput::Documents => "documents",
        JsonInput::IndexKeys => "index_keys",
        JsonInput::Value => "value",
    }
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_integer_literal(text: &str) -> bool {
    !text.contains(['.', 'e', 'E'])
}

/// An integer literal is `Int32` when it fits, else `Int64`, else (beyond
/// `i64`) a `Double`, like any literal with a fraction or exponent.
fn number_bson(text: &str) -> Bson {
    if is_integer_literal(text)
        && let Ok(i) = text.parse::<i64>()
    {
        return i32::try_from(i).map_or(Bson::Int64(i), Bson::Int32);
    }
    // The grammar only lets valid float literals through.
    Bson::Double(text.parse().unwrap_or(f64::NAN))
}

struct Parser {
    chars: Vec<char>,
    i: usize,
    line: usize,
    column: usize,
    what: JsonInput,
}

impl Parser {
    fn new(text: &str, what: JsonInput) -> Self {
        Self {
            chars: text.chars().collect(),
            i: 0,
            line: 1,
            column: 1,
            what,
        }
    }

    fn pos(&self) -> Pos {
        Pos {
            line: self.line,
            column: self.column,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.i).copied()
    }

    fn peek_second(&self) -> Option<char> {
        self.chars.get(self.i + 1).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn error_at(&self, at: Pos, detail: &str) -> NcError {
        invalid(self.what, at).with_detail(detail)
    }

    fn error_here(&self, detail: &str) -> NcError {
        self.error_at(self.pos(), detail)
    }

    fn expect(&mut self, c: char, detail: &str) -> NcResult<()> {
        if self.peek() == Some(c) {
            self.bump();
            Ok(())
        } else {
            Err(self.error_here(detail))
        }
    }

    /// Skips whitespace and comments.
    fn skip_blank(&mut self) -> NcResult<()> {
        loop {
            match (self.peek(), self.peek_second()) {
                (Some(c), _) if c.is_whitespace() || c == '\u{feff}' => {
                    self.bump();
                }
                (Some('/'), Some('/')) => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.bump();
                    }
                }
                (Some('/'), Some('*')) => {
                    let at = self.pos();
                    self.bump();
                    self.bump();
                    loop {
                        match (self.peek(), self.peek_second()) {
                            (Some('*'), Some('/')) => break,
                            (Some(_), _) => {
                                self.bump();
                            }
                            (None, _) => return Err(self.error_at(at, "unterminated comment")),
                        }
                    }
                    self.bump();
                    self.bump();
                }
                _ => return Ok(()),
            }
        }
    }

    /// One value; `depth` counts the enclosing documents, arrays and
    /// constructor argument lists.
    fn value(&mut self, depth: usize) -> NcResult<Spanned> {
        let at = self.pos();
        let node = match self.peek() {
            None => return Err(self.error_here("unexpected end of text")),
            Some('{') => self.object(depth)?,
            Some('[') => self.array(depth)?,
            Some(q @ ('"' | '\'')) => Node::String(self.string(q)?),
            Some('-' | '0'..='9') => Node::Number(self.number()?),
            Some('/') => Node::Typed(self.regex()?),
            Some(c) if is_ident_start(c) => self.word(depth)?,
            Some(_) => return Err(self.error_here("unexpected character")),
        };
        Ok(Spanned { at, node })
    }

    fn enter(&self, depth: usize) -> NcResult<()> {
        if depth >= MAX_DEPTH {
            Err(self.error_here("nested too deeply"))
        } else {
            Ok(())
        }
    }

    fn object(&mut self, depth: usize) -> NcResult<Node> {
        self.enter(depth)?;
        self.bump();
        let mut fields = Vec::new();
        loop {
            self.skip_blank()?;
            let key_at = self.pos();
            let key = match self.peek() {
                Some('}') => {
                    self.bump();
                    return Ok(Node::Object(fields));
                }
                Some(q @ ('"' | '\'')) => self.string(q)?,
                Some(c) if is_ident_start(c) => self.ident(),
                _ => return Err(self.error_here("expected a field name")),
            };
            if key.contains('\0') {
                return Err(self.error_at(key_at, "a field name cannot contain NUL"));
            }
            self.skip_blank()?;
            self.expect(':', "expected ':'")?;
            self.skip_blank()?;
            let v = self.value(depth + 1)?;
            fields.push((key, v));
            self.skip_blank()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    return Ok(Node::Object(fields));
                }
                _ => return Err(self.error_here("expected ',' or '}'")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> NcResult<Node> {
        self.enter(depth)?;
        self.bump();
        let mut items = Vec::new();
        loop {
            self.skip_blank()?;
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Node::Array(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_blank()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    return Ok(Node::Array(items));
                }
                _ => return Err(self.error_here("expected ',' or ']'")),
            }
        }
    }

    fn ident(&mut self) -> String {
        let mut s = String::new();
        while let Some(c) = self.peek().filter(|&c| is_ident_char(c)) {
            s.push(c);
            self.bump();
        }
        s
    }

    fn string(&mut self, quote: char) -> NcResult<String> {
        let start = self.pos();
        self.bump();
        let mut s = String::new();
        loop {
            let at = self.pos();
            match self.bump() {
                None => return Err(self.error_at(start, "unterminated string")),
                Some(c) if c == quote => return Ok(s),
                Some('\\') => s.push(self.escape(at)?),
                Some(c) if is_line_break(c) => {
                    return Err(self.error_at(start, "unterminated string"));
                }
                Some(c) if c < ' ' && c != '\t' => {
                    return Err(self.error_at(at, "control character in a string"));
                }
                Some(c) => s.push(c),
            }
        }
    }

    /// The character of an escape whose backslash is at `at`.
    fn escape(&mut self, at: Pos) -> NcResult<char> {
        let c = match self.bump() {
            Some(c @ ('"' | '\'' | '\\' | '/')) => c,
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some('u') => {
                let unit = self.hex4(at)?;
                let code = if (0xD800..0xDC00).contains(&unit) {
                    if self.peek() != Some('\\') || self.peek_second() != Some('u') {
                        return Err(self.error_at(at, "lone surrogate in a \\u escape"));
                    }
                    self.bump();
                    self.bump();
                    let low = self.hex4(at)?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err(self.error_at(at, "lone surrogate in a \\u escape"));
                    }
                    0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00)
                } else {
                    unit
                };
                return char::from_u32(code)
                    .ok_or_else(|| self.error_at(at, "lone surrogate in a \\u escape"));
            }
            _ => return Err(self.error_at(at, "invalid escape")),
        };
        Ok(c)
    }

    fn hex4(&mut self, at: Pos) -> NcResult<u32> {
        let mut v = 0;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|c| c.to_digit(16))
                .ok_or_else(|| self.error_at(at, "invalid \\u escape"))?;
            self.bump();
            v = v * 16 + digit;
        }
        Ok(v)
    }

    /// A JSON number literal, returned as its text.
    fn number(&mut self) -> NcResult<String> {
        let mut s = String::new();
        if self.peek() == Some('-') {
            s.push('-');
            self.bump();
        }
        let digits = |p: &mut Self, s: &mut String| {
            let mut n = 0;
            while let Some(c) = p.peek().filter(char::is_ascii_digit) {
                s.push(c);
                p.bump();
                n += 1;
            }
            n
        };
        let int_at = self.pos();
        let n = digits(self, &mut s);
        if n == 0 {
            return Err(self.error_here("expected a digit"));
        }
        if n > 1 && s.trim_start_matches('-').starts_with('0') {
            return Err(self.error_at(int_at, "a number cannot start with 0"));
        }
        if self.peek() == Some('.') {
            s.push('.');
            self.bump();
            if digits(self, &mut s) == 0 {
                return Err(self.error_here("expected a digit"));
            }
        }
        if let Some(e @ ('e' | 'E')) = self.peek() {
            s.push(e);
            self.bump();
            if let Some(sign @ ('+' | '-')) = self.peek() {
                s.push(sign);
                self.bump();
            }
            if digits(self, &mut s) == 0 {
                return Err(self.error_here("expected a digit"));
            }
        }
        Ok(s)
    }

    /// A `/pattern/flags` literal; the pattern keeps its escapes verbatim.
    fn regex(&mut self) -> NcResult<Bson> {
        let start = self.pos();
        self.bump();
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            let at = self.pos();
            match self.bump() {
                None => return Err(self.error_at(start, "unterminated regular expression")),
                Some(c) if is_line_break(c) => {
                    return Err(self.error_at(start, "unterminated regular expression"));
                }
                Some('\0') => {
                    return Err(self.error_at(at, "a regular expression cannot contain NUL"));
                }
                Some('\\') => {
                    pattern.push('\\');
                    match self.bump() {
                        Some(c) if !is_line_break(c) && c != '\0' => pattern.push(c),
                        _ => {
                            return Err(self.error_at(start, "unterminated regular expression"));
                        }
                    }
                }
                Some('/') if !in_class => break,
                Some(c) => {
                    match c {
                        '[' => in_class = true,
                        ']' => in_class = false,
                        _ => {}
                    }
                    pattern.push(c);
                }
            }
        }
        let mut options = String::new();
        while let Some(c) = self.peek().filter(char::is_ascii_alphabetic) {
            options.push(c);
            self.bump();
        }
        Ok(Bson::RegularExpression(Regex { pattern, options }))
    }

    /// `true`, `false`, `null` or a constructor call (optionally after `new`).
    fn word(&mut self, depth: usize) -> NcResult<Node> {
        let at = self.pos();
        let word = self.ident();
        match word.as_str() {
            "true" => return Ok(Node::Bool(true)),
            "false" => return Ok(Node::Bool(false)),
            "null" => return Ok(Node::Null),
            _ => {}
        }
        let (name_at, name, with_new) = if word == "new" {
            self.skip_blank()?;
            let name_at = self.pos();
            if !self.peek().is_some_and(is_ident_start) {
                return Err(self.error_here("expected a constructor name"));
            }
            (name_at, self.ident(), true)
        } else {
            (at, word, false)
        };
        let known = matches!(
            name.as_str(),
            "ObjectId"
                | "ISODate"
                | "Date"
                | "NumberLong"
                | "Long"
                | "NumberInt"
                | "Int32"
                | "NumberDecimal"
                | "Decimal128"
                | "UUID"
                | "BinData"
                | "Timestamp"
                | "MinKey"
                | "MaxKey"
        );
        if !known {
            return Err(self.error_at(name_at, "unknown name"));
        }
        if name == "Date" && !with_new {
            return Err(self.error_at(name_at, "write new Date(…) or ISODate(…)"));
        }
        self.skip_blank()?;
        self.expect('(', "expected '('")?;
        let args = self.arguments(depth)?;
        constructor(&name, &args)
            .map(Node::Typed)
            .map_err(|(arg, detail)| {
                let at = arg.map_or(name_at, |i| args[i].at);
                self.error_at(at, detail)
            })
    }

    /// Constructor arguments up to and including `)`.
    fn arguments(&mut self, depth: usize) -> NcResult<Vec<Spanned>> {
        self.enter(depth)?;
        let mut args = Vec::new();
        loop {
            self.skip_blank()?;
            if self.peek() == Some(')') {
                self.bump();
                return Ok(args);
            }
            args.push(self.value(depth + 1)?);
            self.skip_blank()?;
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(')') => {
                    self.bump();
                    return Ok(args);
                }
                _ => return Err(self.error_here("expected ',' or ')'")),
            }
        }
    }

    /// `item` as BSON, which must be a document.
    fn document(&self, item: Spanned) -> NcResult<Bson> {
        let at = item.at;
        match self.convert(item)? {
            d @ Bson::Document(_) => Ok(d),
            _ => Err(self.error_at(at, "expected a document")),
        }
    }

    fn convert(&self, item: Spanned) -> NcResult<Bson> {
        Ok(match item.node {
            Node::Null => Bson::Null,
            Node::Bool(b) => Bson::Boolean(b),
            Node::Number(text) => number_bson(&text),
            Node::String(s) => Bson::String(s),
            Node::Typed(b) => b,
            Node::Array(items) => Bson::Array(
                items
                    .into_iter()
                    .map(|i| self.convert(i))
                    .collect::<NcResult<_>>()?,
            ),
            Node::Object(fields) if fields.iter().any(|(k, _)| WRAPPER_KEYS.contains(&&**k)) => {
                Bson::try_from(to_json(Node::Object(fields)))
                    .map_err(|e| self.error_at(item.at, &format!("invalid Extended JSON: {e}")))?
            }
            Node::Object(fields) => {
                let mut d = Document::new();
                for (k, v) in fields {
                    d.insert(k, self.convert(v)?);
                }
                Bson::Document(d)
            }
        })
    }
}

/// The JSON of an Extended JSON wrapper, for the bson crate's reader:
/// constructor values become their canonical Extended JSON.
fn to_json(node: Node) -> Json {
    match node {
        Node::Null => Json::Null,
        Node::Bool(b) => Json::Bool(b),
        Node::Number(text) => match number_bson(&text) {
            Bson::Int32(i) => i.into(),
            Bson::Int64(i) => i.into(),
            // An overflowing literal (`1e999`) has no JSON number.
            Bson::Double(f) => serde_json::Number::from_f64(f)
                .map_or_else(|| Bson::Double(f).into_canonical_extjson(), Json::Number),
            other => other.into_canonical_extjson(),
        },
        Node::String(s) => Json::String(s),
        Node::Typed(b) => b.into_canonical_extjson(),
        Node::Array(items) => Json::Array(items.into_iter().map(|i| to_json(i.node)).collect()),
        Node::Object(fields) => Json::Object(
            fields
                .into_iter()
                .map(|(k, v)| (k, to_json(v.node)))
                .collect(),
        ),
    }
}

/// Which argument (or the call itself, `None`) is wrong, and why.
type ArgError = (Option<usize>, &'static str);

/// The value of a constructor call.
fn constructor(name: &str, args: &[Spanned]) -> Result<Bson, ArgError> {
    let one = |what: &'static str| match args {
        [arg] => Ok(&arg.node),
        _ => Err((None, what)),
    };
    match name {
        "ObjectId" => match one("ObjectId takes one hex string")? {
            Node::String(s) => ObjectId::parse_str(s)
                .map(Bson::ObjectId)
                .map_err(|_| (Some(0), "not a 24-digit hex ObjectId")),
            _ => Err((Some(0), "ObjectId takes one hex string")),
        },
        "ISODate" | "Date" => match one("expected one ISO-8601 date string")? {
            Node::String(s) => iso_millis(s)
                .map(|ms| Bson::DateTime(bson::DateTime::from_millis(ms)))
                .ok_or((Some(0), "not an ISO-8601 date")),
            Node::Number(text) if name == "Date" && is_integer_literal(text) => text
                .parse::<i64>()
                .map(|ms| Bson::DateTime(bson::DateTime::from_millis(ms)))
                .map_err(|_| (Some(0), "milliseconds out of range")),
            _ => Err((Some(0), "expected an ISO-8601 date string")),
        },
        "NumberLong" | "Long" => integer_text(one("expected one integer")?)
            .and_then(|t| t.parse::<i64>().ok())
            .map(Bson::Int64)
            .ok_or((Some(0), "not a 64-bit integer")),
        "NumberInt" | "Int32" => integer_text(one("expected one integer")?)
            .and_then(|t| t.parse::<i32>().ok())
            .map(Bson::Int32)
            .ok_or((Some(0), "not a 32-bit integer")),
        "NumberDecimal" | "Decimal128" => match one("expected one decimal")? {
            Node::String(t) | Node::Number(t) => t
                .parse::<Decimal128>()
                .map(Bson::Decimal128)
                .map_err(|_| (Some(0), "not a Decimal128")),
            _ => Err((Some(0), "expected a decimal string")),
        },
        "UUID" => match one("UUID takes one hex string")? {
            Node::String(s) => uuid_bytes(s)
                .map(|bytes| {
                    Bson::Binary(Binary {
                        subtype: BinarySubtype::Uuid,
                        bytes,
                    })
                })
                .ok_or((Some(0), "not a UUID")),
            _ => Err((Some(0), "UUID takes one hex string")),
        },
        "BinData" => match args {
            [sub, data] => {
                let subtype = integer_text(&sub.node)
                    .and_then(|t| t.parse::<u8>().ok())
                    .ok_or((Some(0), "the subtype is an integer 0-255"))?;
                let Node::String(b64) = &data.node else {
                    return Err((Some(1), "expected a base64 string"));
                };
                let bytes = BASE64
                    .decode(b64)
                    .map_err(|_| (Some(1), "not valid base64"))?;
                Ok(Bson::Binary(Binary {
                    subtype: subtype.into(),
                    bytes,
                }))
            }
            _ => Err((None, "BinData takes a subtype and a base64 string")),
        },
        "Timestamp" => {
            let u32_at = |node: &Node, i: usize| {
                integer_text(node)
                    .and_then(|t| t.parse::<u32>().ok())
                    .ok_or((Some(i), "expected an integer 0-4294967295"))
            };
            match args {
                [t, i] => Ok(Bson::Timestamp(Timestamp {
                    time: u32_at(&t.node, 0)?,
                    increment: u32_at(&i.node, 1)?,
                })),
                [arg] => match &arg.node {
                    Node::Object(fields) => match fields.as_slice() {
                        [(tk, t), (ik, i)] if tk == "t" && ik == "i" => {
                            Ok(Bson::Timestamp(Timestamp {
                                time: u32_at(&t.node, 0)?,
                                increment: u32_at(&i.node, 0)?,
                            }))
                        }
                        _ => Err((Some(0), "expected {t: …, i: …}")),
                    },
                    _ => Err((Some(0), "expected {t: …, i: …}")),
                },
                _ => Err((None, "Timestamp takes two integers")),
            }
        }
        "MinKey" | "MaxKey" => {
            if !args.is_empty() {
                return Err((Some(0), "takes no arguments"));
            }
            Ok(if name == "MinKey" {
                Bson::MinKey
            } else {
                Bson::MaxKey
            })
        }
        _ => Err((None, "unknown name")),
    }
}

/// The text of an integer argument: an integer literal or a string.
fn integer_text(node: &Node) -> Option<&str> {
    match node {
        Node::Number(t) if is_integer_literal(t) => Some(t),
        Node::String(s) => Some(s),
        _ => None,
    }
}

/// Milliseconds since the epoch of an ISO-8601 date: RFC 3339, or a date and
/// time without offset (UTC), or a date alone (midnight UTC). Digits below
/// the millisecond are dropped.
fn iso_millis(s: &str) -> Option<i64> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp_millis());
    }
    if let Ok(t) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(t.and_utc().timestamp_millis());
    }
    let day = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?;
    Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis())
}

/// The 16 bytes of `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` or 32 hex digits.
fn uuid_bytes(s: &str) -> Option<Vec<u8>> {
    let dashed = s.len() == 36
        && s.char_indices()
            .all(|(i, c)| (c == '-') == matches!(i, 8 | 13 | 18 | 23));
    let hex: String = if dashed {
        s.chars().filter(|&c| c != '-').collect()
    } else {
        s.to_owned()
    };
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..32)
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

// ---------------------------------------------------------------------------
// Formatter

/// `indent` is the current level when pretty, `None` for one line.
fn write_value(out: &mut String, v: &Bson, indent: Option<usize>) {
    match v {
        Bson::Double(f) if f.is_finite() => write_double(out, *f),
        Bson::Double(f) => {
            let text = if f.is_nan() {
                "NaN"
            } else if *f > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            };
            write_wrapper(out, doc! {"$numberDouble": text});
        }
        Bson::String(s) => write_string(out, s),
        Bson::Array(items) => write_array(out, items, indent),
        Bson::Document(d) => write_document(out, d, indent),
        Bson::Boolean(b) => {
            let _ = write!(out, "{b}");
        }
        Bson::Null => out.push_str("null"),
        Bson::RegularExpression(Regex { pattern, options }) => {
            if regex_literal_reads_back(pattern, options) {
                let _ = write!(out, "/{pattern}/{options}");
            } else {
                write_wrapper(
                    out,
                    doc! {"$regularExpression": {"pattern": pattern, "options": options}},
                );
            }
        }
        Bson::JavaScriptCode(code) => write_wrapper(out, doc! {"$code": code}),
        Bson::JavaScriptCodeWithScope(c) => {
            write_wrapper(out, doc! {"$code": &c.code, "$scope": c.scope.clone()});
        }
        Bson::Int32(i) => {
            let _ = write!(out, "{i}");
        }
        Bson::Int64(i) => {
            let _ = write!(out, "NumberLong(\"{i}\")");
        }
        Bson::Timestamp(t) => {
            let _ = write!(out, "Timestamp({}, {})", t.time, t.increment);
        }
        Bson::Binary(b) => {
            let _ = write!(
                out,
                "BinData({}, \"{}\")",
                u8::from(b.subtype),
                BASE64.encode(&b.bytes)
            );
        }
        Bson::ObjectId(id) => {
            let _ = write!(out, "ObjectId(\"{}\")", id.to_hex());
        }
        Bson::DateTime(d) => {
            let ms = d.timestamp_millis();
            match DateTime::from_timestamp_millis(ms).filter(|t| (0..=9999).contains(&t.year())) {
                Some(t) => {
                    let _ = write!(out, "ISODate(\"{}\")", t.format("%Y-%m-%dT%H:%M:%S%.3fZ"));
                }
                None => write_wrapper(out, doc! {"$date": {"$numberLong": ms.to_string()}}),
            }
        }
        Bson::Symbol(s) => write_wrapper(out, doc! {"$symbol": s}),
        Bson::Decimal128(d) => {
            let _ = write!(out, "NumberDecimal(\"{d}\")");
        }
        Bson::Undefined => write_wrapper(out, doc! {"$undefined": true}),
        Bson::MaxKey => out.push_str("MaxKey()"),
        Bson::MinKey => out.push_str("MinKey()"),
        Bson::DbPointer(_) => {
            // The namespace and id are private to the bson crate; its
            // canonical form spells them out.
            let canonical = v.clone().into_canonical_extjson();
            let inner = &canonical["$dbPointer"];
            let namespace = inner["$ref"].as_str().unwrap_or_default();
            let id = inner["$id"]["$oid"].as_str().unwrap_or_default();
            out.push_str("{$dbPointer: {$ref: ");
            write_string(out, namespace);
            let _ = write!(out, ", $id: ObjectId(\"{id}\")}}}}");
        }
    }
}

/// A finite double as JavaScript's `Number#toString` spells it (the
/// shortest digits that read back to the same bits; exponent form from
/// 1e21 and below 1e-6), with `.0` added to an integral value so it never
/// reads back as an integer: `1.0`, `-0.0`, `0.1`, `1e+300`, `1.5e-7`.
fn write_double(out: &mut String, f: f64) {
    if f == 0.0 {
        out.push_str(if f.is_sign_negative() { "-0.0" } else { "0.0" });
        return;
    }
    if f < 0.0 {
        out.push('-');
    }
    // `{:e}` gives the shortest round-trip digits: `1.5e-7`, `1e300`.
    let sci = format!("{:e}", f.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let k = digits.len() as i64;
    // The value is 0.<digits> × 10^n.
    let n = exp.parse::<i64>().unwrap_or(0) + 1;
    if k <= n && n <= 21 {
        out.push_str(&digits);
        push_zeros(out, n - k);
        out.push_str(".0");
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        let _ = write!(out, "{int}.{frac}");
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        push_zeros(out, -n);
        out.push_str(&digits);
    } else {
        let (first, rest) = digits.split_at(1);
        out.push_str(first);
        if !rest.is_empty() {
            let _ = write!(out, ".{rest}");
        }
        let _ = write!(out, "e{}{}", if n > 0 { '+' } else { '-' }, (n - 1).abs());
    }
}

fn push_zeros(out: &mut String, count: i64) {
    for _ in 0..count {
        out.push('0');
    }
}

/// An Extended JSON wrapper, always on one line.
fn write_wrapper(out: &mut String, d: Document) {
    write_document(out, &d, None);
}

fn write_document(out: &mut String, d: &Document, indent: Option<usize>) {
    if d.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push('{');
    for (n, (k, v)) in d.iter().enumerate() {
        separator(out, n, indent);
        write_key(out, k);
        out.push_str(": ");
        write_value(out, v, indent.map(|i| i + 1));
    }
    close(out, '}', indent);
}

fn write_array(out: &mut String, items: &[Bson], indent: Option<usize>) {
    if items.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push('[');
    for (n, v) in items.iter().enumerate() {
        separator(out, n, indent);
        write_value(out, v, indent.map(|i| i + 1));
    }
    close(out, ']', indent);
}

/// What goes before the `n`-th field or element.
fn separator(out: &mut String, n: usize, indent: Option<usize>) {
    match indent {
        None if n > 0 => out.push_str(", "),
        None => {}
        Some(level) => {
            if n > 0 {
                out.push(',');
            }
            out.push('\n');
            push_indent(out, level + 1);
        }
    }
}

fn close(out: &mut String, bracket: char, indent: Option<usize>) {
    if let Some(level) = indent {
        out.push('\n');
        push_indent(out, level);
    }
    out.push(bracket);
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

/// A key is bare when it is an identifier, else a quoted string.
fn write_key(out: &mut String, k: &str) {
    let mut chars = k.chars();
    if chars.next().is_some_and(is_ident_start) && chars.all(is_ident_char) {
        out.push_str(k);
    } else {
        write_string(out, k);
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' || c == '\u{2028}' || c == '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Whether `/pattern/options` reads back as this regular expression: the
/// same scan as the parser's ends exactly at the closing slash, and the text
/// does not open a comment (`//`, `/*`).
fn regex_literal_reads_back(pattern: &str, options: &str) -> bool {
    if pattern.is_empty()
        || pattern.starts_with('*')
        || !options.chars().all(|c| c.is_ascii_alphabetic())
    {
        return false;
    }
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next) if !is_line_break(next) && next != '\0' => {}
                _ => return false,
            },
            '/' if !in_class => return false,
            '[' => in_class = true,
            ']' => in_class = false,
            c if is_line_break(c) || c == '\0' => return false,
            _ => {}
        }
    }
    !in_class
}

#[cfg(test)]
mod tests {
    use super::*;
    use bson::oid::ObjectId;
    use bson::spec::BinarySubtype;
    use bson::{Binary, Decimal128, Regex, Timestamp, doc};
    use proptest::prelude::*;
    use serde_json::json;

    const FIXTURE: &str = include_str!("../tests/fixtures/shell_syntax.json");

    fn value(text: &str) -> Bson {
        parse(text, JsonInput::Value).unwrap_or_else(|e| panic!("{text}: {e:?}"))
    }

    fn invalid(text: &str, what: JsonInput) -> NcError {
        let e = parse(text, what).expect_err(text);
        assert_eq!(e.code, codes::MONGO_JSON_INVALID, "{text}");
        e
    }

    fn oid(hex: &str) -> Bson {
        Bson::ObjectId(ObjectId::parse_str(hex).unwrap())
    }

    fn decimal(text: &str) -> Bson {
        Bson::Decimal128(text.parse::<Decimal128>().unwrap())
    }

    fn uuid_bytes() -> Vec<u8> {
        (0x10..0x20).collect()
    }

    #[test]
    fn parses_shell_constructors() {
        let d = parse(
            r#"{_id: ObjectId("65a1b2c3d4e5f60718293a4b"), n: NumberLong(5), at: ISODate("1969-12-31T23:59:59.123Z"), 'x': 1.0,}"#,
            JsonInput::Filter,
        )
        .unwrap();
        let d = d.as_document().unwrap();
        assert_eq!(d.keys().collect::<Vec<_>>(), ["_id", "n", "at", "x"]);
        assert_eq!(d.get("_id"), Some(&oid("65a1b2c3d4e5f60718293a4b")));
        assert_eq!(d.get("n"), Some(&Bson::Int64(5)));
        assert_eq!(
            d.get("at"),
            Some(&Bson::DateTime(bson::DateTime::from_millis(-877)))
        );
        assert_eq!(d.get("x"), Some(&Bson::Double(1.0)));
    }

    #[test]
    fn parses_every_constructor_form() {
        let ms = |ms: i64| Bson::DateTime(bson::DateTime::from_millis(ms));
        let cases: Vec<(&str, Bson)> = vec![
            (
                r#"ObjectId('65a1b2c3d4e5f60718293a4b')"#,
                oid("65a1b2c3d4e5f60718293a4b"),
            ),
            (
                r#"new ObjectId("65a1b2c3d4e5f60718293a4b")"#,
                oid("65a1b2c3d4e5f60718293a4b"),
            ),
            (
                r#"ISODate("2024-01-02T03:04:05.006Z")"#,
                ms(1_704_164_645_006),
            ),
            (
                r#"ISODate("2024-01-02T10:04:05.006+07:00")"#,
                ms(1_704_164_645_006),
            ),
            (r#"ISODate("2024-01-02T03:04:05")"#, ms(1_704_164_645_000)),
            (r#"ISODate("2024-01-02")"#, ms(1_704_153_600_000)),
            (r#"ISODate("1969-12-31T23:59:59.9999Z")"#, ms(-1)),
            (
                r#"new Date("2024-01-02T03:04:05.006Z")"#,
                ms(1_704_164_645_006),
            ),
            ("new Date(-877)", ms(-877)),
            ("NumberLong(5)", Bson::Int64(5)),
            ("NumberLong(-5)", Bson::Int64(-5)),
            (
                r#"NumberLong("9007199254740993")"#,
                Bson::Int64(9_007_199_254_740_993),
            ),
            (
                "NumberLong(9007199254740993)",
                Bson::Int64(9_007_199_254_740_993),
            ),
            (r#"Long("7")"#, Bson::Int64(7)),
            ("NumberInt(7)", Bson::Int32(7)),
            (r#"NumberInt("-7")"#, Bson::Int32(-7)),
            ("Int32(7)", Bson::Int32(7)),
            (r#"NumberDecimal("0.1")"#, decimal("0.1")),
            ("NumberDecimal(0.1)", decimal("0.1")),
            (r#"Decimal128("1.00")"#, decimal("1.00")),
            (
                r#"UUID("10111213-1415-1617-1819-1a1b1c1d1e1f")"#,
                Bson::Binary(Binary {
                    subtype: BinarySubtype::Uuid,
                    bytes: uuid_bytes(),
                }),
            ),
            (
                r#"UUID("101112131415161718191A1B1C1D1E1F")"#,
                Bson::Binary(Binary {
                    subtype: BinarySubtype::Uuid,
                    bytes: uuid_bytes(),
                }),
            ),
            (
                r#"BinData(0, "AP8=")"#,
                Bson::Binary(Binary {
                    subtype: BinarySubtype::Generic,
                    bytes: vec![0, 255],
                }),
            ),
            (
                r#"BinData(128, "")"#,
                Bson::Binary(Binary {
                    subtype: BinarySubtype::UserDefined(128),
                    bytes: vec![],
                }),
            ),
            (
                "Timestamp(5, 1)",
                Bson::Timestamp(Timestamp {
                    time: 5,
                    increment: 1,
                }),
            ),
            (
                "Timestamp({ t: 5, i: 1 })",
                Bson::Timestamp(Timestamp {
                    time: 5,
                    increment: 1,
                }),
            ),
            (
                "Timestamp(4294967295, 4294967295)",
                Bson::Timestamp(Timestamp {
                    time: u32::MAX,
                    increment: u32::MAX,
                }),
            ),
            ("MinKey()", Bson::MinKey),
            ("MaxKey( )", Bson::MaxKey),
            (
                r"/^a\/b[/]c/i",
                Bson::RegularExpression(Regex {
                    pattern: r"^a\/b[/]c".into(),
                    options: "i".into(),
                }),
            ),
            (
                "/x/",
                Bson::RegularExpression(Regex {
                    pattern: "x".into(),
                    options: String::new(),
                }),
            ),
        ];
        for (text, expected) in cases {
            assert_eq!(value(text), expected, "{text}");
        }
    }

    #[test]
    fn parses_relaxed_json_syntax() {
        let text = r#"
            // a line comment
            {
              /* a block
                 comment */
              plain: 'single \'quoted\'',
              "double": "a\"b\\c\/d\n\t\u00e9\ud83d\ude00",
              $and: [ { a: 1, }, ],
              _x9: true, y: false, z: null,
            } // trailing comment
        "#;
        let expected = doc! {
            "plain": "single 'quoted'",
            "double": "a\"b\\c/d\n\t\u{e9}\u{1f600}",
            "$and": [ { "a": 1 } ],
            "_x9": true, "y": false, "z": Bson::Null,
        };
        assert_eq!(
            parse(text, JsonInput::Document).unwrap(),
            Bson::Document(expected)
        );
    }

    #[test]
    fn integers_are_int32_then_int64_and_decimals_double() {
        assert_eq!(value("2147483647"), Bson::Int32(i32::MAX));
        assert_eq!(value("-2147483648"), Bson::Int32(i32::MIN));
        assert_eq!(value("2147483648"), Bson::Int64(2_147_483_648));
        assert_eq!(value("-2147483649"), Bson::Int64(-2_147_483_649));
        assert_eq!(value("9223372036854775807"), Bson::Int64(i64::MAX));
        assert_eq!(value("1.0"), Bson::Double(1.0));
        assert_eq!(value("1e2"), Bson::Double(100.0));
        assert_eq!(value("-2.5E-3"), Bson::Double(-0.0025));
        assert_eq!(value("-0"), Bson::Int32(0));
        assert_eq!(
            value("9223372036854775808"),
            Bson::Double(9_223_372_036_854_775_808.0)
        );
    }

    #[test]
    fn parses_canonical_and_relaxed_extended_json() {
        let text = r#"{
            "_id": {"$oid": "65a1b2c3d4e5f60718293a4b"},
            "n": {"$numberLong": "9007199254740993"},
            "i": {"$numberInt": "3"},
            "d": {"$numberDouble": "-Infinity"},
            "m": {"$numberDecimal": "0.1"},
            "at": {"$date": "2024-01-02T03:04:05.006Z"},
            "pre": {"$date": {"$numberLong": "-877"}},
            "bin": {"$binary": {"base64": "AP8=", "subType": "00"}},
            "ts": {"$timestamp": {"t": 5, "i": 1}},
            "re": {"$regularExpression": {"pattern": "a/b", "options": "i"}},
            "min": {"$minKey": 1},
            "op": {"$gt": {"$numberInt": "1"}}
        }"#;
        let expected = doc! {
            "_id": oid("65a1b2c3d4e5f60718293a4b"),
            "n": 9_007_199_254_740_993_i64,
            "i": 3,
            "d": f64::NEG_INFINITY,
            "m": decimal("0.1"),
            "at": bson::DateTime::from_millis(1_704_164_645_006),
            "pre": bson::DateTime::from_millis(-877),
            "bin": Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 255] },
            "ts": Timestamp { time: 5, increment: 1 },
            "re": Regex { pattern: "a/b".into(), options: "i".into() },
            "min": Bson::MinKey,
            "op": { "$gt": 1 },
        };
        assert_eq!(
            parse(text, JsonInput::Document).unwrap(),
            Bson::Document(expected)
        );
    }

    #[test]
    fn input_kinds_check_the_shape() {
        for what in [
            JsonInput::Filter,
            JsonInput::Projection,
            JsonInput::Sort,
            JsonInput::Document,
            JsonInput::IndexKeys,
        ] {
            assert_eq!(parse("", what).unwrap(), Bson::Document(Document::new()));
            assert_eq!(
                parse("  // nothing\n", what).unwrap(),
                Bson::Document(Document::new())
            );
            invalid("[]", what);
            invalid("1", what);
            invalid(r#"ObjectId("65a1b2c3d4e5f60718293a4b")"#, what);
        }
        assert_eq!(
            parse("[{$match: {}}, {$limit: 1}]", JsonInput::Pipeline).unwrap(),
            Bson::Array(vec![doc! {"$match": {}}.into(), doc! {"$limit": 1}.into()])
        );
        assert_eq!(
            parse("[]", JsonInput::Pipeline).unwrap(),
            Bson::Array(vec![])
        );
        invalid("", JsonInput::Pipeline);
        invalid("{$match: {}}", JsonInput::Pipeline);
        let e = invalid("[{}, 1]", JsonInput::Pipeline);
        assert_eq!(e.params["column"], "6");
        assert_eq!(
            parse("{a: 1}", JsonInput::Documents).unwrap(),
            Bson::Array(vec![doc! {"a": 1}.into()])
        );
        assert_eq!(
            parse("[{a: 1}, {a: 2}]", JsonInput::Documents).unwrap(),
            Bson::Array(vec![doc! {"a": 1}.into(), doc! {"a": 2}.into()])
        );
        invalid("", JsonInput::Documents);
        invalid("[[]]", JsonInput::Documents);
        assert_eq!(value("'x'"), Bson::String("x".into()));
        assert_eq!(value("[1, 'a']"), Bson::Array(vec![1.into(), "a".into()]));
        invalid("", JsonInput::Value);
    }

    #[test]
    fn errors_carry_line_and_column() {
        let e = invalid("{a: \n ObjectId(1)}", JsonInput::Filter);
        assert_eq!(e.params["what"], "filter");
        assert_eq!(e.params["line"], "2");
        assert_eq!(e.params["column"], "11");
        let e = invalid("[\n  1,\n  2 3]", JsonInput::Pipeline);
        assert_eq!(e.params["what"], "pipeline");
        assert_eq!(
            (e.params["line"].as_str(), e.params["column"].as_str()),
            ("3", "5")
        );
        let e = invalid("{\"é\": x}", JsonInput::IndexKeys);
        assert_eq!(e.params["what"], "index_keys");
        assert_eq!(
            (e.params["line"].as_str(), e.params["column"].as_str()),
            ("1", "7")
        );
        let e = invalid("{a: 1} /* open", JsonInput::Document);
        assert_eq!(
            (e.params["line"].as_str(), e.params["column"].as_str()),
            ("1", "8")
        );
        let e = invalid("{a: {$date: 'yesterday'}}", JsonInput::Document);
        assert_eq!(
            (e.params["line"].as_str(), e.params["column"].as_str()),
            ("1", "5")
        );
    }

    #[test]
    fn rejects_anything_but_data() {
        for text in [
            "{a: function () { return 1 }}",
            "{a: this.b}",
            "{a: 1 + 2}",
            "{a: b}",
            "{a: Date('2024-01-02')}",
            "{a: new Date()}",
            "{a: ISODate()}",
            "{a: ObjectId()}",
            "{a: ObjectId('xyz')}",
            "{a: NumberLong(1.5)}",
            "{a: NumberLong('x')}",
            "{a: NumberInt(2147483648)}",
            "{a: NumberDecimal('abc')}",
            "{a: UUID('1234')}",
            "{a: BinData(256, '')}",
            "{a: BinData(0, '***')}",
            "{a: Timestamp(-1, 0)}",
            "{a: Timestamp(1)}",
            "{a: MinKey(1)}",
            "{a: MinKey}",
            "{a: ISODate('2024-13-45')}",
            "{a: 01}",
            "{a: 1.}",
            "{a: .5}",
            "{a: NaN}",
            "{a: undefined}",
            "{a: 'unterminated}",
            "{a: 'line\nbreak'}",
            "{a: '\\x41'}",
            "{a: '\\ud800'}",
            "{a: /unterminated}",
            "{\"a\\u0000b\": 1}",
            "{1: 'a'}",
            "{a 1}",
            "{a: 1 b: 2}",
            "{,}",
            "{a: 1,,}",
            "[,]",
            "{a: 1}}",
            "{a: {$numberLong: 'x'}}",
            "{a: {$oid: 'x'}}",
            "{a: {$code: 'x', b: 1}}",
        ] {
            invalid(text, JsonInput::Document);
        }
    }

    #[test]
    fn deep_nesting_is_refused_without_overflowing() {
        let ok = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(parse(&ok, JsonInput::Value).is_ok());
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1));
        let e = invalid(&deep, JsonInput::Value);
        assert_eq!(e.params["column"], (MAX_DEPTH + 1).to_string());
        invalid(&"{a: ".repeat(100_000), JsonInput::Document);
        invalid(&"[".repeat(100_000), JsonInput::Value);
        invalid(&"Timestamp({t: ".repeat(100_000), JsonInput::Value);
    }

    #[test]
    fn formats_constructor_forms() {
        let d = doc! {
            "_id": oid("65a1b2c3d4e5f60718293a4b"),
            "n": 5_i64,
            "i": 5,
            "x": 1.0,
            "at": bson::DateTime::from_millis(-877),
            "m": decimal("0.1"),
            "u": Binary { subtype: BinarySubtype::Uuid, bytes: uuid_bytes() },
            "a.b": [],
            "": {},
        };
        assert_eq!(
            format(&Bson::Document(d.clone()), false),
            r#"{_id: ObjectId("65a1b2c3d4e5f60718293a4b"), n: NumberLong("5"), i: 5, x: 1.0, at: ISODate("1969-12-31T23:59:59.123Z"), m: NumberDecimal("0.1"), u: BinData(4, "EBESExQVFhcYGRobHB0eHw=="), "a.b": [], "": {}}"#
        );
        let pretty = format(&Bson::Document(doc! {"a": [1, {"b": "c"}], "e": []}), true);
        assert_eq!(
            pretty,
            "{\n  a: [\n    1,\n    {\n      b: \"c\"\n    }\n  ],\n  e: []\n}"
        );
        for (f, text) in [
            (1.0, "1.0"),
            (-0.0, "-0.0"),
            (0.1, "0.1"),
            (-123.456, "-123.456"),
            (1e20, "100000000000000000000.0"),
            (1e21, "1e+21"),
            (1.5e300, "1.5e+300"),
            (0.000_001, "0.000001"),
            (1.5e-7, "1.5e-7"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (9_007_199_254_740_993.0, "9007199254740992.0"),
        ] {
            assert_eq!(format(&Bson::Double(f), false), text);
            assert_eq!(value(text), Bson::Double(f), "{text}");
        }
        assert_eq!(
            format(&Bson::String("q\"\\\n\u{1}\u{2028}".into()), false),
            r#""q\"\\\n\u0001\u2028""#
        );
        assert_eq!(
            format(
                &Bson::DateTime(bson::DateTime::from_millis(253_402_300_800_000)),
                false
            ),
            r#"{$date: {$numberLong: "253402300800000"}}"#
        );
    }

    #[test]
    fn formats_non_constructor_values_as_canonical() {
        let code_scope: Bson = bson::JavaScriptCodeWithScope {
            code: "f()".into(),
            scope: doc! {"n": 1_i64},
        }
        .into();
        let db_pointer = Bson::try_from(json!({"$dbPointer": {
            "$ref": "db.c", "$id": {"$oid": "65a1b2c3d4e5f60718293a4b"}
        }}))
        .unwrap();
        let cases: Vec<(Bson, &str)> = vec![
            (Bson::Double(f64::NAN), r#"{$numberDouble: "NaN"}"#),
            (
                Bson::Double(f64::INFINITY),
                r#"{$numberDouble: "Infinity"}"#,
            ),
            (
                Bson::Double(f64::NEG_INFINITY),
                r#"{$numberDouble: "-Infinity"}"#,
            ),
            (Bson::Double(-0.0), "-0.0"),
            (Bson::Symbol("s".into()), r#"{$symbol: "s"}"#),
            (Bson::JavaScriptCode("f()".into()), r#"{$code: "f()"}"#),
            (
                code_scope,
                r#"{$code: "f()", $scope: {n: NumberLong("1")}}"#,
            ),
            (Bson::Undefined, "{$undefined: true}"),
            (
                db_pointer,
                r#"{$dbPointer: {$ref: "db.c", $id: ObjectId("65a1b2c3d4e5f60718293a4b")}}"#,
            ),
            (
                Bson::RegularExpression(Regex {
                    pattern: "a/b".into(),
                    options: "i".into(),
                }),
                r#"{$regularExpression: {pattern: "a/b", options: "i"}}"#,
            ),
        ];
        for (v, text) in cases {
            assert_eq!(format(&v, false), text);
            assert_eq!(format(&v, true), text);
            let back = value(text);
            assert_eq!(to_canonical(&back), to_canonical(&v), "{text}");
        }
    }

    #[test]
    fn regex_literals_only_when_they_read_back() {
        for (pattern, literal) in [
            ("a", true),
            (r"a\/b", true),
            ("[/]", true),
            ("a/b", false),
            ("", false),
            ("*a", false),
            ("/a", false),
            ("[a", false),
            ("a\\", false),
            ("a\nb", false),
        ] {
            let v = Bson::RegularExpression(Regex {
                pattern: pattern.into(),
                options: "i".into(),
            });
            let text = format(&v, false);
            assert_eq!(text.starts_with('/'), literal, "{pattern:?} -> {text}");
            assert_eq!(value(&text), v, "{text}");
        }
    }

    #[test]
    fn canonical_conversions() {
        let v = json!({"a": {"$numberLong": "5"}, "b": {"$date": {"$numberLong": "-877"}}});
        let b = from_canonical(&v).unwrap();
        assert_eq!(
            b,
            Bson::Document(doc! {"a": 5_i64, "b": bson::DateTime::from_millis(-877)})
        );
        assert_eq!(to_canonical(&b), v);
        let e = from_canonical(&json!({"$numberLong": "x"})).unwrap_err();
        assert_eq!(e.code, codes::MONGO_JSON_INVALID);
        assert_eq!(e.params["what"], "value");
    }

    #[test]
    fn fixture_pairs_match() {
        let pairs: Vec<Json> = serde_json::from_str(FIXTURE).unwrap();
        assert!(!pairs.is_empty());
        for pair in pairs {
            let canonical = &pair["canonical"];
            let shell = pair["shell"].as_str().unwrap();
            let b = from_canonical(canonical).unwrap();
            assert_eq!(format(&b, false), shell, "{canonical}");
            assert_eq!(&to_canonical(&value(shell)), canonical, "{shell}");
            assert!(round_trips(&b), "{shell}");
        }
    }

    #[test]
    fn round_trips_detects_wrapper_shaped_documents() {
        let changed = [
            doc! {"v": {"$oid": "65a1b2c3d4e5f60718293a4b"}},
            doc! {"v": {"$numberLong": "5"}},
            doc! {"v": {"$date": {"$numberLong": "-877"}}},
            doc! {"v": {"$date": "2024-01-02T03:04:05.006Z"}},
            doc! {"v": [{"$numberDecimal": "0.1"}]},
        ];
        for d in changed {
            let back = parse(
                &format(&Bson::Document(d.clone()), true),
                JsonInput::Document,
            );
            assert_ne!(back.ok(), Some(Bson::Document(d.clone())), "{d}");
            assert!(!round_trips(&Bson::Document(d.clone())), "{d}");
        }
        // A wrapper key beside another key does not parse back at all.
        let unreadable = doc! {"v": {"$oid": "65a1b2c3d4e5f60718293a4b", "x": 1}};
        assert!(
            parse(
                &format(&Bson::Document(unreadable.clone()), true),
                JsonInput::Document
            )
            .is_err()
        );
        assert!(!round_trips(&Bson::Document(unreadable)));
        // Ordinary `$` keys are fine.
        assert!(round_trips(&Bson::Document(
            doc! {"$and": [{"a": {"$gt": 1}}], "$o": "x"}
        )));
    }

    #[test]
    fn round_trips_treats_every_nan_as_equal() {
        let negative_nan = f64::from_bits(0xfff8_0000_0000_0000);
        assert!(negative_nan.is_nan() && negative_nan.is_sign_negative());
        assert!(round_trips(&Bson::Document(
            doc! {"x": negative_nan, "y": [f64::NAN]}
        )));
        let decimal_nan = |high: u8| {
            let mut bytes = [0_u8; 16];
            bytes[15] = high;
            bytes[0] = 7; // a payload
            Bson::Decimal128(Decimal128::from_bytes(bytes))
        };
        // Negative quiet NaN and signalling NaN, both with a payload.
        assert!(round_trips(&decimal_nan(0xfc)));
        assert!(round_trips(&decimal_nan(0x7e)));
        // But zero signs and number types still count.
        assert!(!same_value(&Bson::Double(0.0), &Bson::Double(-0.0)));
        assert!(!same_value(&Bson::Int32(1), &Bson::Int64(1)));
        assert!(!same_document(
            &doc! {"a": 1, "b": 2},
            &doc! {"b": 2, "a": 1}
        ));
    }

    fn arb_key() -> impl Strategy<Value = String> {
        // At most 3 characters, so never an Extended JSON wrapper key
        // (`$oid` and longer).
        proptest::string::string_regex("[a-z_$. 0-9\u{e9}\u{65e5}\"\\\\]{0,3}").unwrap()
    }

    fn arb_double() -> impl Strategy<Value = f64> {
        prop_oneof![
            Just(1.0),
            Just(-0.0),
            Just(0.0),
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(f64::NEG_INFINITY),
            Just(f64::MIN_POSITIVE),
            Just(5e-324),
            Just(f64::MAX),
            any::<f64>().prop_filter("NaN payloads are not kept", |f| !f.is_nan()),
        ]
    }

    fn arb_decimal() -> impl Strategy<Value = Decimal128> {
        let finite =
            (any::<bool>(), "[0-9]{1,34}", -6176_i32..=6111).prop_map(|(neg, digits, exp)| {
                let sign = if neg { "-" } else { "" };
                format!("{sign}{digits}E{exp}")
            });
        prop_oneof![
            Just("0.1".to_owned()),
            Just("-0".to_owned()),
            Just("NaN".to_owned()),
            Just("Infinity".to_owned()),
            Just("-Infinity".to_owned()),
            finite,
        ]
        .prop_filter_map("in Decimal128 range", |s| s.parse::<Decimal128>().ok())
    }

    fn arb_scalar() -> impl Strategy<Value = Bson> {
        let int64 = prop_oneof![
            Just(9_007_199_254_740_993_i64),
            Just(-9_007_199_254_740_993_i64),
            Just(1_i64),
            any::<i64>(),
        ];
        let millis = prop_oneof![
            Just(-877_i64),
            -62_135_596_800_000_i64..253_402_300_800_000,
            any::<i64>(),
        ];
        let regex = (
            "[a-z/\\\\.*\\[\\]]{0,6}",
            proptest::sample::subsequence(vec!['i', 'l', 'm', 's', 'u', 'x'], 0..=6),
        )
            .prop_map(|(pattern, options)| {
                Bson::RegularExpression(Regex {
                    pattern,
                    options: options.into_iter().collect(),
                })
            });
        prop_oneof![
            any::<[u8; 12]>().prop_map(|b| Bson::ObjectId(ObjectId::from_bytes(b))),
            arb_decimal().prop_map(Bson::Decimal128),
            any::<i32>().prop_map(Bson::Int32),
            int64.prop_map(Bson::Int64),
            arb_double().prop_map(Bson::Double),
            millis.prop_map(|ms| Bson::DateTime(bson::DateTime::from_millis(ms))),
            (
                prop_oneof![Just(0_u8), Just(4_u8)],
                proptest::collection::vec(any::<u8>(), 0..20)
            )
                .prop_map(|(sub, bytes)| Bson::Binary(Binary {
                    subtype: sub.into(),
                    bytes
                })),
            (any::<u32>(), any::<u32>())
                .prop_map(|(time, increment)| Bson::Timestamp(Timestamp { time, increment })),
            regex,
            Just(Bson::MinKey),
            Just(Bson::MaxKey),
            Just(Bson::Null),
            Just(Bson::Undefined),
            any::<bool>().prop_map(Bson::Boolean),
            any::<String>().prop_map(Bson::String),
            any::<String>().prop_map(Bson::Symbol),
            any::<String>().prop_map(Bson::JavaScriptCode),
        ]
    }

    /// Keys that may also be Extended JSON wrapper names.
    fn arb_key_or_wrapper() -> BoxedStrategy<String> {
        prop_oneof![
            4 => arb_key(),
            1 => proptest::sample::select(WRAPPER_KEYS.to_vec()).prop_map(str::to_owned),
        ]
        .boxed()
    }

    /// `j` stored as plain BSON, with no Extended JSON reading: the
    /// canonical form of a value becomes a wrapper-shaped sub-document.
    fn json_literal(j: Json) -> Bson {
        match j {
            Json::Null => Bson::Null,
            Json::Bool(b) => Bson::Boolean(b),
            Json::Number(n) => n
                .as_i64()
                .map_or_else(|| Bson::Double(n.as_f64().unwrap_or_default()), Bson::Int64),
            Json::String(s) => Bson::String(s),
            Json::Array(items) => Bson::Array(items.into_iter().map(json_literal).collect()),
            Json::Object(m) => {
                Bson::Document(m.into_iter().map(|(k, v)| (k, json_literal(v))).collect())
            }
        }
    }

    /// Scalars, wrapper-shaped sub-documents (`{"$numberLong": "5"}` stored
    /// as a plain document) and strings a wrapper accepts.
    fn arb_scalar_or_wrapper_text() -> BoxedStrategy<Bson> {
        let text = proptest::sample::select(vec![
            "65a1b2c3d4e5f60718293a4b",
            "5",
            "0.1",
            "NaN",
            "2024-01-02T03:04:05.006Z",
            "s",
        ])
        .prop_map(|t| Bson::String(t.to_owned()));
        let wrapper_shaped =
            arb_scalar().prop_filter_map("has a wrapper form", |v| match to_canonical(&v) {
                j @ Json::Object(_) => Some(json_literal(j)),
                _ => None,
            });
        prop_oneof![
            3 => arb_scalar(),
            1 => text,
            2 => wrapper_shaped,
            1 => Just(Bson::Boolean(true)),
            1 => Just(Bson::Int32(1)),
        ]
        .boxed()
    }

    fn arb_bson_with(
        keys: BoxedStrategy<String>,
        scalars: BoxedStrategy<Bson>,
        depth: u32,
    ) -> impl Strategy<Value = Bson> {
        scalars.prop_recursive(depth, 64, 6, move |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..6).prop_map(Bson::Array),
                proptest::collection::vec((keys.clone(), inner), 0..6)
                    .prop_map(|fields| Bson::Document(fields.into_iter().collect())),
            ]
        })
    }

    fn arb_document_with(
        keys: BoxedStrategy<String>,
        scalars: BoxedStrategy<Bson>,
        depth: u32,
    ) -> impl Strategy<Value = Document> {
        proptest::collection::vec((keys.clone(), arb_bson_with(keys, scalars, depth)), 0..8)
            .prop_map(|fields| fields.into_iter().collect())
    }

    fn arb_document(depth: u32) -> impl Strategy<Value = Document> {
        arb_document_with(arb_key().boxed(), arb_scalar().boxed(), depth)
    }

    proptest! {
        #[test]
        fn shell_json_roundtrip_preserves_every_bson_type(doc in arb_document(4)) {
            let text = format(&Bson::Document(doc.clone()), true);
            let back = parse(&text, JsonInput::Document).unwrap();
            prop_assert_eq!(bson::to_vec(&back)?, bson::to_vec(&doc)?);
            let compact = format(&Bson::Document(doc.clone()), false);
            let back = parse(&compact, JsonInput::Document).unwrap();
            prop_assert_eq!(bson::to_vec(&back)?, bson::to_vec(&doc)?);
            prop_assert!(round_trips(&Bson::Document(doc)));
        }

        #[test]
        fn round_trips_is_true_only_for_documents_that_read_back_identical(
            doc in arb_document_with(arb_key_or_wrapper(), arb_scalar_or_wrapper_text(), 3)
        ) {
            // The generated NaNs are the canonical ones, so identical bytes
            // is the same test as equality modulo NaN.
            let text = format(&Bson::Document(doc.clone()), true);
            let identical = match parse(&text, JsonInput::Value) {
                Ok(back) => bson::to_vec(&back).ok() == Some(bson::to_vec(&doc)?),
                Err(_) => false,
            };
            prop_assert_eq!(round_trips(&Bson::Document(doc)), identical);
        }
    }
}
