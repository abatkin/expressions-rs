//! Errors from parsing and evaluating expressions and templates.

use std::fmt;
use std::ops::Range;

use thiserror::Error as ThisError;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What went wrong, with where it went wrong when that is known.
///
/// Match on [`Error::kind`]. Errors from parsing and evaluating carry a
/// [`Location`] in the text the caller wrote: for an expression in a
/// [`Template`](crate::template::Template), that is the whole template.
///
/// Host code (resolvers, functions, objects and render callbacks) returns an
/// error without a location, usually by converting an [`ErrorKind`] with `into()`.
/// The evaluator then locates it at the call, lookup or interpolation that
/// produced it, keeping the kind and its payload unchanged. Any location it
/// already had, which would be in some other source, is replaced.
///
/// ```
/// use simple_expressions::evaluator::{evaluate, VariableResolver};
/// use simple_expressions::types::error::ErrorKind;
/// use simple_expressions::types::value::Value;
///
/// struct NoVars;
/// impl VariableResolver for NoVars {
///     fn resolve(&self, _: &str) -> Option<Value> {
///         None
///     }
/// }
///
/// let err = evaluate("1 +\n  missing", &NoVars).unwrap_err();
/// assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "missing"));
/// let location = err.location().unwrap();
/// assert_eq!((location.offset, location.line, location.column), (6, 2, 3));
/// assert_eq!(
///     err.to_string(),
///     "unable to resolve variable: \"missing\" at line 2, column 3\n\
///      2 |   missing\n  \
///        |   ^^^^^^^"
/// );
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    kind: ErrorKind,
    // Boxed, so that a `Result` carrying one stays small.
    location: Option<Box<Location>>,
}

/// The kinds of [`Error`].
#[derive(ThisError, Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    #[error("unable to resolve variable: {0:?}")]
    ResolveFailed(String),
    #[error("variable is not callable")]
    NotCallable,
    #[error("type mismatch: {0}")]
    TypeMismatch(String),
    #[error("cannot use {type_name} as {target}")]
    NotCoercible { type_name: String, target: &'static str },
    #[error("divide by zero")]
    DivideByZero,
    /// Integer arithmetic that does not fit in an `i64`. Reported rather than
    /// wrapped, so a result is never silently wrong.
    #[error("integer overflow in '{op}'")]
    IntegerOverflow {
        /// The operator that overflowed, as written in the source.
        op: &'static str,
    },
    /// A failure described by host code in its own words, such as a function
    /// given the wrong number of arguments. Displayed as the message alone.
    #[error("{0}")]
    Custom(String),
    #[error("index out of bounds: {index} (len: {len})")]
    IndexOutOfBounds { index: i64, len: usize },
    #[error("not indexable: {0}")]
    NotIndexable(String),
    #[error("no such key: {0}")]
    NoSuchKey(String),
    #[error("unknown member '{member}' for type {type_name}")]
    UnknownMember { type_name: String, member: String },
    /// The input is not a valid expression or template.
    #[error("parse error: {0}")]
    Parse(String),
    #[error("internal parse error: {0}")]
    InternalParserError(String),
}

/// Where in the source an [`Error`] happened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Location {
    /// 0-based byte offset of the start of the failing text.
    pub offset: usize,
    /// 0-based byte offset just past the end of the failing text; equal to
    /// `offset` when the error is at a single point.
    pub end: usize,
    /// 1-based line of `offset`.
    pub line: usize,
    /// 1-based column of `offset`, in characters.
    pub column: usize,
    /// The source line containing `offset`, with a caret under the failing text
    /// (aligned by display width, so wide characters take two cells), in two
    /// lines:
    ///
    /// ```text
    /// 2 | é ${missing}
    ///   |     ^^^^^^^
    /// ```
    ///
    /// When the failing text runs onto later lines, only its first line is
    /// underlined.
    pub snippet: String,
}

impl Error {
    /// An error of `kind`, not yet located.
    pub fn new(kind: ErrorKind) -> Self {
        Self { kind, location: None }
    }

    pub fn kind(&self) -> &ErrorKind {
        &self.kind
    }

    pub fn into_kind(self) -> ErrorKind {
        self.kind
    }

    /// Where the error happened. Always present on an error returned from
    /// parsing or evaluation.
    pub fn location(&self) -> Option<&Location> {
        self.location.as_deref()
    }

    /// This error, located at bytes `span` of `source` instead of wherever it
    /// was before.
    pub(crate) fn located(mut self, source: &str, span: Range<usize>) -> Self {
        self.location = Some(Box::new(Location::new(source, span)));
        self
    }
}

impl From<ErrorKind> for Error {
    fn from(kind: ErrorKind) -> Self {
        Self::new(kind)
    }
}

