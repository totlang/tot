use std::borrow::Cow;
use std::collections::HashSet;

use crate::error::{Error, Span};
use crate::lex::{Dialect, Token, TokenKind, cook, tokenize};
use crate::value::{Float, Integer, Map, Value};

/// Recursion limit, so that pathological nesting is a diagnostic rather than a stack overflow.
pub(crate) const MAX_DEPTH: usize = 128;

/// Parse a tot document.
///
/// The top level is an object body with the braces left off, unless the entire input is a
/// single value — which is what lets JSON documents with a scalar or array root parse.
pub fn parse(src: &str) -> Result<Value, Error> {
    from_tokens(src, &tokenize(src, Dialect::Data)?)
}

/// Parse text that sits where a value goes — a command-line argument, a field in another
/// format — rather than a whole file.
///
/// The grammar is a document's, so `host "::" port 80` is an object here exactly as it is at
/// the top of a file, and anything [`format_value`](crate::format_value) writes reads back.
/// The one difference is the diagnostic. A lone bareword in a file is most likely a key whose
/// value was forgotten, and [`parse`] says so; in a value position there is no key to blame,
/// so it is reported as a string that needs its quotes.
///
/// ```
/// assert!(tot::parse("svc").unwrap_err().message.contains("has no value"));
/// assert!(tot::parse_value("svc").unwrap_err().message.contains("must be quoted"));
/// ```
pub fn parse_value(src: &str) -> Result<Value, Error> {
    Parser::new(src, &tokenize(src, Dialect::Data)?, Context::Value, Build).document()
}

/// Parses an already-tokenized document, for callers that walk the same tokens twice.
pub(crate) fn from_tokens(src: &str, tokens: &[Token]) -> Result<Value, Error> {
    Parser::new(src, tokens, Context::Document, Build).document()
}

/// Checks that already-tokenized source is well formed, in whichever language it is written.
///
/// The formatter and the linter each build their own tree afterwards and need to know the
/// tokens are sound first; this is the one place that knows which parser answers that for
/// which dialect, so neither of them has to.
pub(crate) fn validate(src: &str, tokens: &[Token], dialect: Dialect) -> Result<(), Error> {
    match dialect {
        Dialect::Data => Parser::new(src, tokens, Context::Document, Check::default()).document(),
        Dialect::Template => crate::template::validate(src, tokens),
    }
}

/// What a parse keeps.
///
/// The grammar, the depth limit, and every diagnostic belong to [`Parser`]; a sink is handed
/// the pieces and decides what to make of them. There are two because there are two questions.
/// [`parse`] wants the value. The formatter and the linter want to know only that there is
/// one, since each builds a tree of its own from the same tokens straight after — and building
/// a `Value` to answer that meant allocating a whole document in order to drop it.
///
/// One walk with two sinks, rather than a second walk that checks, so that what `tot fmt`
/// accepts and what `tot get` reads cannot come apart.
trait Sink<'a> {
    type Value;
    type Object;
    type Array;

    fn literal(&mut self, literal: Literal, text: &'a str) -> Self::Value;
    fn string(&mut self, src: &'a str, token: Token) -> Self::Value;
    fn object(&mut self) -> Self::Object;
    /// Adds a member, or hands the key back if the object already has one by that name.
    fn member(
        &mut self,
        object: &mut Self::Object,
        key: Cow<'a, str>,
        value: Self::Value,
    ) -> Result<(), Cow<'a, str>>;
    fn finish_object(&mut self, object: Self::Object) -> Self::Value;
    fn array(&mut self) -> Self::Array;
    fn element(&mut self, array: &mut Self::Array, value: Self::Value);
    fn finish_array(&mut self, array: Self::Array) -> Self::Value;
}

/// Keeps everything: the sink behind [`parse`].
struct Build;

impl<'a> Sink<'a> for Build {
    type Value = Value;
    type Object = Map;
    type Array = Vec<Value>;

    fn literal(&mut self, literal: Literal, text: &'a str) -> Value {
        literal.value(text)
    }

    fn string(&mut self, src: &'a str, token: Token) -> Value {
        Value::String(cook(src, token).into_owned())
    }

    fn object(&mut self) -> Map {
        Map::new()
    }

    fn member(
        &mut self,
        object: &mut Map,
        key: Cow<'a, str>,
        value: Value,
    ) -> Result<(), Cow<'a, str>> {
        if object.contains_key(&key) {
            return Err(key);
        }
        object.push_unique(key.into_owned(), value);
        Ok(())
    }

    fn finish_object(&mut self, object: Map) -> Value {
        Value::Object(object)
    }

    fn array(&mut self) -> Vec<Value> {
        Vec::new()
    }

    fn element(&mut self, array: &mut Vec<Value>, value: Value) {
        array.push(value);
    }

    fn finish_array(&mut self, array: Vec<Value>) -> Value {
        Value::Array(array)
    }
}

