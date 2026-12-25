//! Templates: `.tott` files, which are built into `.tot` documents.
//!
//! **The data language does not change.** A `.tot` file still denotes a value you can see by
//! reading it, and no consumer of tot has to become an evaluator. Everything here happens in
//! a separate file type, at build time, and what gets committed and read is ordinary tot.
//!
//! ```tott
//! name     "example-service"
//! replicas (if (param "prod") 5 1)
//! image    (str "registry.example/" (param "name") ":" (param "tag"))
//! regions  (import "regions.tot")
//! hosts    (map (str (it) ".example.net") (import "regions.tot"))
//! port     (get "listen.port" (import "base.tot") 8080)
//! ```
//!
//! A form is `(head arg…)`, evaluated once and replaced by its value. Parens are the sigil
//! because **parens never appear in data**, so computation is distinguishable from data by
//! looking — the same reason a `(str …)` form is preferred to `"${name}"` interpolation, which
//! would make every string potentially computed and force a reader to scan for it.
//!
//! There are seven forms and no way to define an eighth. That is the discipline the whole
//! design rests on: the moment a template file can define a function, people write libraries,
//! and a configuration file becomes a program that has to be read as one.
//!
//! | form | |
//! |---|---|
//! | `(param "name")` | a build parameter, or an error if it was not set |
//! | `(param "name" default)` | …or `default` if it was not set |
//! | `(if cond then else)` | `cond` must be a boolean; only the branch taken is evaluated |
//! | `(str a b …)` | joins strings and numbers into one string |
//! | `(import "file")` | that file's value, read relative to the file importing it |
//! | `(get path value)` | the value at `path` inside `value` |
//! | `(get path value default)` | …or `default` when there is nothing there |
//! | `(map body list)` | `body` evaluated once per element of `list` |
//! | `(it)` | the element the enclosing `(map …)` is on |
//!
//! `it` is the one that had to be argued for, since a fixed form set stops being fixed the
//! moment a form is added for convenience. `map` applies something to each element, and that
//! something needs a way to say *the element* — so the placeholder is a form rather than a bare
//! `_`, because the sentence the paren sigil rests on is that everything computed is inside
//! parens and everything outside them is not. `_` would have been shorter and would have broken
//! it.
//!
//! A `map` may not appear inside another `map`'s **body**, which is what keeps `(it)` free of a
//! shadowing rule: it names the element of exactly one `map`, and there is only ever one to
//! name. (In the *list* argument it is fine — that one finishes before the body ever runs.) An
//! import is a wall for the same reason: an imported file is parsed on its own, so `(it)` in it
//! is an error rather than a reach into whatever imported it.
//!
//! ```
//! use tot::template::{Params, Template};
//!
//! let template = Template::parse(r#"replicas (if (param "prod") 5 1)"#).unwrap();
//!
//! let mut params = Params::new();
//! params.set("prod", tot::Value::Bool(true));
//!
//! let built = template.evaluate(&params).unwrap();
//! assert_eq!(tot::format_value(&built), "replicas 5\n");
//! ```

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::error::{Error, Span};
use crate::lex::{Dialect, Token, TokenKind, cook, tokenize};
use crate::parse::{MAX_DEPTH, bad_value, literal, lone_bareword, missing_value};
use crate::path::{Path, kind};
use crate::value::{Map, Value, nesting};

/// How deep imports may nest. A cycle is caught by name and reported as one; this is the
/// backstop for a chain that is merely absurd.
const MAX_IMPORTS: usize = 32;

/// How many members an object may have before a duplicate key is looked for in a set rather
/// than by scanning the ones already read. Below this the scan is faster and allocates
/// nothing; above it the scan is quadratic, and a generated template has tens of thousands.
const SCANNED_MEMBERS: usize = 16;

// --- the tree ---------------------------------------------------------------------------------

/// A parsed template.
///
/// It carries its own source and name so that a failure anywhere in a build — including inside
/// a file three imports deep — can still draw a caret in the right place.
#[derive(Debug, Clone)]
pub struct Template {
    root: Node,
    name: String,
    source: String,
}

/// One node of a template, and where it was written.
#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    span: Span,
}

#[derive(Debug, Clone)]
enum Kind {
    /// A subtree with no form anywhere inside it. Collapsing these is what makes evaluating
    /// the untouched parts of a document a clone rather than a walk.
    Literal(Value),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
    Form(Form),
}

#[derive(Debug, Clone)]
struct Form {
    head: Head,
    args: Vec<Node>,
    /// A `get`'s path, when it was written down rather than computed. Parsing it with the
    /// template is what makes a malformed one a parse error, and what keeps a `get` in a
    /// `map`'s body from parsing the same text once per element.
    path: Option<Path>,
}

/// Every form, named once, so that no diagnostic listing them can drift from the set.
const FORMS: &str = "param, if, str, import, get, map, and it";

/// The forms. There are seven, and adding an eighth should be a deliberate decision rather
/// than a convenience.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Head {
    Param,
    If,
    Str,
    Import,
    Get,
    Map,
    It,
}

impl Head {
    fn parse(name: &str) -> Option<Head> {
        match name {
            "param" => Some(Head::Param),
            "if" => Some(Head::If),
            "str" => Some(Head::Str),
            "import" => Some(Head::Import),
            "get" => Some(Head::Get),
            "map" => Some(Head::Map),
            "it" => Some(Head::It),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Head::Param => "param",
            Head::If => "if",
            Head::Str => "str",
            Head::Import => "import",
            Head::Get => "get",
            Head::Map => "map",
            Head::It => "it",
        }
    }

