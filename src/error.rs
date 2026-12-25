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

    /// [`line_col`](Error::line_col), for a caller with a [`LineIndex`] of the text.
    pub fn line_col_with(&self, index: &LineIndex<'_>) -> (usize, usize) {
        index.line_col(self.span.start)
    }

    /// [`render`](Error::render), for a caller with a [`LineIndex`] of the text.
    pub fn render_with(&self, index: &LineIndex<'_>) -> String {
        index.render("error", self.span, &self.message, self.help.as_deref())
    }
}

/// Where the lines of a text begin, found once so that many diagnostics can share the answer.
///
/// A diagnostic names a line, and a span is a byte offset, so something has to count the lines
/// before it. [`Error::render`] counts them itself, which is the right cost for one diagnostic
/// and the wrong one for a file that earns thousands: each starts again from the top, so the
/// work grows with the two multiplied together. An index reads the text once and then answers
/// each of them with a search.
///
/// It is for the caller that renders in a loop — every lint warning, every schema violation.
/// For a single parse error, `render` is less to write and no slower. The two give the same
/// text, byte for byte.
///
/// ```
/// let src = "a\n1\nb\n2\n";
/// let index = tot::LineIndex::new(src);
/// for warning in tot::lint(src).unwrap() {
///     assert_eq!(warning.render_with(&index), warning.render(src));
/// }
/// ```
///
/// It keeps the text it was made from, so there is no handing it a diagnostic's source
/// separately and no way to pair it with the wrong one — though it has to be the text the
/// diagnostic came from, as the `src` given to `render` does.
#[derive(Debug, Clone)]
pub struct LineIndex<'a> {
    src: &'a str,
    /// The byte each line starts at, in order. The first is past any byte-order mark, for the
    /// reason [`Place::start`] is.
    starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    /// Finds the lines of `src`, in one pass over it.
    pub fn new(src: &'a str) -> Self {
        let mut starts = vec![crate::lex::body_start(src)];
        starts.extend(src.match_indices('\n').map(|(at, _)| at + 1));
        LineIndex { src, starts }
    }

    /// Where an offset falls. The same answer as [`Place::of`], by a search of the line starts
    /// rather than of the text.
    fn place(&self, offset: usize) -> Place {
        let offset = offset.min(self.src.len());
        // Lines are numbered from 1, and the number of lines starting at or before the offset
        // is the number of the one it is on. An offset inside a byte-order mark is before even
        // the first start, and is on the first line all the same.
        let line = self.starts.partition_point(|start| *start <= offset).max(1);
        Place {
            line,
            start: self.starts[line - 1],
            offset,
        }
    }

    pub(crate) fn line_col(&self, offset: usize) -> (usize, usize) {
        self.place(offset).line_col(self.src)
    }

    pub(crate) fn render(
        &self,
        label: &str,
        span: Span,
        message: &str,
        help: Option<&str>,
    ) -> String {
        render_at(self.place(span.start), label, span, message, help, self.src)
    }
}

/// The 1-based line and column (counted in characters) of a byte offset.
pub(crate) fn line_col(src: &str, offset: usize) -> (usize, usize) {
    Place::of(src, offset).line_col(src)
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
    /// for `\n`. This is for a diagnostic rendered on its own: it allocates nothing, and one
    /// search of the text is cheaper than indexing all of it. A caller with many diagnostics
    /// pays it once for each, which is what a [`LineIndex`] is for.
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

    /// The 1-based line and column, the column counted in characters.
    fn line_col(&self, src: &str) -> (usize, usize) {
        (self.line, self.before(src).chars().count() + 1)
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
    render_at(Place::of(src, span.start), label, span, message, help, src)
}

/// Draws a diagnostic whose place has been found. However it was found — by searching the
/// text or by asking a [`LineIndex`] — everything after that is this one function, so the two
/// cannot draw differently.
fn render_at(
    place: Place,
    label: &str,
    span: Span,
    message: &str,
    help: Option<&str>,
    src: &str,
) -> String {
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