/// The kind's message, then the location and its snippet on the lines after.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.kind)?;
        if let Some(location) = &self.location {
            write!(f, " at line {}, column {}\n{}", location.line, location.column, location.snippet)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

impl Location {
    /// The location of bytes `span` of `source`, which must lie on character
    /// boundaries within it, as spans from the parser do.
    pub(crate) fn new(source: &str, span: Range<usize>) -> Self {
        let Range { start: offset, end } = span;
        let (line, column) = line_col(source, offset);

        let line_start = source[..offset].rfind('\n').map_or(0, |i| i + 1);
        let line_end = source[offset..].find('\n').map_or(source.len(), |i| offset + i);
        // The grammar treats "\r\n" as one line break, so the "\r" is not part of the line.
        let text = source[line_start..line_end].strip_suffix('\r').unwrap_or(&source[line_start..line_end]);
        let text_end = line_start + text.len();

        // Padded and underlined by display width, so the caret lines up under
        // wide characters. Tabs are kept, however wide the terminal draws them.
        let pad: String = source[line_start..offset].chars().map(|c| if c == '\t' { "\t".into() } else { " ".repeat(c.width().unwrap_or(0)) }).collect();
        let underlined = source[offset.min(text_end)..end.min(text_end)].width().max(1);

        let number = line.to_string();
        let gutter = " ".repeat(number.len());
        let snippet = format!("{number} | {text}\n{gutter} | {pad}{}", "^".repeat(underlined));
        Self { offset, end, line, column, snippet }
    }

    /// The failing text's byte range in the source.
    pub fn span(&self) -> Range<usize> {
        self.offset..self.end
    }
}

/// 1-based line and character column of `offset` within `text`.
///
/// Counts `\n` only, which matches the grammar's `NEWLINE`.
pub(crate) fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (before.matches('\n').count() + 1, before[line_start..].chars().count() + 1)
}

pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(source: &str, span: Range<usize>) -> String {
        Location::new(source, span).snippet
    }

    #[test]
    fn the_caret_underlines_the_span() {
        assert_eq!(snippet("a + b", 4..5), "1 | a + b\n  |     ^");
        assert_eq!(snippet("a + bcd", 4..7), "1 | a + bcd\n  |     ^^^");
        // characters, not bytes
        assert_eq!(snippet("é + üü", 5..9), "1 | é + üü\n  |     ^^");
        // display width, not characters: `界` takes two cells
        let location = Location::new("界 ${missing}", 6..13);
        assert_eq!((location.offset, location.column), (6, 5));
        assert_eq!(location.snippet, "1 | 界 ${missing}\n  |      ^^^^^^^");
        assert_eq!(snippet("a + 界界", 4..10), "1 | a + 界界\n  |     ^^^^");
    }

    #[test]
    fn an_empty_span_gets_one_caret() {
        assert_eq!(snippet("1 + ", 4..4), "1 | 1 + \n  |     ^");
    }

    #[test]
    fn only_the_first_line_of_a_span_is_underlined() {
        assert_eq!(snippet("x\n f(a,\n b)", 3..11), "2 |  f(a,\n  |  ^^^^");
        assert_eq!(snippet("f(a,\r\n b)", 0..9), "1 | f(a,\n  | ^^^^");
    }

    #[test]
    fn the_gutter_fits_the_line_number() {
        let source = format!("{}x", "\n".repeat(11));
        let location = Location::new(&source, 11..12);
        assert_eq!((location.line, location.column), (12, 1));
        assert_eq!(location.snippet, "12 | x\n   | ^");
    }

    #[test]
    fn tabs_are_kept_in_the_padding() {
        assert_eq!(snippet("\ta + b", 5..6), "1 | \ta + b\n  | \t    ^");
    }

    #[test]
    fn locating_keeps_the_kind_and_payload_and_replaces_any_location() {
        let err: Error = ErrorKind::Custom("need 2 args".into()).into();
        assert_eq!(err.location(), None);
        assert_eq!(err.to_string(), "need 2 args");
        let err = err.located("f(1)", 0..4);
        assert_eq!(err.kind(), &ErrorKind::Custom("need 2 args".into()));
        assert_eq!(err.location().unwrap().span(), 0..4);
        assert_eq!(err.to_string(), "need 2 args at line 1, column 1\n1 | f(1)\n  | ^^^^");
        // a later location, from an outer source, replaces it
        let err = err.located("g()", 0..3);
        assert_eq!(err.kind(), &ErrorKind::Custom("need 2 args".into()));
        assert_eq!(err.location().unwrap().snippet, "1 | g()\n  | ^^^");
    }
}
