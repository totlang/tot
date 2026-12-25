use std::fmt;

/// A byte range into the source text.
///
/// Deliberately *not* `non_exhaustive`, unlike the diagnostics that carry one. A span is two
/// byte offsets and there is no third thing it could ever grow, so sealing it would buy nothing
/// and would cost a caller the ability to build one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Byte offset of the first character.
    pub start: usize,
    /// Byte offset one past the last character.
    pub end: usize,
}

impl Span {
    pub(crate) fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }
}

/// A lex or parse failure, carrying the source range that caused it.
///
/// The fields are readable but the struct is `non_exhaustive`: a diagnostic is something a
/// caller reads, never something it builds, and leaving it open would make every future
/// addition — a note, a second span, a severity — a breaking change for anyone who wrote a
/// struct literal or an exhaustive pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Error {
    /// The offending source range.
    pub span: Span,
    /// What went wrong.
    pub message: String,
    /// How to fix it, when there is an obvious answer.
    pub help: Option<String>,
}

impl Error {
    pub(crate) fn new(span: Span, message: impl Into<String>) -> Self {
        Error {
            span,
            message: message.into(),
            help: None,
        }
    }

    pub(crate) fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// The 1-based line and column (counted in characters) where the span starts.
    pub fn line_col(&self, src: &str) -> (usize, usize) {
        line_col(src, self.span.start)
    }

    /// Render a multi-line diagnostic with the offending line and a caret under the span.
    pub fn render(&self, src: &str) -> String {
        render("error", self.span, &self.message, self.help.as_deref(), src)
    }
}

/// The 1-based line and column (counted in characters) of a byte offset.
pub(crate) fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let place = Place::of(src, offset);
    (place.line, place.before(src).chars().count() + 1)
}

/// Where a byte offset falls: which line, and where on it.
struct Place {
    /// 1-based.
    line: usize,
    /// The first byte of the line that is text, which on the first line is past any
    /// byte-order mark: the lexer skipped it and a terminal gives it no width.
    start: usize,
    /// The offset itself, clamped to the source.
    offset: usize,
}

impl Place {
    /// Two passes over the bytes before the offset and nothing else, each one a plain search
    /// for `\n`. A diagnostic is rendered on its own, with no index to share, so a file with
    /// thousands of them pays this once per diagnostic; decoding characters or walking
    /// `lines()` from the top to get here made that the slowest thing `tot check` did.
    fn of(src: &str, offset: usize) -> Place {
        let offset = offset.min(src.len());
        let before = &src.as_bytes()[..offset];
        let line = 1 + before.iter().filter(|b| **b == b'\n').count();
        let start = before
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |at| at + 1)
            .max(crate::lex::body_start(src));
        Place {
            line,
            start,
            offset,
        }
    }

    /// The text of the line up to the offset.
    fn before<'a>(&self, src: &'a str) -> &'a str {
        // An offset inside the mark itself has nothing before it.
        src.get(self.start..self.offset).unwrap_or("")
    }

    /// The whole line, without its terminator.
    fn text<'a>(&self, src: &'a str) -> &'a str {
        let rest = src.get(self.start..).unwrap_or("");
        let line = rest.find('\n').map_or(rest, |end| &rest[..end]);
        line.strip_suffix('\r').unwrap_or(line)
    }
}

/// Shared by errors and lint warnings, so the two read alike.
pub(crate) fn render(
    label: &str,
    span: Span,
    message: &str,
    help: Option<&str>,
    src: &str,
) -> String {
    let place = Place::of(src, span.start);
    let line = place.line;
    let before = place.before(src);
    let col = before.chars().count() + 1;
    // The mark came off the line when the place was found, so the printed line and the column
    // cannot disagree by the width the terminal does not give it.
    let text = place.text(src);
    // The caret is brought under the span by repeating the line's own tabs. A tab is as wide
    // as the terminal says it is, so a space standing in for one lands the caret short by
    // however much that is, on exactly the files that indent with them.
    let indent: String = before
        .chars()
        .map(|c| if c == '\t' { '\t' } else { ' ' })
        .collect();
    // Clamp the caret to the first line of the span so a multi-line string doesn't
    // underline the whole document.
    let width = src
        .get(span.start..span.end.min(src.len()))
        .and_then(|s| s.lines().next())
        .map(|s| s.chars().count())
        .unwrap_or(1)
        .max(1);
    let gutter = line.to_string().len();
    let pad = " ".repeat(gutter);

    let mut out = format!("{label}: {message}\n");
    out.push_str(&format!("{pad}--> {line}:{col}\n"));
    out.push_str(&format!("{pad} |\n"));
    out.push_str(&format!("{line} | {text}\n"));
    out.push_str(&format!("{pad} | {indent}{}", "^".repeat(width)));
    if let Some(help) = help {
        out.push_str(&format!(" help: {help}"));
    }
    out.push('\n');
    out
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(help) = &self.help {
            write!(f, " (help: {help})")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

/// A conversion failure: foreign text tot cannot read, or a document the other format cannot
/// represent.
///
/// A refusal names the tot path it happened at, spelled the way a path spells one, so it can
/// be handed to `tot get`. A parse failure is the foreign parser's own diagnostic, line and
/// column included, and names no path of ours. Either way the message is final-form, which is
/// why it stays a string rather than fields a caller would only glue back together. Unlike
/// [`Error`] it carries no span, because the failure happened outside any tot source.
///
/// `non_exhaustive` on the same reasoning as [`Error`], and for a stronger reason: its
/// constructor is crate-private, so a caller can only ever read one. Sealing it costs them
/// nothing today and leaves room for the span or the note a later version might carry.
#[cfg(any(feature = "yaml", feature = "toml"))]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConvertError {
    /// What went wrong, and where.
    pub message: String,
}

#[cfg(any(feature = "yaml", feature = "toml"))]
impl ConvertError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        ConvertError {
            message: message.into(),
        }
    }
}

#[cfg(any(feature = "yaml", feature = "toml"))]
impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(any(feature = "yaml", feature = "toml"))]
impl std::error::Error for ConvertError {}
