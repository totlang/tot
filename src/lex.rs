use std::borrow::Cow;

use crate::error::{Error, Span};

/// What a token is. It holds no text: a token is a kind and a span, and whatever needs the
/// text asks the source for it, through [`cook`] where the text is a string's value.
///
/// A token used to carry its string already unescaped, which meant an allocation for every
/// key and every string in a document, made before anything knew whether the value was
/// wanted. The formatter and the linter never want it, and the parser wants it once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TokenKind {
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    /// `(`, in a template only. In `.tot` this is an ordinary bareword character.
    LParen,
    /// `)`, in a template only.
    RParen,
    /// An unquoted run of non-delimiter characters. The text is `src[span]`.
    Bareword,
    /// A quoted string, checked but not yet read. [`cook`] gives its value.
    Str {
        /// Whether the value is exactly the source between the quotes: a single-line string
        /// with no escape in it, which is nearly all of them and can be borrowed.
        verbatim: bool,
    },
}

impl TokenKind {
    pub(crate) fn describe(&self) -> &'static str {
        match self {
            TokenKind::LBrace => "`{`",
            TokenKind::RBrace => "`}`",
            TokenKind::LBracket => "`[`",
            TokenKind::RBracket => "`]`",
            TokenKind::LParen => "`(`",
            TokenKind::RParen => "`)`",
            TokenKind::Bareword => "a bareword",
            TokenKind::Str { .. } => "a string",
        }
    }
}

/// Which language the text is written in.
///
/// The two share a lexer and differ in exactly one character pair. `(` and `)` are ordinary
/// bareword characters in `.tot` — `(a) 1` is the key `(a)` — and reserving them there would
/// break documents that already parse. In `.tott` they open and close a form, which is what
/// makes computation visible: parens never appear in data, so anything inside them is being
/// evaluated and anything outside them is not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Dialect {
    /// `.tot` — data. No forms; every JSON document is one of these.
    #[default]
    Data,
    /// `.tott` — a template, which evaluates to data.
    Template,
}

impl Dialect {
    /// Whether `c` may appear in a bareword.
    pub(crate) fn allows_bare(self, c: char) -> bool {
        if c.is_ascii() {
            self.allows_bare_byte(c as u8)
        } else {
            !c.is_whitespace()
        }
    }

