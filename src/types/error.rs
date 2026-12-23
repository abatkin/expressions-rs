//! Errors from parsing and evaluating expressions and templates.

use std::fmt;
use std::ops::Range;

use thiserror::Error as ThisError;
use unicode_width::UnicodeWidthStr;

/// What went wrong, with where it went wrong when that is known.
///
/// Match on [`Error::kind`]. Errors from parsing and evaluating carry a
/// [`Location`] in the text the caller wrote: for an expression in a
/// [`Template`](crate::template::Template), that is the whole template.
///
/// Host code (functions, objects, [`Coercions`](crate::types::coerce::Coercions)
/// and render callbacks) returns an error without a location, usually by
/// converting an [`ErrorKind`] with `into()`. The evaluator then locates it at
/// the member, index, call, operation or interpolation that produced it,
/// keeping the kind and its payload unchanged.
///
/// An error from host code that already has a location came from parsing or
/// evaluating some other source, such as an object member defined by another
/// expression. The evaluator does not overwrite that location. It returns a
/// new error with the same kind, located in the caller's text, whose
/// [`cause`](Error::cause) (also its [`source`](std::error::Error::source)) is
/// the host's error, unchanged. The cause is not part of the message, so error
/// reporters that walk the `source()` chain show each error once.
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
///
/// Two errors are equal when their kinds, locations and whole chains of causes
/// are equal. Cloning, comparing, formatting with `Debug` and dropping an error
/// walk its chain of causes without recursing, so a long chain needs no more
/// native stack than a short one.
pub struct Error {
    kind: ErrorKind,
    // Boxed, so that a `Result` carrying one stays small. Only a located error
    // can have a cause, so the cause shares the box.
    located: Option<Box<Located>>,
}

struct Located {
    location: Location,
    cause: Option<Error>,
}

/// Drops the chain of causes one link at a time. Each cause is detached from
/// its own cause before it is dropped, so no drop goes deeper than one link.
impl Drop for Located {
    fn drop(&mut self) {
        let mut next = self.cause.take();
        while let Some(mut error) = next {
            next = error.located.as_mut().and_then(|located| located.cause.take());
        }
    }
}

/// The kinds of [`Error`].
#[derive(ThisError, Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    #[error("cannot iterate {0}")]
    NotIterable(String),
    #[error("template {0} limit exceeded")]
    LimitExceeded(&'static str),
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
        Self { kind, located: None }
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
        self.located.as_deref().map(|located| &located.location)
    }

    /// The error from host code that this one was located from, when that
    /// error already had a location of its own, in some other source. The same
    /// as [`source`](std::error::Error::source), without the downcast.
    ///
    /// ```
    /// use std::rc::Rc;
    /// use simple_expressions::evaluator::{evaluate, VariableResolver};
    /// use simple_expressions::types::error::ErrorKind;
    /// use simple_expressions::types::function;
    /// use simple_expressions::types::value::Value;
    ///
    /// struct Vars;
    /// impl VariableResolver for Vars {
    ///     fn resolve(&self, name: &str) -> Option<Value> {
    ///         // `load` evaluates an expression of its own, which fails
    ///         (name == "load").then(|| function::new(Rc::new(|_: &[Value], _: &_| evaluate("1 + nope", &Vars))))
    ///     }
    /// }
    ///
    /// let err = evaluate("2 * load()", &Vars).unwrap_err();
    /// // located at the call, in the text the caller wrote
    /// assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "nope"));
    /// assert_eq!(err.location().unwrap().span(), 4..10);
    /// // the host's error, located in its own text
    /// let cause = err.cause().unwrap();
    /// assert_eq!(cause.location().unwrap().snippet, "1 | 1 + nope\n  |     ^^^^");
    /// assert_eq!(cause.cause(), None);
    /// ```
    pub fn cause(&self) -> Option<&Error> {
        self.located.as_deref().and_then(|located| located.cause.as_ref())
    }

    /// This error, located at bytes `span` of `source`. An error that already
    /// has a location, in some other source, becomes the cause of a new error
    /// of the same kind instead.
    pub(crate) fn located(self, source: &str, span: Range<usize>) -> Self {
        let location = Location::new(source, span);
        let (kind, cause) = match self.located {
            None => (self.kind, None),
            Some(_) => (self.kind.clone(), Some(self)),
        };
        Self {
            kind,
            located: Some(Box::new(Located { location, cause })),
        }
    }

    /// This error, then each cause in turn.
    fn chain(&self) -> impl Iterator<Item = &Error> {
        std::iter::successors(Some(self), |error| error.cause())
    }
}