    /// The number of arguments allowed, as `(least, most)`. `None` is variadic.
    fn arity(self) -> (usize, Option<usize>) {
        match self {
            Head::Param => (1, Some(2)),
            Head::If => (3, Some(3)),
            Head::Str => (0, None),
            Head::Import => (1, Some(1)),
            Head::Get => (2, Some(3)),
            Head::Map => (2, Some(2)),
            Head::It => (0, Some(0)),
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Head::Param => "write `(param \"name\")`, or `(param \"name\" default)`",
            Head::If => {
                "write `(if condition then else)`; both branches are required, \
                         because a form is replaced by its value and there is no value for \
                         a branch that was not written"
            }
            Head::Str => "write `(str a b …)`",
            Head::Import => "write `(import \"file.tot\")`",
            Head::Get => {
                "write `(get \"listen.port\" value)`, or \
                 `(get \"listen.port\" value default)` for a value that may not have it"
            }
            Head::Map => {
                "write `(map body list)`; the body is evaluated once per element, \
                 with `(it)` standing for the element"
            }
            Head::It => "write `(it)`, which takes nothing: it is the element `map` is on",
        }
    }

    /// Whether this form's first argument has to be written down rather than computed.
    ///
    /// A parameter's name and an import's path are both statically visible on purpose: it is
    /// what lets a reader see which parameters a template needs and which files it pulls in,
    /// without running it.
    fn first_arg_is_literal(self) -> bool {
        matches!(self, Head::Param | Head::Import)
    }
}

// --- parsing ----------------------------------------------------------------------------------

impl Template {
    /// Parse a template.
    ///
    /// ```
    /// assert!(tot::template::Template::parse(r#"a (str "x" 1)"#).is_ok());
    /// assert!(tot::template::Template::parse("a (nope)").is_err());
    /// ```
    pub fn parse(src: &str) -> Result<Template, Error> {
        Template::parse_named(src, "<template>")
    }

    /// Parse a template, naming the file it came from for diagnostics.
    pub fn parse_named(src: &str, name: &str) -> Result<Template, Error> {
        Ok(Template {
            root: parse_root(src)?,
            name: name.to_string(),
            source: src.to_string(),
        })
    }

    /// What this template is called in diagnostics.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this template has no forms in it, and so is already a document.
    pub fn is_data(&self) -> bool {
        matches!(self.root.kind, Kind::Literal(_))
    }
}

/// The tree of a template, without the name and the copy of the source a [`Template`] carries.
/// An import already holds both for the file it is reading.
fn parse_root(src: &str) -> Result<Node, Error> {
    let tokens = tokenize(src, Dialect::Template)?;
    Parser {
        src,
        tokens: &tokens,
        pos: 0,
        depth: 0,
        in_body: false,
    }
    .document()
}

/// Checks that an already-tokenized template is well formed, for a caller that walks the same
/// tokens twice — the formatter validates before building its own tree, exactly as it does for
/// a document.
pub(crate) fn validate(src: &str, tokens: &[Token]) -> Result<(), Error> {
    Parser {
        src,
        tokens,
        pos: 0,
        depth: 0,
        in_body: false,
    }
    .document()
    .map(|_| ())
}

/// The template grammar is the data grammar plus one production — a form, wherever a value
/// goes. It is a separate walk rather than a mode on [`crate::parse`] because it builds a
/// different tree: a `Value` is data, and a form is not, so a form must not be able to appear
/// in one. The pieces below the tree shape — the number grammar, escapes, and the two
/// diagnostics for a bareword in value position — are shared.
struct Parser<'a, 't> {
    src: &'a str,
    tokens: &'t [Token],
    pos: usize,
    depth: usize,
    /// Whether the position being parsed is inside a `(map …)`'s body, which is the only place
    /// `(it)` means anything and the one place a `map` may not appear. Tracking it here is what
    /// makes both of those a parse error — caught by `tot check`, rather than at build time.
    in_body: bool,
}