/// Keeps nothing but the keys of the objects still open, since a duplicate is an error whether
/// or not anyone wants the value.
#[derive(Default)]
struct Check<'a> {
    /// Key sets that finished objects are done with. An object takes one from here before it
    /// makes one, so a document costs a set for each level of nesting rather than one for
    /// each object.
    spare: Vec<Keys<'a>>,
}

/// The keys one object has so far. They borrow from the source unless a key had an escape in
/// it, so collecting them allocates nothing.
#[derive(Default)]
struct Keys<'a> {
    /// Searched by scanning, which beats hashing while there are few.
    few: Vec<Cow<'a, str>>,
    /// Takes over from `few` once an object outgrows it, and is empty until then.
    many: HashSet<Cow<'a, str>>,
}

/// How many keys an object has before they are worth hashing.
const SCANNED_KEYS: usize = 16;

/// The largest set worth keeping for the next object. Clearing a hash set costs its capacity,
/// not its length, so handing one huge object's set to every object after it would make each
/// of those pay for the huge one again.
const SPARE_KEYS: usize = 1024;

impl<'a> Sink<'a> for Check<'a> {
    type Value = ();
    type Object = Keys<'a>;
    type Array = ();

    fn literal(&mut self, _: Literal, _: &'a str) {}

    fn string(&mut self, _: &'a str, _: Token) {}

    fn object(&mut self) -> Keys<'a> {
        self.spare.pop().unwrap_or_default()
    }

    fn member(
        &mut self,
        keys: &mut Keys<'a>,
        key: Cow<'a, str>,
        (): (),
    ) -> Result<(), Cow<'a, str>> {
        if keys.many.is_empty() {
            if keys.few.contains(&key) {
                return Err(key);
            }
            if keys.few.len() < SCANNED_KEYS {
                keys.few.push(key);
                return Ok(());
            }
            keys.many.extend(keys.few.drain(..));
        }
        match keys.many.replace(key) {
            Some(key) => Err(key),
            None => Ok(()),
        }
    }

    fn finish_object(&mut self, mut keys: Keys<'a>) {
        keys.few.clear();
        if keys.many.capacity() > SPARE_KEYS {
            keys.many = HashSet::new();
        } else {
            keys.many.clear();
        }
        self.spare.push(keys);
    }

    fn array(&mut self) {}

    fn element(&mut self, (): &mut (), (): ()) {}

    fn finish_array(&mut self, (): ()) {}
}

/// Where the text came from. This changes no grammar — only which of two readings of a lone
/// bareword the diagnostic assumes.
#[derive(Clone, Copy, PartialEq)]
enum Context {
    Document,
    Value,
}

struct Parser<'a, 't, S> {
    src: &'a str,
    tokens: &'t [Token],
    pos: usize,
    depth: usize,
    context: Context,
    sink: S,
}