/// Rebuilds the chain from its innermost error outwards.
impl Clone for Error {
    fn clone(&self) -> Self {
        let links: Vec<&Error> = self.chain().collect();
        let mut cause = None;
        for link in links.into_iter().rev() {
            let located = link.located.as_deref().map(|located| {
                Box::new(Located {
                    location: located.location.clone(),
                    cause: cause.take(),
                })
            });
            cause = Some(Error { kind: link.kind.clone(), located });
        }
        cause.expect("a chain has at least one error")
    }
}

/// Compares the chains link by link.
impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        fn fields(error: &Error) -> (&ErrorKind, Option<&Location>) {
            (error.kind(), error.location())
        }
        self.chain().map(fields).eq(other.chain().map(fields))
    }
}

/// The kind and location, then, if there are any, the causes as a flat list,
/// outermost first.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /// One error's kind and location, without its causes.
        struct Link<'a>(&'a Error);
        impl fmt::Debug for Link<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct("Error").field("kind", &self.0.kind).field("location", &self.0.location()).finish()
            }
        }
        /// The causes of an error, as a list of links.
        struct Causes<'a>(&'a Error);
        impl fmt::Debug for Causes<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_list().entries(self.0.chain().skip(1).map(Link)).finish()
            }
        }

        let mut out = f.debug_struct("Error");
        out.field("kind", &self.kind).field("location", &self.location());
        if self.cause().is_some() {
            out.field("causes", &Causes(self));
        }
        out.finish()
    }
}

impl From<ErrorKind> for Error {
    fn from(kind: ErrorKind) -> Self {
        Self::new(kind)
    }
}

/// The kind's message, then the location and its snippet on the lines after.
/// The [`cause`](Error::cause), if any, is not shown.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.kind)?;
        if let Some(location) = self.location() {
            write!(f, " at line {}, column {}\n{}", location.line, location.column, location.snippet)?;
        }
        Ok(())
    }
}

/// The [`source`](std::error::Error::source) is the [`cause`](Error::cause).
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause().map(|cause| cause as _)
    }
}