impl<'a> Parser<'a, '_> {
    fn document(&mut self) -> Result<Node, Error> {
        if self.tokens.is_empty() {
            return Ok(Node {
                kind: Kind::Literal(Value::Object(Map::new())),
                span: Span::new(0, 0),
            });
        }

        // A lone bareword in a file is most likely a key that lost its value, in a template
        // exactly as in a document.
        if self.tokens.len() == 1 && self.tokens[0].kind == TokenKind::Bareword {
            let span = self.tokens[0].span;
            return match literal(self.text(span)) {
                Some(value) => Ok(Node {
                    kind: Kind::Literal(value),
                    span,
                }),
                None => Err(lone_bareword(span, self.text(span))),
            };
        }

        // `{`, `[`, and now `(` can never begin a key, so a document that opens with one is
        // that value. A lone token is a scalar document, as in `.tot`.
        let opens_a_value = matches!(
            self.tokens[0].kind,
            TokenKind::LBrace | TokenKind::LBracket | TokenKind::LParen
        );
        if opens_a_value || self.tokens.len() == 1 {
            let is_form = self.tokens[0].kind == TokenKind::LParen;
            let node = self.value()?;
            if let Some(token) = self.tokens.get(self.pos) {
                // A form with a value after it is someone reaching for a computed key, or for
                // splicing an import's members into the document. Neither is a thing, and
                // saying so beats reporting the value that followed as a surprise.
                if is_form {
                    return Err(Error::new(node.span, "a form cannot be a key").with_help(
                        "a form goes where a value goes; splicing one document's members into \
                         another is what `tot merge` is for",
                    ));
                }
                return Err(Error::new(
                    token.span,
                    format!(
                        "unexpected {} after the top-level value",
                        token.kind.describe()
                    ),
                ));
            }
            return Ok(node);
        }

        let start = self.tokens[0].span.start;
        let members = self.members(None)?;
        Ok(object(members, Span::new(start, self.src.len())))
    }

    fn text(&self, span: Span) -> &'a str {
        &self.src[span.start..span.end]
    }

    fn members(&mut self, open: Option<Span>) -> Result<Vec<(String, Node)>, Error> {
        let mut members: Vec<(String, Node)> = Vec::new();
        // The keys read so far, once there are too many to scan for each new one.
        let mut seen: Option<HashSet<String>> = None;
        loop {
            match self.tokens.get(self.pos) {
                None => {
                    return match open {
                        Some(open) => {
                            Err(Error::new(open, "unclosed `{`")
                                .with_help("expected a matching `}`"))
                        }
                        None => Ok(members),
                    };
                }
                Some(token) if matches!(token.kind, TokenKind::RBrace) => {
                    if open.is_none() {
                        return Err(Error::new(token.span, "unexpected `}`")
                            .with_help("there is no open `{` to close"));
                    }
                    self.pos += 1;
                    return Ok(members);
                }
                _ => {}
            }

            let token = self.tokens[self.pos];
            let key_span = token.span;
            let key = match token.kind {
                TokenKind::Str { .. } | TokenKind::Bareword => cook(self.src, token).into_owned(),
                // A computed key would make the shape of a document depend on evaluating it,
                // and the shape is what a reader most needs to see without running anything.
                TokenKind::LParen => {
                    return Err(Error::new(key_span, "a form cannot be a key")
                        .with_help("keys are written down; a form goes where a value goes"));
                }
                kind => {
                    return Err(Error::new(
                        key_span,
                        format!("expected a key, found {}", kind.describe()),
                    ));
                }
            };
            self.pos += 1;

            let at_end = match self.tokens.get(self.pos) {
                None => true,
                Some(token) => open.is_some() && matches!(token.kind, TokenKind::RBrace),
            };
            if at_end {
                return Err(missing_value(key_span, &key));
            }

            let value = self.value()?;
            let duplicate = match &mut seen {
                Some(seen) => !seen.insert(key.clone()),
                None => members.iter().any(|(name, _)| *name == key),
            };
            if duplicate {
                return Err(Error::new(key_span, format!("duplicate key `{key}`"))
                    .with_help("tot rejects duplicate keys rather than picking a winner"));
            }
            members.push((key, value));
            if seen.is_none() && members.len() > SCANNED_MEMBERS {
                seen = Some(members.iter().map(|(name, _)| name.clone()).collect());
            }
        }
    }

    fn value(&mut self) -> Result<Node, Error> {
        let Some(&token) = self.tokens.get(self.pos) else {
            let end = Span::new(self.src.len(), self.src.len());
            return Err(Error::new(end, "expected a value, found end of input"));
        };
        let span = token.span;
        match token.kind {
            TokenKind::Str { .. } => {
                self.pos += 1;
                Ok(Node {
                    kind: Kind::Literal(Value::String(cook(self.src, token).into_owned())),
                    span,
                })
            }
            TokenKind::Bareword => match literal(self.text(span)) {
                Some(value) => {
                    self.pos += 1;
                    Ok(Node {
                        kind: Kind::Literal(value),
                        span,
                    })
                }
                None => Err(bad_value(span, self.text(span))),
            },
            TokenKind::LBrace => {
                self.pos += 1;
                self.enter(span)?;
                let members = self.members(Some(span))?;
                self.depth -= 1;
                let end = self.tokens[self.pos - 1].span.end;
                Ok(object(members, Span::new(span.start, end)))
            }
            TokenKind::LBracket => {
                self.pos += 1;
                self.enter(span)?;
                let mut items = Vec::new();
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
                        _ => items.push(self.value()?),
                    }
                }
                self.depth -= 1;
                let end = self.tokens[self.pos - 1].span.end;
                Ok(array(items, Span::new(span.start, end)))
            }
            TokenKind::LParen => {
                self.enter(span)?;
                let node = self.form(span)?;
                self.depth -= 1;
                Ok(node)
            }
            kind => Err(Error::new(
                span,
                format!("expected a value, found {}", kind.describe()),
            )),
        }
    }

    /// A `(head arg…)` form. The current token is the `(`.
    fn form(&mut self, open: Span) -> Result<Node, Error> {
        self.pos += 1;

        let Some(token) = self.tokens.get(self.pos) else {
            return Err(Error::new(open, "unclosed `(`").with_help("expected a matching `)`"));
        };
        let head_span = token.span;
        let head = match &token.kind {
            TokenKind::Bareword => {
                let name = self.text(head_span);
                Head::parse(name).ok_or_else(|| {
                    Error::new(head_span, format!("`{name}` is not a form")).with_help(format!(
                        "the forms are {FORMS}; there is no way to define another"
                    ))
                })?
            }
            TokenKind::RParen => {
                return Err(Error::new(
                    Span::new(open.start, head_span.end),
                    "a form needs a name",
                )
                .with_help(format!("the forms are {FORMS}")));
            }
            kind => {
                return Err(Error::new(
                    head_span,
                    format!(
                        "a form begins with its name, but this is {}",
                        kind.describe()
                    ),
                )
                .with_help(format!("the forms are {FORMS}")));
            }
        };
        self.pos += 1;

        // Whether this form itself is inside some enclosing `map`'s body. Read before the
        // arguments, because parsing them moves the flag and puts it back.
        let in_body = self.in_body;

        let mut args = Vec::new();
        let close = loop {
            match self.tokens.get(self.pos) {
                None => {
                    return Err(
                        Error::new(open, "unclosed `(`").with_help("expected a matching `)`")
                    );
                }
                Some(token) if matches!(token.kind, TokenKind::RParen) => {
                    let end = token.span.end;
                    self.pos += 1;
                    break end;
                }
                _ => {
                    // A `map`'s first argument is its body, and the body is the whole extent of
                    // what `(it)` means. Its second is an ordinary value in the scope the `map`
                    // itself sits in.
                    if head == Head::Map {
                        self.in_body = args.is_empty();
                    }
                    let arg = self.value();
                    self.in_body = in_body;
                    args.push(arg?);
                }
            }
        };

        let span = Span::new(open.start, close);

        // Where a form may stand, before whether it is well formed: `(it 1)` outside a `map` is
        // better answered by saying there is no element here than by counting its arguments.
        if head == Head::It && !in_body {
            return Err(
                Error::new(span, "`it` is only meaningful inside a `(map …)`").with_help(
                    "`(it)` is the element a `map` is working on, and there is no `map` here; \
                     an imported file is parsed on its own, so `(it)` in one cannot reach the \
                     file that imported it",
                ),
            );
        }
        if head == Head::Map && in_body {
            return Err(
                Error::new(span, "a `map` cannot appear inside another `map`'s body").with_help(
                    "`(it)` names the element of one `map`, and in a body there would be two; \
                     a `map` in the list argument of another is fine, since that one finishes \
                     before the body runs",
                ),
            );
        }

        let (least, most) = head.arity();
        if args.len() < least || most.is_some_and(|most| args.len() > most) {
            // The noun is on the "takes" side, so the count alone reads better on the other.
            let given = match args.len() {
                0 => "none".to_string(),
                n => n.to_string(),
            };
            return Err(Error::new(
                span,
                format!(
                    "`{}` takes {}, but was given {given}",
                    head.name(),
                    arity(least, most),
                ),
            )
            .with_help(head.usage()));
        }

        // The one static check a form gets: a name or a path that is computed would not be
        // visible to a reader, and the whole point of these two is that they are.
        if head.first_arg_is_literal() && !matches!(args[0].kind, Kind::Literal(Value::String(_))) {
            let what = if head == Head::Param { "name" } else { "path" };
            return Err(Error::new(
                args[0].span,
                format!("a {}'s {what} has to be written down", head.name()),
            )
            .with_help(format!(
                "write a quoted string, so a reader can see which {} a template needs \
                 without running it",
                if head == Head::Param {
                    "parameters"
                } else {
                    "files"
                }
            )));
        }

        // A path may be computed, which is the ordinary reason to want `get`. One that was
        // written down is as checkable as any other literal, though, and waiting for a build
        // to say it is malformed would leave `tot check` passing a template that cannot build.
        let path = match (head, args.first()) {
            (Head::Get, Some(first)) => match &first.kind {
                Kind::Literal(Value::String(text)) => {
                    Some(Path::parse(text).map_err(|error| not_a_path(first.span, text, error))?)
                }
                Kind::Literal(other) => return Err(not_a_string(first.span, other)),
                _ => None,
            },
            _ => None,
        };

        Ok(Node {
            kind: Kind::Form(Form { head, args, path }),
            span,
        })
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

/// Builds an array node, collapsing it to a literal when nothing inside it is computed.
fn array(items: Vec<Node>, span: Span) -> Node {
    if items.iter().all(|node| node.is_literal()) {
        let values = items.into_iter().map(Node::into_literal).collect();
        return Node {
            kind: Kind::Literal(Value::Array(values)),
            span,
        };
    }
    Node {
        kind: Kind::Array(items),
        span,
    }
}

/// Builds an object node, collapsing it to a literal when nothing inside it is computed.
fn object(members: Vec<(String, Node)>, span: Span) -> Node {
    if members.iter().all(|(_, node)| node.is_literal()) {
        let mut map = Map::new();
        for (key, node) in members {
            map.insert(key, node.into_literal());
        }
        return Node {
            kind: Kind::Literal(Value::Object(map)),
            span,
        };
    }
    Node {
        kind: Kind::Object(members),
        span,
    }
}

impl Node {
    fn is_literal(&self) -> bool {
        matches!(self.kind, Kind::Literal(_))
    }

    fn into_literal(self) -> Value {
        match self.kind {
            Kind::Literal(value) => value,
            _ => unreachable!("checked before collapsing"),
        }
    }
}

/// A `get` whose path is not a path. Parsing and building both report it, in the same words.
fn not_a_path(span: Span, text: &str, mut error: Error) -> Error {
    error.message = format!("`{text}` is not a path: {}", error.message);
    at(span, error)
}

/// A `get` whose path is some other kind of value.
fn not_a_string(span: Span, found: &Value) -> Error {
    Error::new(
        span,
        format!("a path is a string, but this is {}", kind(found)),
    )
    .with_help("a path names one value, like `listen.port` or `regions[0]`")
}

fn arity(least: usize, most: Option<usize>) -> String {
    match most {
        Some(0) if least == 0 => "no arguments".to_string(),
        Some(most) if most == least => plural(least, "argument"),
        Some(most) => format!("{least} or {most} arguments"),
        None => "any number of arguments".to_string(),
    }
}

fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

// --- parameters -------------------------------------------------------------------------------

/// The values a build was given for its `(param …)` forms.
///
/// Parameters come from the command line and nothing else, so a build is a pure function of
/// its inputs and reproduces anywhere. Reading the environment would be convenient and would
/// make `tot build --check` able to pass on one machine and fail on another for a reason the
/// source does not show; anyone who wants it can write `--set-raw=env="$ENV"` and put the
/// dependency in plain sight.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params(HashMap<String, Value>);

impl Params {
    /// No parameters.
    pub fn new() -> Self {
        Params(HashMap::new())
    }

    /// Sets one, replacing any previous value for that name.
    pub fn set(&mut self, name: impl Into<String>, value: Value) {
        self.0.insert(name.into(), value);
    }

    /// The value for `name`, if it was set.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    /// Whether nothing was set.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The names that were set, sorted, for a diagnostic.
    fn names(&self) -> String {
        if self.0.is_empty() {
            return "no parameters were set; pass one with `--set=name=value`".to_string();
        }
        let mut names: Vec<&str> = self.0.keys().map(String::as_str).collect();
        names.sort_unstable();
        format!("the parameters set are {}", names.join(", "))
    }
}

// --- imports ----------------------------------------------------------------------------------

/// A file that `(import …)` asked for.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// What to call it in diagnostics. Cycle detection compares these, so it has to identify
    /// the file rather than the spelling that reached it — two paths to one file are one file.
    pub name: String,
    /// Its text.
    pub source: String,
    /// Which language to read it in, which follows the extension: `.tott` is evaluated, and
    /// anything else is data.
    pub dialect: Dialect,
}