    /// [`allows_bare`](Dialect::allows_bare) for an ASCII character, which is what the lexer
    /// is looking at nearly all of the time and can decide without decoding anything.
    fn allows_bare_byte(self, b: u8) -> bool {
        match b {
            b',' | b':' | b'"' | b'{' | b'}' | b'[' | b']' | b'#' | b'=' => false,
            b'(' | b')' => self == Dialect::Data,
            // A literal control character is refused inside a string, and a key is a string —
            // it just happens to be one written without quotes. Allowing it here let a key
            // hold a raw `U+0001` that the same document could not write between quotes, and
            // let every emitter put one back out unquoted, since they all ask this predicate.
            //
            // Space is the one ASCII whitespace character that is not also a control, so one
            // comparison refuses both.
            b => b > b' ',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// `,` `:` and whitespace separate tokens; `#` introduces a comment; `=` is reserved so that
/// `key = value` gets a real diagnostic instead of a confusing one.
pub(crate) fn tokenize(src: &str, dialect: Dialect) -> Result<Vec<Token>, Error> {
    Lexer {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        dialect,
        scratch: String::new(),
    }
    .run()
}

/// The value of a key or string token: what is between the quotes with its escapes applied,
/// or the bareword itself.
///
/// Borrowed from the source whenever the value is written there verbatim. `src` has to be the
/// text the token was lexed from; the lexer has already checked the string, so reading it
/// again cannot fail.
pub(crate) fn cook<'a>(src: &'a str, token: Token) -> Cow<'a, str> {
    let Span { start, end } = token.span;
    match token.kind {
        TokenKind::Str { verbatim: true } => Cow::Borrowed(&src[start + 1..end - 1]),
        TokenKind::Str { verbatim: false } => {
            let mut value = String::with_capacity(end - start);
            let read = if src[start..].starts_with("\"\"\"") {
                multiline(src, start, &mut value).map(|_| ())
            } else {
                single_line(src, start, &mut value, true).map(|_| ())
            };
            read.expect("the lexer accepted this string");
            Cow::Owned(value)
        }
        _ => Cow::Borrowed(&src[start..end]),
    }
}

/// Whether a key can be written without quotes. Keys are always strings, so this asks only
/// whether every character survives being unquoted. Every emitter goes through here so they
/// cannot drift apart on which keys need quoting.
///
/// The dialect matters: `"(a)"` is a bare key in `.tot`, and unquoting it in a `.tott` file
/// would turn a key into a form.
///
/// A key that *opens* with a byte-order mark is refused whatever else it holds. The mark is an
/// ordinary bareword character, but [`body_start`] drops one that leads a document and the
/// first key of a root object is written at offset 0 — so bare, `"\u{feff}a"` reads back as
/// `a`, and a key that is nothing but the mark leaves its value standing where a key belongs
/// and takes the rest of the document down with it. Quoted, the file opens with `"` and there
/// is no leading mark to drop.
///
/// It asks about the character and not the position because an emitter has no position to ask
/// about: [`Path::segment`](crate::Path::segment) spells a key with no document around it at
/// all. The cost is a pair of quotes on a key that would have been safe further in.
pub(crate) fn can_be_bare(key: &str, dialect: Dialect) -> bool {
    !key.is_empty() && !key.starts_with(BOM) && key.chars().all(|c| dialect.allows_bare(c))
}

/// Works on bytes. Every character that means something to the lexer is ASCII, and no byte of
/// a multi-byte character is, so a scan can step a byte at a time and only decode a character
/// when it has to ask whether one is whitespace.
struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    /// Always on a character boundary.
    pos: usize,
    dialect: Dialect,
    /// Where a string that has escapes is decoded to while it is being checked. The value is
    /// thrown away — [`cook`] reads it again if anything wants it — so one buffer does for
    /// every string in the document.
    scratch: String,
}

/// The byte offset a document's text begins at.
///
/// A leading byte-order mark is not part of it. The mark is not whitespace, so left alone it
/// would silently become the first character of the first key — and editors write them, so it
/// is skipped rather than reported.
///
/// Diagnostics ask for this too, and have to: a mark the lexer ignored must not occupy a column
/// either. It renders as nothing at all, so counting it would put every caret on the first line
/// one place to the right of what it points at. Only a mark that *leads* the file is skipped;
/// `U+FEFF` is not whitespace in Unicode, so anywhere else it is an ordinary bareword character.
pub(crate) fn body_start(src: &str) -> usize {
    if src.starts_with(BOM) {
        BOM.len_utf8()
    } else {
        0
    }
}

pub(crate) const BOM: char = '\u{feff}';

impl<'a> Lexer<'a> {
    fn run(mut self) -> Result<Vec<Token>, Error> {
        self.pos = body_start(self.src);

        let mut tokens = Vec::new();
        loop {
            self.skip_trivia()?;
            let start = self.pos;
            let Some(&b) = self.bytes.get(self.pos) else {
                break;
            };
            let kind = match b {
                b'{' => {
                    self.pos += 1;
                    TokenKind::LBrace
                }
                b'}' => {
                    self.pos += 1;
                    TokenKind::RBrace
                }
                b'[' => {
                    self.pos += 1;
                    TokenKind::LBracket
                }
                b']' => {
                    self.pos += 1;
                    TokenKind::RBracket
                }
                b'"' => self.lex_string()?,
                // In `.tot` these fall through to the bareword arm, which is what keeps
                // `(a) 1` the key `(a)` there.
                b'(' if self.dialect == Dialect::Template => {
                    self.pos += 1;
                    TokenKind::LParen
                }
                b')' if self.dialect == Dialect::Template => {
                    self.pos += 1;
                    TokenKind::RParen
                }
                b'=' => {
                    self.pos += 1;
                    return Err(Error::new(
                        Span::new(start, self.pos),
                        "tot has no assignment operator",
                    )
                    .with_help("write `key value`, not `key = value`"));
                }
                _ => {
                    self.bareword();
                    TokenKind::Bareword
                }
            };
            tokens.push(Token {
                kind,
                span: Span::new(start, self.pos),
            });
        }
        Ok(tokens)
    }