impl Location {
    /// The location of bytes `span` of `source`, which must lie on character
    /// boundaries within it, as spans from the parser do.
    pub(crate) fn new(source: &str, span: Range<usize>) -> Self {
        let Range { start: offset, end } = span;
        let (line, column) = line_col(source, offset);

        let line_start = source[..offset].rfind('\n').map_or(0, |i| i + 1);
        let line_end = source[offset..].find('\n').map_or(source.len(), |i| offset + i);
        // The parser treats "\r\n" as one line break, so the "\r" is not part of the line.
        let text = source[line_start..line_end].strip_suffix('\r').unwrap_or(&source[line_start..line_end]);
        let text_end = line_start + text.len();

        // Padded and underlined by display width, so the caret lines up under
        // wide characters. Tabs are kept, however wide the terminal draws them.
        // Each stretch between tabs is measured whole, so a sequence such as a
        // joined emoji counts as the one character it is drawn as.
        let pad = source[line_start..offset].split('\t').map(|stretch| " ".repeat(stretch.width())).collect::<Vec<_>>().join("\t");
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
    fn a_joined_emoji_pads_as_one_wide_character() {
        // woman, zero-width joiner, laptop: drawn as one two-cell character
        let source = "\u{1F469}\u{200D}\u{1F4BB} ${missing}";
        let offset = source.find("missing").unwrap();
        assert_eq!(snippet(source, offset..offset + 7), format!("1 | {source}\n  |      ^^^^^^^"));
        assert_eq!(snippet("\u{1F469}\u{200D}\u{1F4BB}\tx", 12..13), "1 | \u{1F469}\u{200D}\u{1F4BB}\tx\n  |   \t^");
    }

    #[test]
    fn locating_keeps_the_kind_and_payload() {
        let err: Error = ErrorKind::Custom("need 2 args".into()).into();
        assert_eq!(err.location(), None);
        assert_eq!(err.to_string(), "need 2 args");
        let err = err.located("f(1)", 0..4);
        assert_eq!(err.kind(), &ErrorKind::Custom("need 2 args".into()));
        assert_eq!(err.location().unwrap().span(), 0..4);
        assert_eq!(err.to_string(), "need 2 args at line 1, column 1\n1 | f(1)\n  | ^^^^");
        assert_eq!(err.cause(), None);
        assert!(std::error::Error::source(&err).is_none());
    }

    #[test]
    fn locating_a_located_error_keeps_it_as_the_cause() {
        let inner = Error::from(ErrorKind::Custom("need 2 args".into())).located("f(1)", 0..4);
        let outer = inner.clone().located("x + g()", 4..7);
        // the same kind, located in the outer source
        assert_eq!(outer.kind(), inner.kind());
        assert_eq!(outer.location().unwrap().snippet, "1 | x + g()\n  |     ^^^");
        // the inner error, unchanged
        assert_eq!(outer.cause(), Some(&inner));
        let source = std::error::Error::source(&outer).unwrap();
        assert_eq!(source.downcast_ref::<Error>(), Some(&inner));
        // the message leaves out the cause
        assert_eq!(outer.to_string(), "need 2 args at line 1, column 5\n1 | x + g()\n  |     ^^^");
        // a third location wraps again, so each error keeps its own
        let outermost = outer.clone().located("h()", 0..3);
        assert_eq!(outermost.cause(), Some(&outer));
        assert_eq!(outermost.cause().and_then(Error::cause), Some(&inner));
    }

    /// Equality compares the whole chain, not just the outermost error.
    #[test]
    fn equality_compares_causes() {
        let from = |inner_span: Range<usize>| Error::from(ErrorKind::Custom("bad".into())).located("abcdef", inner_span).located("f()", 0..3);
        assert_eq!(from(1..2), from(1..2));
        let (a, b) = (from(1..2), from(3..4));
        assert_eq!((a.kind(), a.location()), (b.kind(), b.location()));
        assert_ne!(a, b);
        // nor is a located error equal to the same error with a cause
        let plain = Error::from(ErrorKind::Custom("bad".into())).located("f()", 0..3);
        assert_eq!((a.kind(), a.location()), (plain.kind(), plain.location()));
        assert_ne!(a, plain);
    }

    /// A chain as long as a host can build, by returning the previous error
    /// from each callback, is cloned, compared, formatted and dropped on a
    /// small stack.
    #[test]
    fn a_long_chain_needs_no_more_stack() {
        const DEPTH: usize = 100_000;
        let run = || {
            let mut err = Error::from(ErrorKind::Custom("bad".into()));
            for _ in 0..DEPTH {
                err = err.located("f()", 0..3);
            }
            assert_eq!(err.chain().count(), DEPTH);
            let copy = err.clone();
            assert_eq!(copy, err);
            assert_eq!(format!("{:?}", copy).matches("Error {").count(), DEPTH);
            drop(err);
            drop(copy);
        };
        std::thread::Builder::new().stack_size(64 * 1024).spawn(run).unwrap().join().expect("the thread failed");
    }

    #[test]
    fn debug_lists_the_causes_outermost_first() {
        let fresh = Error::from(ErrorKind::DivideByZero);
        assert_eq!(format!("{:?}", fresh), "Error { kind: DivideByZero, location: None }");
        let err = fresh.located("1/0", 1..2).located("f()", 0..3);
        let debug = format!("{:?}", err);
        assert!(debug.starts_with("Error { kind: DivideByZero, location: Some(Location { offset: 0, end: 3,"), "{}", debug);
        assert!(debug.contains(", causes: [Error { kind: DivideByZero, location: Some(Location { offset: 1, end: 2,"), "{}", debug);
        assert_eq!(debug.matches("Error {").count(), 2, "{}", debug);
    }
}