/// Where `(import …)` gets its files.
///
/// The library does no I/O of its own, so a build can be driven from a filesystem, an archive,
/// or a map in a test without any of them being special.
pub trait Imports {
    /// Loads `target` as it was written inside the file called `from`.
    fn load(&mut self, from: &str, target: &str) -> Result<Loaded, String>;
}

/// An [`Imports`] that has none, for a template that should not be reaching for files.
pub struct NoImports;

impl Imports for NoImports {
    fn load(&mut self, _from: &str, target: &str) -> Result<Loaded, String> {
        Err(format!(
            "cannot import `{target}`: this build has no importer"
        ))
    }
}

// --- failures ---------------------------------------------------------------------------------

/// A build failure.
///
/// Unlike a parse error, this may have happened in a file other than the one the build started
/// at, so it carries that file's name and text — enough to draw the caret where it belongs
/// rather than at whatever offset the span happens to hit in the wrong document.
///
/// The contents are boxed because a whole file's text sits inside, and this is the error half
/// of every result the evaluator returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError(Box<Failure>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Failure {
    error: Error,
    file: String,
    text: String,
    chain: Vec<String>,
}

impl BuildError {
    /// What went wrong, with a span into [`text`](BuildError::text).
    pub fn error(&self) -> &Error {
        &self.0.error
    }