    /// The character at `pos`, for the rare one that is not ASCII.
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    /// Steps over a bareword. `skip_trivia` has already stopped at a character that can open
    /// one, so this always moves.
    fn bareword(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii() {
                if !self.dialect.allows_bare_byte(b) {
                    break;
                }
                self.pos += 1;
            } else {
                let c = self.peek().expect("a byte is here");
                if c.is_whitespace() {
                    break;
                }
                self.pos += c.len_utf8();
            }
        }
    }

    fn skip_trivia(&mut self) -> Result<(), Error> {
        loop {
            match self.bytes.get(self.pos) {
                Some(b' ' | b'\t' | b'\n' | b'\r' | b',' | b':') => self.pos += 1,
                Some(b'#') => {
                    let rest = &self.bytes[self.pos..];
                    self.pos += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
                }
                // Before the whitespace arm, so that U+000B and U+000C — which are both — are
                // named the way a string names them. A bareword cannot hold one of these, so
                // the lexer would otherwise stop dead at it and emit a token of no width.
                Some(&b) if is_control(b as char) => {
                    return Err(control_char_outside_string(self.pos, b as char));
                }
                Some(b) if b.is_ascii() => return Ok(()),
                Some(_) => {
                    let c = self.peek().expect("a byte is here");
                    // Absorbing U+00A0 and friends into a bareword would be a silent surprise.
                    if c.is_whitespace() {
                        let span = Span::new(self.pos, self.pos + c.len_utf8());
                        return Err(Error::new(
                            span,
                            format!("unexpected whitespace character U+{:04X}", c as u32),
                        )
                        .with_help(
                            "only space, tab, CR, and LF delimit tokens; quote the key if this \
                             character belongs to it",
                        ));
                    }
                    return Ok(());
                }
                None => return Ok(()),
            }
        }
    }

    fn lex_string(&mut self) -> Result<TokenKind, Error> {
        self.scratch.clear();
        if self.src[self.pos..].starts_with("\"\"\"") {
            self.pos = multiline(self.src, self.pos, &mut self.scratch)?;
            Ok(TokenKind::Str { verbatim: false })
        } else {
            let (end, verbatim) = single_line(self.src, self.pos, &mut self.scratch, false)?;
            self.pos = end;
            Ok(TokenKind::Str { verbatim })
        }
    }
}

/// Reads the single-line string whose opening quote is at `start`. Returns where the token
/// ends and whether the string held no escape.
///
/// The lexer and [`cook`] both come through here, so a string cannot be accepted by one and
/// read differently by the other. They differ in `keep`: with it the whole value is appended
/// to `out`, and without it only what the escapes decode to is, which is all checking them
/// needs. That is what lets the lexer pass over a string without copying it.
fn single_line(
    src: &str,
    start: usize,
    out: &mut String,
    keep: bool,
) -> Result<(usize, bool), Error> {
    let bytes = src.as_bytes();
    let mut pos = start + 1;
    // Where the text not yet copied to `out` begins.
    let mut run = pos;
    let mut verbatim = true;
    loop {
        // Everything that ends a run is ASCII, so the bytes of a longer character pass
        // through untouched.
        while let Some(&b) = bytes.get(pos) {
            if b == b'"' || b == b'\\' || b < 0x20 {
                break;
            }
            pos += 1;
        }
        let Some(&b) = bytes.get(pos) else {
            return Err(Error::new(Span::new(start, pos), "unterminated string")
                .with_help("expected a closing `\"`"));
        };
        match b {
            b'"' => {
                if keep {
                    out.push_str(&src[run..pos]);
                }
                return Ok((pos + 1, verbatim));
            }
            b'\\' => {
                verbatim = false;
                if keep {
                    out.push_str(&src[run..pos]);
                }
                unescape_at(src, &mut pos, out)?;
                run = pos;
            }
            b'\n' | b'\r' => {
                return Err(
                    Error::new(Span::new(start, pos), "unterminated string").with_help(
                        "a single-line string may not span lines; use `\"\"\"` for a \
                         multi-line string",
                    ),
                );
            }
            _ => return Err(control_char_error(pos, b as char)),
        }
    }
}