impl<'a, 't, S: Sink<'a>> Parser<'a, 't, S> {
    fn new(src: &'a str, tokens: &'t [Token], context: Context, sink: S) -> Self {
        Parser {
            src,
            tokens,
            pos: 0,
            depth: 0,
            context,
            sink,
        }
    }

    fn document(&mut self) -> Result<S::Value, Error> {
        if self.tokens.is_empty() {
            let object = self.sink.object();
            return Ok(self.sink.finish_object(object));
        }

        // `{` and `[` can never begin a key, so a document that opens with one is that value.
        if matches!(self.tokens[0].kind, TokenKind::LBrace | TokenKind::LBracket) {
            let value = self.value()?;
            if let Some(token) = self.tokens.get(self.pos) {
                return Err(Error::new(
                    token.span,
                    format!(
                        "unexpected {} after the top-level value",
                        token.kind.describe()
                    ),
                ));
            }
            return Ok(value);
        }

        // A lone scalar is a scalar document. A lone bareword that isn't a literal is much
        // more likely a key whose value was forgotten, so say that instead.
        if self.tokens.len() == 1 {
            let token = self.tokens[0];
            let span = token.span;
            return match token.kind {
                TokenKind::Str { .. } => Ok(self.sink.string(self.src, token)),
                TokenKind::Bareword => match classify(self.text(span)) {
                    Some(literal) => Ok(self.sink.literal(literal, self.text(span))),
                    // Blame the key only where there could be one.
                    None if self.context == Context::Value => Err(bad_value(span, self.text(span))),
                    None => Err(lone_bareword(span, self.text(span))),
                },
                kind => Err(Error::new(span, format!("unexpected {}", kind.describe()))),
            };
        }

        let object = self.members(None)?;
        Ok(self.sink.finish_object(object))
    }

    fn text(&self, span: Span) -> &'a str {
        &self.src[span.start..span.end]
    }

    /// Parses `key value` pairs. `open` is the span of the `{` when parsing an object body,
    /// and `None` at the top level, where EOF terminates instead of `}`.
    fn members(&mut self, open: Option<Span>) -> Result<S::Object, Error> {
        let mut object = self.sink.object();
        loop {
            match self.tokens.get(self.pos) {
                None => {
                    return match open {
                        Some(open) => {
                            Err(Error::new(open, "unclosed `{`")
                                .with_help("expected a matching `}`"))
                        }
                        None => Ok(object),
                    };
                }
                Some(token) if matches!(token.kind, TokenKind::RBrace) => {
                    if open.is_none() {
                        return Err(Error::new(token.span, "unexpected `}`")
                            .with_help("there is no open `{` to close"));
                    }
                    self.pos += 1;
                    return Ok(object);
                }
                _ => {}
            }

            let token = self.tokens[self.pos];
            let key_span = token.span;
            let key = match token.kind {
                TokenKind::Str { .. } | TokenKind::Bareword => cook(self.src, token),
                kind => {
                    return Err(Error::new(
                        key_span,
                        format!("expected a key, found {}", kind.describe()),
                    ));
                }
            };
            self.pos += 1;

            // Report a missing value against its key. Blaming EOF is what makes an
            // unseparated syntax miserable to debug.
            let at_end = match self.tokens.get(self.pos) {
                None => true,
                Some(token) => open.is_some() && matches!(token.kind, TokenKind::RBrace),
            };
            if at_end {
                return Err(missing_value(key_span, &key));
            }

            let value = self.value()?;
            if let Err(key) = self.sink.member(&mut object, key, value) {
                return Err(Error::new(key_span, format!("duplicate key `{key}`"))
                    .with_help("tot rejects duplicate keys rather than picking a winner"));
            }
        }
    }

    fn value(&mut self) -> Result<S::Value, Error> {
        let Some(&token) = self.tokens.get(self.pos) else {
            let end = Span::new(self.src.len(), self.src.len());
            return Err(Error::new(end, "expected a value, found end of input"));
        };
        let span = token.span;
        match token.kind {
            TokenKind::Str { .. } => {
                self.pos += 1;
                Ok(self.sink.string(self.src, token))
            }
            TokenKind::Bareword => match classify(self.text(span)) {
                Some(literal) => {
                    self.pos += 1;
                    Ok(self.sink.literal(literal, self.text(span)))
                }
                None => Err(bad_value(span, self.text(span))),
            },
            TokenKind::LBrace => {
                self.pos += 1;
                self.enter(span)?;
                let object = self.members(Some(span))?;
                self.depth -= 1;
                Ok(self.sink.finish_object(object))
            }
            TokenKind::LBracket => {
                self.pos += 1;
                self.enter(span)?;
                let mut items = self.sink.array();
                loop {
                    match self.tokens.get(self.pos) {
                        None => {
                            return Err(Error::new(span, "unclosed `[`")
                                .with_help("expected a matching `]`"));
                        }
                        Some(token) if matches!(token.kind, TokenKind::RBracket) => {
                            self.pos += 1;
                            break;
                        }
                        _ => {
                            let value = self.value()?;
                            self.sink.element(&mut items, value);
                        }
                    }
                }
                self.depth -= 1;
                Ok(self.sink.finish_array(items))
            }
            kind => Err(Error::new(
                span,
                format!("expected a value, found {}", kind.describe()),
            )),
        }
    }

    fn enter(&mut self, span: Span) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Error::new(
                span,
                format!("maximum nesting depth of {MAX_DEPTH} exceeded"),
            ));
        }
        Ok(())
    }
}