    /// The file the span indexes, which is not always the one the build started at.
    pub fn file(&self) -> &str {
        &self.0.file
    }

    /// That file's source, so a caller can render the span against the right document.
    pub fn text(&self) -> &str {
        &self.0.text
    }

    /// The files that imported it, starting with the one the build began at.
    pub fn chain(&self) -> &[String] {
        &self.0.chain
    }

    /// Render the diagnostic, with a caret and the import chain that reached it.
    pub fn render(&self) -> String {
        let mut out = format!("in {}\n", self.file());
        out.push_str(&self.0.error.render(&self.0.text));
        for name in self.0.chain.iter().rev() {
            out.push_str(&format!("  imported from {name}\n"));
        }
        out
    }
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "in {}: {}", self.0.file, self.0.error)
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0.error)
    }
}

// --- evaluation -------------------------------------------------------------------------------

impl Template {
    /// Build this template with no importer, which is enough for a template that has no
    /// `(import …)` in it.
    pub fn evaluate(&self, params: &Params) -> Result<Value, BuildError> {
        self.build(params, &mut NoImports)
    }

    /// Build this template, resolving imports through `imports`.
    ///
    /// **What a build writes can be read back.** A document may nest 128 deep, and one file
    /// can never exceed that because the parser stops it; several can, each stacking its own
    /// depth on the place it was imported. So nesting is counted through imports, as though
    /// each file were written out where it is imported, and a build that would pass the limit
    /// fails rather than writing a document `tot` would then refuse to read. The values that a
    /// parameter or `(it)` puts in are counted the same way.
    pub fn build<I: Imports>(&self, params: &Params, imports: &mut I) -> Result<Value, BuildError> {
        let mut build = Build {
            params,
            imports,
            stack: vec![Frame {
                name: Rc::from(self.name.as_str()),
                source: Rc::from(self.source.as_str()),
            }],
            done: HashMap::new(),
            resolved: HashMap::new(),
            elements: Vec::new(),
            depth: 0,
            high: 0,
            at_root: true,
        };
        build.node(&self.root)
    }
}

/// One file being evaluated.
///
/// Shared rather than owned because a failure copies both into its report, and an import reads
/// its source while the frame holding it stays on the stack.
struct Frame {
    name: Rc<str>,
    source: Rc<str>,
}

/// What a file built to.
struct Built {
    value: Rc<Value>,
    /// How far below the place it was imported the file's own nesting went. A second import of
    /// it lands somewhere else, possibly deeper, and has to be held to the same limit without
    /// building the file again to find out.
    reach: usize,
}