/// Reads the `"""` string whose opening delimiter is at `start`, appending its value to `out`,
/// and returns where the token ends.
///
/// Content starts on the line after the opening delimiter; the whitespace before the closing
/// delimiter is stripped from every line, so that reindenting the block the string lives in
/// cannot change its value.
fn multiline(src: &str, start: usize, out: &mut String) -> Result<usize, Error> {
    let bytes = src.as_bytes();

    // Only horizontal whitespace may follow the opening delimiter.
    let mut p = start + 3;
    while matches!(bytes.get(p), Some(b' ' | b'\t')) {
        p += 1;
    }
    match bytes.get(p) {
        None => return Err(unterminated_block(start)),
        Some(b'\r') if bytes.get(p + 1) == Some(&b'\n') => p += 2,
        Some(b'\n') => p += 1,
        Some(_) => {
            return Err(Error::new(
                Span::new(p, p + 1),
                "content may not follow the opening `\"\"\"`",
            )
            .with_help("a multi-line string begins on the line after its opening delimiter"));
        }
    }

    // The closing delimiter is the first `"""` on a line preceded only by horizontal
    // whitespace; that whitespace is the indentation prefix.
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut line_start = p;
    let (prefix, close_end) = loop {
        let newline = src[line_start..].find('\n').map(|i| line_start + i);
        let text_end = match newline {
            Some(e) if e > line_start && bytes[e - 1] == b'\r' => e - 1,
            Some(e) => e,
            None => bytes.len(),
        };
        let line = &src[line_start..text_end];
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if line[indent..].starts_with("\"\"\"") {
            // The delimiter owns its whole line, at both ends. Anything after it is
            // almost always an unescaped `"""` inside the content; treating it as the
            // next token instead would close the string here and land the error on some
            // later line that has nothing to do with the mistake.
            let after = line_start + indent + 3;
            let rest = &src[after..text_end];
            if !rest.chars().all(|c| c == ' ' || c == '\t') {
                return Err(Error::new(
                    Span::new(after, text_end),
                    "content after the closing `\"\"\"`",
                )
                .with_help(
                    "the closing delimiter ends its line; write `\\\"\"\"` for a literal \
                     `\"\"\"` at the start of a content line",
                ));
            }
            break (&line[..indent], after);
        }
        let Some(e) = newline else {
            return Err(unterminated_block(start));
        };
        lines.push((line_start, text_end));
        line_start = e + 1;
    };

    let mut pending_newline = false;
    for &(s, e) in &lines {
        let line = &src[s..e];
        let (seg_start, seg_end) = if line.bytes().all(|b| b == b' ' || b == b'\t') {
            (s, s) // a whitespace-only line contributes an empty line
        } else if line.starts_with(prefix) {
            (s + prefix.len(), e)
        } else {
            return Err(Error::new(
                Span::new(s, e),
                "line is not indented to match the closing `\"\"\"`",
            )
            .with_help(format!(
                "every line must begin with the same {} character(s) of whitespace as the \
                 closing delimiter",
                prefix.chars().count()
            )));
        };

        if pending_newline {
            out.push('\n');
        }
        pending_newline = true;

        let mut q = seg_start;
        while q < seg_end {
            let c = src[q..].chars().next().expect("q < seg_end");
            if c == '\\' {
                if q + 1 == seg_end {
                    pending_newline = false; // trailing `\` is a line continuation
                    break;
                }
                unescape_at(src, &mut q, out)?;
            } else if (c as u32) < 0x20 && c != '\t' {
                return Err(control_char_error(q, c));
            } else {
                out.push(c);
                q += c.len_utf8();
            }
        }
    }

    Ok(close_end)
}