/// The diagnostic for a bareword that is the whole of a file and is not a value.
///
/// In a file a lone bareword is most likely a key whose value was forgotten, so that is what it
/// is reported as. A number-shaped lexeme is the exception: it produced no value because it is
/// out of range, which is the same mistake in either position. Shared with the template parser,
/// since a `.tott` file is a file too.
pub(crate) fn lone_bareword(span: Span, text: &str) -> Error {
    if number_lexeme(text).is_some() {
        bad_value(span, text)
    } else {
        missing_value(span, text)
    }
}

pub(crate) fn missing_value(span: Span, key: &str) -> Error {
    Error::new(span, format!("key `{key}` has no value"))
        .with_help("every key must be followed by a value")
}

pub(crate) fn bad_value(span: Span, text: &str) -> Error {
    // Grammatically a number, so the only way it reached here is by being out of range.
    if number_lexeme(text) == Some(Literal::Float) {
        return Error::new(span, format!("`{text}` is outside the range of a float")).with_help(
            "tot has no infinity, so it has no way to write this; the largest finite \
                 value is about 1.8e308",
        );
    }
    if text.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) {
        Error::new(span, format!("`{text}` is not a valid number")).with_help(format!(
            "tot uses the JSON number grammar: no leading zeros, no leading `+`, no hex, no \
             underscores. Write `\"{text}\"` to keep it as a string"
        ))
    } else {
        Error::new(span, "expected a value; string values must be quoted")
            .with_help(format!("write `\"{text}\"`"))
    }
}

/// A bareword that is a value: `true`, `false`, `null`, or a number.
///
/// Shared with the template parser, so a number means the same thing in a `.tott` file as in a
/// `.tot` one — the two dialects differ in exactly one character pair, and this is what keeps
/// that true of the grammar below the tokens as well.
pub(crate) fn literal(text: &str) -> Option<Value> {
    classify(text).map(|literal| literal.value(text))
}

/// Which value a bareword is, decided before anything is built from it — a sink that keeps
/// nothing needs the answer and not the value.
#[derive(Clone, Copy, PartialEq)]
enum Literal {
    Null,
    Bool(bool),
    Integer,
    Float,
}

impl Literal {
    /// The value, given the text it was classified from.
    fn value(self, text: &str) -> Value {
        match self {
            Literal::Null => Value::Null,
            Literal::Bool(b) => Value::Bool(b),
            Literal::Integer => Value::Integer(Integer::from_lexeme(text)),
            Literal::Float => Value::Float(Float::from_lexeme(text)),
        }
    }
}

/// Validates and classifies a literal, rejecting a float no `f64` can hold.
///
/// An integer keeps its lexeme and so has no range limit, but a float has to denote a real
/// `f64` — tot has no way to write an infinity, so a lexeme that means one has no value in
/// the language. Letting `1e999` through would produce a document that parses and formats but
/// that no converter can write.
fn classify(text: &str) -> Option<Literal> {
    match text {
        "true" => Some(Literal::Bool(true)),
        "false" => Some(Literal::Bool(false)),
        "null" => Some(Literal::Null),
        _ => {
            let literal = number_lexeme(text)?;
            if literal == Literal::Float && !text.parse::<f64>().is_ok_and(f64::is_finite) {
                return None;
            }
            Some(literal)
        }
    }
}

/// The grammar alone, with no range check.
///
/// ```text
/// number = "-"? ( digits ("." [0-9]*)? | "." [0-9]+ ) ([eE] [+-]? [0-9]+)?
/// digits = "0" | [1-9][0-9]*
/// ```
///
/// A superset of the JSON grammar: `1.` and `.1` are also accepted. Leading zeros stay a
/// parse error so that `01234` has to be a string. The result is a [`Literal::Float`] if there
/// was a `.` or an exponent and a [`Literal::Integer`] otherwise.
fn number_lexeme(text: &str) -> Option<Literal> {
    let b = text.as_bytes();
    let mut i = 0;
    let mut is_float = false;

    if b.first() == Some(&b'-') {
        i += 1;
    }

    let int_start = i;
    if b.get(i) == Some(&b'0') {
        i += 1;
        if b.get(i).is_some_and(u8::is_ascii_digit) {
            return None; // leading zero
        }
    } else {
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    let has_int = i > int_start;

    if b.get(i) == Some(&b'.') {
        is_float = true;
        i += 1;
        let frac_start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if !has_int && i == frac_start {
            return None; // a `.` needs digits on at least one side
        }
    } else if !has_int {
        return None;
    }

    if matches!(b.get(i), Some(b'e' | b'E')) {
        is_float = true;
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp_start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }

    if i != b.len() {
        return None;
    }
    Some(if is_float {
        Literal::Float
    } else {
        Literal::Integer
    })
}