struct Build<'a, I: Imports> {
    params: &'a Params,
    imports: &'a mut I,
    /// The files currently open, for cycle detection and for the chain in a diagnostic.
    stack: Vec<Frame>,
    /// What each file already built to, by the name its importer gave it.
    ///
    /// The values are shared, so that reading one — the usual `(get key (import "table.tot"))`
    /// — does not copy the whole file to take one member out of it.
    done: HashMap<String, Built>,
    /// The name each import resolved to, by the file it was written in and then by the path as
    /// written.
    ///
    /// Only the importer can say which file a path names, and asking it means reading the file.
    /// An `(import …)` in a `map`'s body is evaluated once per element, so without this a build
    /// read the same file from disk for every element only to find it in `done` afterwards.
    resolved: HashMap<Rc<str>, HashMap<String, String>>,
    /// The element each open `(map …)` is on, innermost last, which is what `(it)` reads.
    ///
    /// A `map` may not appear in another's body, so within one file this is never deeper than
    /// one. It is a stack because an import *can* nest one: `(map (import "x.tott") …)` is a
    /// body that evaluates a file with a `map` of its own — whose `(it)` is its own element,
    /// since the imported file was parsed on its own and cannot see this one's.
    elements: Vec<Value>,
    /// How many brackets and forms enclose the position being built, through every import.
    depth: usize,
    /// The deepest `depth` has reached, which is how an import learns its file's reach.
    high: usize,
    /// Whether what is being built is the document itself rather than something inside it.
    ///
    /// An object there is written without braces, so it is the one collection that costs no
    /// depth, here as in the parser. It stays true through an `(import …)` standing at the
    /// root, since that file's value *is* the document, and ends at the first bracket or form
    /// anything is evaluated inside.
    at_root: bool,
}

/// A value a form reads from without keeping.
///
/// `get` takes one member out of its argument, so it wants to look rather than to own: a
/// literal is already in the template and an import is already in the cache, and copying
/// either to throw the copy away is what made a lookup cost the size of the table.
enum Held<'n> {
    Written(&'n Value),
    Shared(Rc<Value>),
    Built(Value),
}

impl std::ops::Deref for Held<'_> {
    type Target = Value;

    fn deref(&self) -> &Value {
        match self {
            Held::Written(value) => value,
            Held::Shared(value) => value,
            Held::Built(value) => value,
        }
    }
}