fn unterminated_block(start: usize) -> Error {
    Error::new(
        Span::new(start, start + 3),
        "unterminated multi-line string",
    )
    .with_help("expected a closing `\"\"\"` preceded only by whitespace on its line")
}

/// A character tot never holds literally. JSON forbids these inside a string, and tot forbids
/// them in a bareword for the same reason plus one of its own: a key is a string that happens
/// to be written without quotes, so the same key must not be legal one way and refused the
/// other. Every emitter asks [`can_be_bare`], so this is also what stops one being written back
/// out raw.
fn is_control(c: char) -> bool {
    (c as u32) < 0x20
}

fn control_char_error(pos: usize, c: char) -> Error {
    Error::new(
        Span::new(pos, pos + c.len_utf8()),
        format!("literal control character U+{:04X} in string", c as u32),
    )
    .with_help("write it as an escape")
}

fn control_char_outside_string(pos: usize, c: char) -> Error {
    Error::new(
        Span::new(pos, pos + c.len_utf8()),
        format!("literal control character U+{:04X}", c as u32),
    )
    .with_help(format!(
        "a control character is not a bareword character; quote the key and escape it, \
         as in `\"a\\u{:04x}b\"`",
        c as u32
    ))
}

/// Consumes one escape sequence and appends its value. On entry `*pos` is at the backslash.
/// Shared by both string forms, and by path segments, so that escapes and their diagnostics
/// stay identical everywhere a quoted string can appear.
pub(crate) fn unescape_at(src: &str, pos: &mut usize, out: &mut String) -> Result<(), Error> {
    let esc_start = *pos;
    *pos += 1;
    let Some(c) = src[*pos..].chars().next() else {
        return Err(Error::new(
            Span::new(esc_start, *pos),
            "unterminated escape sequence",
        ));
    };
    *pos += c.len_utf8();
    let ch = match c {
        '"' => '"',
        '\\' => '\\',
        '/' => '/',
        'b' => '\u{8}',
        'f' => '\u{c}',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'u' => return unicode_escape_at(src, pos, esc_start, out),
        other => {
            return Err(Error::new(
                Span::new(esc_start, *pos),
                format!("unknown escape `\\{other}`"),
            )
            .with_help(r#"valid escapes are \" \\ \/ \b \f \n \r \t and \uXXXX"#));
        }
    };
    out.push(ch);
    Ok(())
}

fn unicode_escape_at(
    src: &str,
    pos: &mut usize,
    esc_start: usize,
    out: &mut String,
) -> Result<(), Error> {
    let hi = hex4_at(src, pos, esc_start)?;
    let cp = if (0xD800..0xDC00).contains(&hi) {
        if !src[*pos..].starts_with("\\u") {
            return Err(Error::new(
                Span::new(esc_start, *pos),
                "unpaired high surrogate in string",
            )
            .with_help(
                "a `\\uD800`–`\\uDBFF` escape must be followed by a `\\uDC00`–`\\uDFFF` one",
            ));
        }
        *pos += 2;
        let lo = hex4_at(src, pos, esc_start)?;
        if !(0xDC00..0xE000).contains(&lo) {
            return Err(Error::new(
                Span::new(esc_start, *pos),
                "high surrogate is not followed by a low surrogate",
            ));
        }
        0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
    } else if (0xDC00..0xE000).contains(&hi) {
        return Err(Error::new(
            Span::new(esc_start, *pos),
            "unpaired low surrogate in string",
        ));
    } else {
        hi
    };
    let ch = char::from_u32(cp).ok_or_else(|| {
        Error::new(
            Span::new(esc_start, *pos),
            "escape is not a valid Unicode scalar value",
        )
    })?;
    out.push(ch);
    Ok(())
}

fn hex4_at(src: &str, pos: &mut usize, esc_start: usize) -> Result<u32, Error> {
    let digits = src.get(*pos..*pos + 4).unwrap_or("");
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::new(
            Span::new(esc_start, (*pos + 4).min(src.len())),
            "`\\u` must be followed by exactly four hex digits",
        ));
    }
    *pos += 4;
    Ok(u32::from_str_radix(digits, 16).expect("validated above"))
}