impl<I: Imports> Build<'_, I> {
    /// Attaches the file the failure happened in, and how the build got there.
    fn fail(&self, error: Error) -> BuildError {
        let top = self.stack.last().expect("a frame is open while evaluating");
        BuildError(Box::new(Failure {
            error,
            file: top.name.to_string(),
            text: top.source.to_string(),
            chain: self.stack[..self.stack.len() - 1]
                .iter()
                .map(|frame| frame.name.to_string())
                .collect(),
        }))
    }

    /// Checks that something `levels` deep fits at the position being built.
    fn holds(&mut self, levels: usize, span: Span) -> Result<(), BuildError> {
        let reached = self.depth + levels;
        if reached > MAX_DEPTH {
            return Err(self.fail(
                Error::new(
                    span,
                    format!("maximum nesting depth of {MAX_DEPTH} exceeded"),
                )
                .with_help(
                    "a build counts nesting through its imports, as though each file were \
                     written out where it is imported, because the document it writes has to \
                     be one tot can read back",
                ),
            ));
        }
        self.high = self.high.max(reached);
        Ok(())
    }

    /// Steps inside one more bracket or form.
    fn enter(&mut self, span: Span) -> Result<(), BuildError> {
        self.holds(1, span)?;
        self.depth += 1;
        self.at_root = false;
        Ok(())
    }

    /// Checks that a value which already exists fits at the position being built.
    fn fits(&mut self, value: &Value, span: Span) -> Result<(), BuildError> {
        let free = usize::from(self.at_root && matches!(value, Value::Object(_)));
        self.holds(nesting(value) - free, span)
    }

    /// Evaluates what is inside a form's parens.
    fn inside(
        &mut self,
        span: Span,
        body: impl FnOnce(&mut Self) -> Result<Value, BuildError>,
    ) -> Result<Value, BuildError> {
        self.enter(span)?;
        let value = body(self);
        self.depth -= 1;
        value
    }

    /// Accounts for a literal's own nesting.
    ///
    /// In the file the build started at there is nothing to check: the parser counted that
    /// literal from the same root this does. In an imported file it counted from that file's
    /// root, and the file now sits some way down.
    fn written(&mut self, value: &Value, span: Span) -> Result<(), BuildError> {
        if self.stack.len() > 1 {
            self.fits(value, span)?;
        }
        Ok(())
    }

    fn node(&mut self, node: &Node) -> Result<Value, BuildError> {
        match &node.kind {
            Kind::Literal(value) => {
                self.written(value, node.span)?;
                Ok(value.clone())
            }
            Kind::Array(items) => {
                self.enter(node.span)?;
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.node(item)?);
                }
                self.depth -= 1;
                Ok(Value::Array(out))
            }
            Kind::Object(members) => {
                // The document's own root is written without braces and costs nothing.
                if std::mem::take(&mut self.at_root) {
                    return self.members(members);
                }
                self.enter(node.span)?;
                let object = self.members(members);
                self.depth -= 1;
                object
            }
            Kind::Form(form) => self.form(form, node.span),
        }
    }

    fn members(&mut self, members: &[(String, Node)]) -> Result<Value, BuildError> {
        let mut map = Map::new();
        for (key, member) in members {
            let value = self.node(member)?;
            map.insert(key.clone(), value);
        }
        Ok(Value::Object(map))
    }

    /// Evaluates a node for a form that only reads the result.
    fn held<'n>(&mut self, node: &'n Node) -> Result<Held<'n>, BuildError> {
        match &node.kind {
            Kind::Literal(value) => {
                self.written(value, node.span)?;
                Ok(Held::Written(value))
            }
            Kind::Form(form) if form.head == Head::Import => {
                self.import(form, node.span).map(Held::Shared)
            }
            _ => self.node(node).map(Held::Built),
        }
    }

    /// A form's own parens count toward the nesting of whatever is written inside them, the
    /// way the parser counted them. `import`, `it`, and a `param` that was set have nothing
    /// inside: each is replaced by a value that already exists, which lands where the form
    /// stood.
    fn form(&mut self, form: &Form, span: Span) -> Result<Value, BuildError> {
        match form.head {
            Head::Param => self.param(form, span),
            Head::If => self.inside(span, |build| build.conditional(form)),
            Head::Str => self.inside(span, |build| build.join(form)),
            Head::Import => self.import(form, span).map(|shared| Value::clone(&shared)),
            Head::Get => self.inside(span, |build| build.lookup(form)),
            Head::Map => self.inside(span, |build| build.each(form)),
            Head::It => self.element(span),
        }
    }

    fn param(&mut self, form: &Form, span: Span) -> Result<Value, BuildError> {
        let name = literal_string(&form.args[0]);
        if let Some(value) = self.params.get(name) {
            self.fits(value, span)?;
            return Ok(value.clone());
        }
        match form.args.get(1) {
            Some(default) => self.inside(span, |build| build.node(default)),
            None => Err(self.fail(
                Error::new(span, format!("no value for parameter `{name}`"))
                    .with_help(self.params.names()),
            )),
        }
    }

    /// Only the branch that is taken is evaluated, so the other one may be an import of a file
    /// that does not exist in this configuration.
    fn conditional(&mut self, form: &Form) -> Result<Value, BuildError> {
        let condition = self.node(&form.args[0])?;
        let taken = match condition {
            Value::Bool(true) => &form.args[1],
            Value::Bool(false) => &form.args[2],
            // tot has no truthiness, in a template no more than in a document.
            other => {
                return Err(self.fail(
                    Error::new(
                        form.args[0].span,
                        format!(
                            "the condition of `if` is a boolean, but this is {}",
                            kind(&other)
                        ),
                    )
                    .with_help(
                        "tot has no truthiness: write a comparison's result, or a \
                                parameter that is `true` or `false`",
                    ),
                ));
            }
        };
        self.node(taken)
    }

    fn join(&mut self, form: &Form) -> Result<Value, BuildError> {
        let mut out = String::new();
        for arg in &form.args {
            match self.node(arg)? {
                Value::String(s) => out.push_str(&s),
                Value::Integer(i) => out.push_str(i.as_str()),
                // The normalized spelling, so `1.` reads as `1.0` inside a string.
                Value::Float(f) => out.push_str(&f.to_string()),
                Value::Bool(b) => out.push_str(if b { "true" } else { "false" }),
                other => {
                    return Err(self.fail(
                        Error::new(
                            arg.span,
                            format!("`str` has no spelling for {}", kind(&other)),
                        )
                        .with_help(
                            "`str` joins strings, numbers, and booleans; anything else would \
                             be a guess at how it should read",
                        ),
                    ));
                }
            }
        }
        Ok(Value::String(out))
    }

    /// `(import "file")`: that file's value, shared with every other import of it.
    fn import(&mut self, form: &Form, span: Span) -> Result<Rc<Value>, BuildError> {
        let target = literal_string(&form.args[0]);
        let from = Rc::clone(
            &self
                .stack
                .last()
                .expect("a frame is open while evaluating")
                .name,
        );

        // The same path written in the same file names the same file, so once it has been
        // built there is nothing to ask the importer. A file still being built is not in
        // `done`, so this cannot step over a cycle.
        let known = self
            .resolved
            .get(&*from)
            .and_then(|targets| targets.get(target))
            .and_then(|name| self.done.get(name));
        if let Some(built) = known {
            let (value, reach) = (Rc::clone(&built.value), built.reach);
            self.holds(reach, span)?;
            return Ok(value);
        }

        let loaded = self
            .imports
            .load(&from, target)
            .map_err(|message| self.fail(Error::new(span, message)))?;
        self.resolved
            .entry(from)
            .or_default()
            .insert(target.to_string(), loaded.name.clone());

        // A file's value does not depend on which file imported it — parameters belong to the
        // build, not to a file — so one that has already been built is that value again, even
        // when a different spelling is what reached it this time.
        //
        // This is what keeps a build linear in the size of the import graph. Without it, a
        // graph that shares a fragment costs time exponential in its depth, and sharing a
        // fragment is the ordinary reason to have one. A name in here has finished building,
        // so it cannot also be on the stack, and looking here first cannot hide a cycle.
        //
        // Nor does a file's value depend on *where* it was imported from. `(it)` is refused in
        // a file that does not open its own `(map …)`, and an import's path is written down, so
        // nothing about the body a `(import …)` sits inside can reach the file it loads. Only
        // how deep it sits differs, which is what `reach` is kept for.
        if let Some(built) = self.done.get(&loaded.name) {
            let (value, reach) = (Rc::clone(&built.value), built.reach);
            self.holds(reach, span)?;
            return Ok(value);
        }

        if self.stack.len() >= MAX_IMPORTS {
            return Err(self.fail(Error::new(
                span,
                format!("imports are nested more than {MAX_IMPORTS} deep"),
            )));
        }

        // An import graph has to be acyclic: a file that imports itself, however indirectly,
        // has no value to be replaced by.
        if let Some(at) = self
            .stack
            .iter()
            .position(|frame| *frame.name == *loaded.name)
        {
            let mut cycle: Vec<&str> = self.stack[at..].iter().map(|frame| &*frame.name).collect();
            cycle.push(&loaded.name);
            return Err(self.fail(
                Error::new(span, format!("importing `{}` is a cycle", loaded.name))
                    .with_help(format!("the cycle is {}", cycle.join(" → "))),
            ));
        }

        let Loaded {
            name,
            source,
            dialect,
        } = loaded;
        self.stack.push(Frame {
            name: Rc::from(name.as_str()),
            source: Rc::from(source),
        });
        // The file is built where the form stands, as though it had been written there, and
        // how far past that its nesting goes is measured from here.
        let outer = std::mem::replace(&mut self.high, self.depth);
        let result = self.imported(dialect);
        self.stack.pop();
        let value = result?;

        // A template counted its own nesting as it was built. A document was read by the
        // parser, which counted from that file's root and knows nothing of where it landed —
        // so this is reported against the import, in the file that wrote it.
        if matches!(dialect, Dialect::Data) {
            self.fits(&value, span)?;
        }
        let reach = self.high - self.depth;
        self.high = self.high.max(outer);

        let value = Rc::new(value);
        self.done.insert(
            name,
            Built {
                value: Rc::clone(&value),
                reach,
            },
        );
        Ok(value)
    }

    /// Reads whatever the importer just handed us, in the dialect it named.
    fn imported(&mut self, dialect: Dialect) -> Result<Value, BuildError> {
        let source = Rc::clone(&self.stack.last().expect("just pushed").source);
        match dialect {
            // A `.tot` file is data, and reading it is the ordinary parser. This is the whole
            // reason importing one costs nothing: there is no evaluation to do.
            Dialect::Data => crate::parse(&source).map_err(|e| self.fail(e)),
            Dialect::Template => {
                let root = parse_root(&source).map_err(|e| self.fail(e))?;
                self.node(&root)
            }
        }
    }

    /// `(get path value)`: one value out of another, by a path spelled the way `tot get` spells
    /// one.
    ///
    /// **What it reads from is an argument.** That is the whole of the decision this form
    /// needed: reaching into the document being built would make a template's meaning depend on
    /// the order its members happen to be evaluated in, and would let a document refer to
    /// itself. Handing `get` the value makes it an ordinary function of its arguments.
    ///
    /// The path may be computed, unlike a `param`'s name and an `import`'s path. Those two are
    /// static because they are the build's *inputs*, and a reader should be able to see what a
    /// template needs without running it. A path is not an input, and selecting by parameter —
    /// `(get (param "env") (import "environments.tot"))` — is the ordinary reason to want one.
    fn lookup(&mut self, form: &Form) -> Result<Value, BuildError> {
        let asked = form.args[0].span;
        let path = match &form.path {
            Some(path) => Cow::Borrowed(path),
            None => {
                let spelling = self.node(&form.args[0])?;
                let Value::String(text) = spelling else {
                    return Err(self.fail(not_a_string(asked, &spelling)));
                };
                let path = Path::parse(&text)
                    .map_err(|error| self.fail(not_a_path(asked, &text, error)))?;
                Cow::Owned(path)
            }
        };

        let target = self.held(&form.args[1])?;

        // A default answers "there is nothing there" and only that. A step that ran into the
        // wrong *kind* of value is the document being shaped differently than this template
        // expects, which is a template bug — defaulting past it would hide the one thing a
        // build is for.
        //
        // What is found needs no depth check of its own: it is part of `target`, which was
        // held to the limit one level further in than the place this lands.
        let found = path
            .find(&target)
            .map_err(|wrong| self.fail(at(asked, wrong)))?;
        match (found, form.args.get(2)) {
            (Some(value), _) => Ok(value.clone()),
            // Evaluated only on a miss, the way a `param`'s default is evaluated only when the
            // parameter was not set.
            (None, Some(default)) => self.node(default),
            (None, None) => {
                let miss = path.get(&target).expect_err("`find` found nothing here");
                Err(self.fail(at(asked, miss)))
            }
        }
    }

    /// `(map body list)`: the body evaluated once per element, with `(it)` standing for it.
    fn each(&mut self, form: &Form) -> Result<Value, BuildError> {
        let over = self.node(&form.args[1])?;
        let Value::Array(items) = over else {
            return Err(self.fail(
                Error::new(
                    form.args[1].span,
                    format!("`map` works over an array, but this is {}", kind(&over)),
                )
                .with_help(
                    "mapping an object would need a spelling for the key as well as the \
                     value, and `(it)` is only one thing",
                ),
            ));
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            self.elements.push(item);
            let value = self.node(&form.args[0]);
            self.elements.pop();
            out.push(value?);
        }
        Ok(Value::Array(out))
    }

    /// `(it)`: the element the innermost open `map` is on.
    ///
    /// The element was within the limit where the list stood, but a body can set it down
    /// further in than that, so it is measured again here.
    fn element(&mut self, span: Span) -> Result<Value, BuildError> {
        let element = self
            .elements
            .last()
            .cloned()
            .expect("`it` outside a map's body is refused when the form is parsed");
        self.fits(&element, span)?;
        Ok(element)
    }
}

/// Re-points an error at a span in the file being built, keeping what it said.
///
/// A path is parsed and resolved against its own text, so its spans index the path rather than
/// this template. What it says still belongs to the reader; only the caret has to move, onto
/// the argument that asked.
fn at(span: Span, error: Error) -> Error {
    let moved = Error::new(span, error.message);
    match error.help {
        Some(help) => moved.with_help(help),
        None => moved,
    }
}

/// The text of an argument the parser has already required to be a written-down string.
fn literal_string(node: &Node) -> &str {
    match &node.kind {
        Kind::Literal(Value::String(s)) => s,
        _ => unreachable!("checked when the form was parsed"),
    }
}
