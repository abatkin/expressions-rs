//! Strings with `${...}` expressions in them, parsed once and evaluated later.

mod block;
pub use block::{BlockTemplate, EvalLimits};
use std::ops::Range;
use std::sync::Arc;

use crate::evaluator::{Evaluator, VariableResolver};
use crate::parser;
use crate::types::coerce::{Coercions, STANDARD};
use crate::types::error::Result;
use crate::types::expression::Expression;
use crate::types::reference::Reference;
use crate::types::value::Value;

/// A string with zero or more `${...}` expressions, parsed but not evaluated.
///
/// `$${` produces a literal `${`; any other `$` is literal text.
///
/// ```
/// use simple_expressions::evaluator::VariableResolver;
/// use simple_expressions::template::Template;
/// use simple_expressions::types::value::Value;
///
/// struct Vars;
/// impl VariableResolver for Vars {
///     fn resolve(&self, name: &str) -> Option<Value> {
///         (name == "name").then(|| Value::from("world"))
///     }
/// }
///
/// // Syntax errors are reported here, before anything is resolved.
/// let greeting = Template::parse("Hello ${name}! Cost: $${price}").unwrap();
/// assert!(!greeting.is_literal());
/// assert_eq!(greeting.evaluate(&Vars).unwrap(), "Hello world! Cost: ${price}");
///
/// assert!(Template::parse("Hello ${name").is_err());
/// assert_eq!(Template::parse("$${not an expression}").unwrap().as_literal(), Some("${not an expression}"));
/// ```
#[derive(Debug, Clone)]
pub struct Template {
    /// Shared with every expression in `segments`.
    source: Arc<str>,
    segments: Vec<Segment>,
}

/// Templates are equal when their sources are: the source decides the segments.
impl PartialEq for Template {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

/// One piece of a [`Template`].
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    /// Text with escapes applied.
    Literal(String),
    /// A `${...}` expression.
    Expression {
        /// Shares the template's source: its [`Expression::source`] is the
        /// whole template, and its spans are positions in it.
        expr: Expression,
        /// Byte range of the whole `${...}` in [`Template::source`].
        span: Range<usize>,
    },
}

impl Template {
    /// Parse every `${...}` in `input`. Nothing is resolved or evaluated.
    ///
    /// Parse errors are [`ErrorKind::Parse`], located in `input` as a whole
    /// rather than in the expression the error occurred in. A `${` with no
    /// matching `}` is a parse error.
    ///
    /// [`ErrorKind::Parse`]: crate::types::error::ErrorKind::Parse
    pub fn parse(input: &str) -> Result<Template> {
        Self::parse_with(input, &parser::ParseOptions::default())
    }

    /// As [`Template::parse`], with the given limits, which apply to each
    /// `${...}` separately.
    pub fn parse_with(input: &str, options: &parser::ParseOptions) -> Result<Template> {
        let source: Arc<str> = Arc::from(input);
        let mut segments = Vec::new();
        let mut literal = String::new();
        let mut pos = 0;

        while let Some(found) = input[pos..].find("${") {
            let dollar = pos + found;
            // Scanning left to right, `$${` is seen before the `${` inside it, so
            // the first `${` is an escape exactly when a `$` comes right before it.
            // This also makes `$$${` a literal `$` followed by the escape.
            if dollar > pos && input.as_bytes()[dollar - 1] == b'$' {
                literal.push_str(&input[pos..dollar - 1]);
                literal.push_str("${");
                pos = dollar + 2;
                continue;
            }

            literal.push_str(&input[pos..dollar]);
            if !literal.is_empty() {
                segments.push(Segment::Literal(std::mem::take(&mut literal)));
            }

            // Parsing against the whole input, rather than the slice after `${`,
            // keeps error positions anchored to what the caller wrote -- otherwise
            // they would be relative to the slice, earlier and possibly on the
            // wrong line.
            let start = dollar + 2;
            let (expr, consumed) = parser::parse_internal(&source, start, parser::ExprMode::Interpolation, options)?;
            let end = start + consumed;
            segments.push(Segment::Expression { expr, span: dollar..end });
            pos = end;
        }

        literal.push_str(&input[pos..]);
        if !literal.is_empty() {
            segments.push(Segment::Literal(literal));
        }

        Ok(Template { source, segments })
    }

    /// The text as written, before escapes are applied.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The parsed pieces, in order. Adjacent literal text is merged.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// True when the source held no `${...}`, so evaluation cannot fail.
    pub fn is_literal(&self) -> bool {
        self.segments.iter().all(|s| matches!(s, Segment::Literal(_)))
    }

    /// The evaluated text, if [`Template::is_literal`].
    pub fn as_literal(&self) -> Option<&str> {
        match self.segments.as_slice() {
            [] => Some(""),
            [Segment::Literal(s)] => Some(s),
            _ => None,
        }
    }

    /// Every variable the template's expressions read, without evaluating
    /// them, as [`Expression::references`] gives for each `${...}` in turn.
    /// Spans are positions in the whole template.
    ///
    /// ```
    /// use simple_expressions::template::Template;
    ///
    /// let t = Template::parse("${env.HOME}/bin:${profile}/bin").unwrap();
    /// let refused: Vec<_> = t.references().filter(|r| r.root() != "env").map(|r| (r.root(), r.span())).collect();
    /// assert_eq!(refused, [("profile", 18..25)]);
    /// ```
    pub fn references(&self) -> impl Iterator<Item = Reference<'_>> {
        self.expressions().flat_map(Expression::references)
    }

    /// The byte range of every call in the template's expressions, as
    /// [`Expression::calls`] gives for each `${...}` in turn. Spans are
    /// positions in the whole template.
    pub fn calls(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.expressions().flat_map(Expression::calls)
    }

    fn expressions(&self) -> impl Iterator<Item = &Expression> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Expression { expr, .. } => Some(expr),
            Segment::Literal(_) => None,
        })
    }

    /// Evaluate every expression, rendered with `Display`, and join the results to
    /// the literal text.
    ///
    /// The template is unchanged by this, so it can be evaluated again, with the
    /// same or different variables.
    pub fn evaluate<T: VariableResolver>(&self, resolver: &T) -> Result<String> {
        self.evaluate_with(resolver, &STANDARD)
    }

    /// Like [`Template::evaluate`], with an explicit coercion policy.
    ///
    /// The template was parsed already, and evaluating it does not parse it
    /// again. A failure is located at the subexpression that failed, as
    /// [`Evaluator::evaluate`] describes, in the template's source.
    ///
    /// Host code (an object, a function or the coercions) can return an error
    /// of any kind, including [`ErrorKind::Parse`](crate::types::error::ErrorKind::Parse)
    /// if it parsed some source of its own. That error keeps its kind, located
    /// at the call or member in the template, and if it had a location in the
    /// host's source, it is kept as the returned error's
    /// [`cause`](crate::types::error::Error::cause), to show that source.
    pub fn evaluate_with<T: VariableResolver>(&self, resolver: &T, coercions: &dyn Coercions) -> Result<String> {
        self.evaluate_rendered(resolver, coercions, |value| Ok(value.to_string()))
    }

    /// Like [`Template::evaluate_with`], but each expression's value is turned
    /// into text by `render` instead of `Display`.
    ///
    /// `render` is called once per expression, left to right, after it evaluates
    /// successfully. An `Err` from it is returned with its kind unchanged,
    /// located at the whole `${...}` whose value it rejected. If it already had
    /// a location, in some other source, it becomes the returned error's
    /// [`cause`](crate::types::error::Error::cause).
    ///
    /// ```
    /// use simple_expressions::evaluator::VariableResolver;
    /// use simple_expressions::template::Template;
    /// use simple_expressions::types::coerce::STANDARD;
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
    /// // accept only scalars
    /// let scalars_only = |v: &Value| match v {
    ///     Value::Primitive(p) => Ok(p.to_string()),
    ///     other => Err(ErrorKind::TypeMismatch(format!("cannot interpolate a {}", other.type_name())).into()),
    /// };
    ///
    /// let ok = Template::parse("n=${1 + 2}").unwrap();
    /// assert_eq!(ok.evaluate_rendered(&NoVars, &STANDARD, scalars_only).unwrap(), "n=3");
    ///
    /// let bad = Template::parse("a${1}b${[1, 2]}").unwrap();
    /// let err = bad.evaluate_rendered(&NoVars, &STANDARD, scalars_only).unwrap_err();
    /// assert!(matches!(err.kind(), ErrorKind::TypeMismatch(m) if m == "cannot interpolate a list"));
    /// assert_eq!(err.location().unwrap().span(), 6..15);
    /// assert_eq!(
    ///     err.to_string(),
    ///     "type mismatch: cannot interpolate a list at line 1, column 7\n\
    ///      1 | a${1}b${[1, 2]}\n  \
    ///        |       ^^^^^^^^^"
    /// );
    /// ```
    pub fn evaluate_rendered<T, R>(&self, resolver: &T, coercions: &dyn Coercions, mut render: R) -> Result<String>
    where
        T: VariableResolver,
        R: FnMut(&Value) -> Result<String>,
    {
        let evaluator = Evaluator::new_with_coercions(resolver, coercions);
        let mut out = String::with_capacity(self.source.len());
        for segment in &self.segments {
            match segment {
                Segment::Literal(text) => out.push_str(text),
                Segment::Expression { expr, span } => {
                    // evaluation errors come back located within `expr`
                    let value = evaluator.evaluate(expr)?;
                    let text = render(&value).map_err(|error| error.located(&self.source, span.clone()))?;
                    out.push_str(&text);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::error::{Error, ErrorKind};
    use std::cell::RefCell;

    struct Vars;
    impl VariableResolver for Vars {
        fn resolve(&self, name: &str) -> Option<Value> {
            match name {
                "x" => Some(Value::from(10i64)),
                "name" => Some(Value::from("world")),
                _ => None,
            }
        }
    }

    fn eval(input: &str) -> String {
        Template::parse(input).unwrap().evaluate(&Vars).unwrap()
    }

    /// `(line, column, offset)` of the location of `err`.
    fn position(err: &Error) -> (usize, usize, usize) {
        let location = err.location().unwrap_or_else(|| panic!("no location: {:?}", err));
        (location.line, location.column, location.offset)
    }

    fn parse_failure(input: &str) -> (usize, usize, usize) {
        let err = Template::parse(input).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::Parse(_)), "expected a parse error, got: {:?}", err);
        position(&err)
    }

    #[test]
    fn segments_and_source() {
        let t = Template::parse("a${x}b${name}").unwrap();
        assert_eq!(t.source(), "a${x}b${name}");
        let shape: Vec<_> = t
            .segments()
            .iter()
            .map(|s| match s {
                Segment::Literal(text) => (text.as_str(), None),
                Segment::Expression { expr, span } => (expr.as_str(), Some(span.clone())),
            })
            .collect();
        assert_eq!(shape, [("a", None), ("x", Some(1..5)), ("b", None), ("name", Some(6..13))]);
        assert_eq!(&t.source()[1..5], "${x}");
        assert_eq!(&t.source()[6..13], "${name}");
        assert_eq!(t.evaluate(&Vars).unwrap(), "a10bworld");
    }

    #[test]
    fn is_literal() {
        for input in ["", "abc", "a$b", "$${x}", "$", "$$", "$x", "}"] {
            let t = Template::parse(input).unwrap();
            assert!(t.is_literal(), "{:?}", input);
            assert_eq!(t.as_literal(), Some(t.evaluate(&Vars).unwrap().as_str()), "{:?}", input);
        }
        for input in ["${x}", "a${x}", "$${x}${x}"] {
            let t = Template::parse(input).unwrap();
            assert!(!t.is_literal(), "{:?}", input);
            assert_eq!(t.as_literal(), None, "{:?}", input);
        }
    }

    #[test]
    fn literal_templates_evaluate_without_resolving_anything() {
        struct Panics;
        impl VariableResolver for Panics {
            fn resolve(&self, _: &str) -> Option<Value> {
                panic!("a literal template resolved a variable")
            }
        }
        assert_eq!(Template::parse("a$b $${x}").unwrap().evaluate(&Panics).unwrap(), "a$b ${x}");
    }

    #[test]
    fn dollar_brace_escape() {
        assert_eq!(eval("$${x}"), "${x}");
        assert_eq!(eval("$$${x}"), "$${x}");
        assert_eq!(eval("$$$${x}"), "$$${x}");
        assert_eq!(eval("a$${b}${'c'}"), "a${b}c");
        assert_eq!(eval("$${"), "${");
        assert_eq!(eval("${x}$${x}${x}"), "10${x}10");
        assert_eq!(eval("$${${x}}"), "${10}");
        // the escape does not hide a syntax error that follows it
        assert_eq!(parse_failure("$${ ${1 + + }"), (1, 11, 10));
    }

    #[test]
    fn other_dollars_are_literal() {
        assert_eq!(eval("$"), "$");
        assert_eq!(eval("$$"), "$$");
        assert_eq!(eval("$x"), "$x");
        assert_eq!(eval("a$"), "a$");
        assert_eq!(eval("$ {x}"), "$ {x}");
        assert_eq!(eval("{x}"), "{x}");
        assert_eq!(eval("$x${x}"), "$x10");
    }

    #[test]
    fn multibyte_text_around_expressions() {
        let t = Template::parse("é$${é}${name}ü").unwrap();
        assert_eq!(t.evaluate(&Vars).unwrap(), "é${é}worldü");
    }

    /// A comment inside `${...}` ends at the closing "}" as well as at a line
    /// break. Without that it swallowed the delimiter, and then either failed to
    /// parse or silently ate template text up to some later "}".
    #[test]
    fn comments_end_at_the_closing_brace() {
        assert_eq!(eval("a ${x // note} b"), "a 10 b");
        assert_eq!(eval("a ${x // note} b\n} c"), "a 10 b\n} c");
        assert_eq!(eval("${x // note\n}"), "10");
        assert_eq!(eval("${x + // note\n 1}"), "11");
        // the first "}" ends it, even one meant as part of the comment
        assert_eq!(eval("${x // a } b}"), "10 b}");
        // and a "}" in a string is not a delimiter
        assert_eq!(eval("${'//}' // c}"), "//}");
        // including a comment that opens the interpolation, before any expression
        assert_eq!(eval("a ${// note\nx} b"), "a 10 b");
        assert_eq!(eval("a ${ // note\nx} b"), "a 10 b");
        // ..........................01234567890
        assert_eq!(parse_failure("a ${// c} lost\nx} b"), (1, 9, 8));
        assert_eq!(parse_failure("a ${ // c} lost\nx} b"), (1, 10, 9));
    }

    #[test]
    fn percent_is_modulo_in_an_interpolation() {
        assert_eq!(eval("${10 % 3}"), "1");
        assert_eq!(parse_failure("${10 %}"), (1, 7, 6));
        assert_eq!(eval("${1 // %} x"), "1 x");
    }

    /// Each segment: an expression's text with the span of its whole `${...}`,
    /// or literal text.
    fn shape(t: &Template) -> Vec<(&str, Option<Range<usize>>)> {
        t.segments()
            .iter()
            .map(|s| match s {
                Segment::Literal(text) => (text.as_str(), None),
                Segment::Expression { expr, span } => (expr.as_str(), Some(span.clone())),
            })
            .collect()
    }

    /// An interpolation ends at the `}` that closes it, and the template's text
    /// resumes right after.
    #[test]
    fn interpolations_end_at_their_closing_brace() {
        // a comment that runs up to the closing `}`
        // ............................01234567890123
        let t = Template::parse("a ${x // note} b").unwrap();
        assert_eq!(shape(&t), [("a ", None), ("x", Some(2..14)), (" b", None)]);
        assert_eq!(t.evaluate(&Vars).unwrap(), "a 10 b");

        // a quoted `}` is string data
        // ............................012345
        let t = Template::parse("${'}'} tail").unwrap();
        assert_eq!(shape(&t), [("'}'", Some(0..6)), (" tail", None)]);
        assert_eq!(t.evaluate(&Vars).unwrap(), "} tail");

        // nested dictionaries close their own braces, then the interpolation's
        // ............................012345678901234567
        let t = Template::parse("${{'a': {'b': 1}}} text}").unwrap();
        assert_eq!(shape(&t), [("{'a': {'b': 1}}", Some(0..18)), (" text}", None)]);
        let t = Template::parse("${{'a': {'b': x}}['a']['b']}}").unwrap();
        assert_eq!(shape(&t), [("{'a': {'b': x}}['a']['b']", Some(0..28)), ("}", None)]);
        assert_eq!(t.evaluate(&Vars).unwrap(), "10}");
    }

    /// A syntax error in an interpolation that spans lines is located in the
    /// template, on the line where it is.
    #[test]
    fn syntax_error_in_a_multiline_interpolation() {
        let input = "Dear ${name},\n  total: ${x +\n    2 * * 3\n  } due";
        let err = Template::parse(input).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::Parse(m) if m == "expected an expression, found '*'"), "{:?}", err);
        assert_eq!(position(&err), (3, 9, input.find("* 3").unwrap()));
        assert_eq!(err.location().unwrap().snippet, "3 |     2 * * 3\n  |         ^");

        // and an unclosed one, at the end of the template
        let input = "a ${x}\nb ${[1,\n  2]";
        let err = Template::parse(input).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::Parse(m) if m == "expected an operator or '}', found the end of the input"), "{:?}", err);
        assert_eq!(position(&err), (3, 5, input.len()));
        assert_eq!(err.location().unwrap().snippet, "3 |   2]\n  |     ^");
    }

    #[test]
    fn unclosed_interpolation_is_a_parse_error() {
        // ............................01234567
        assert_eq!(parse_failure("abc ${x"), (1, 8, 7));
        assert!(matches!(Template::parse("${").unwrap_err().kind(), ErrorKind::Parse(_)));
        assert!(matches!(Template::parse("a ${'}'").unwrap_err().kind(), ErrorKind::Parse(_)));
    }

    #[test]
    fn syntax_error_in_second_expression() {
        // ............................0123456789012345678
        assert_eq!(parse_failure("${x} and ${2 * * }"), (1, 16, 15));
    }

    #[test]
    fn syntax_error_on_a_later_line() {
        // line 3 starts at byte 18; the error is the second `*`, column 13
        assert_eq!(parse_failure("first ${x}\nsecond\nthird ${2 * * }"), (3, 13, 30));
        let err = Template::parse("first ${x}\nsecond\nthird ${2 * * }").unwrap_err();
        assert_eq!(err.location().unwrap().snippet, "3 | third ${2 * * }\n  |             ^");
    }

    #[test]
    fn evaluation_failure_is_located_at_the_failing_subexpression() {
        // ...........................012345678901234567890
        let t = Template::parse("${x} and ${missing}!").unwrap();
        let err = t.evaluate(&Vars).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "missing"), "{:?}", err);
        assert_eq!(position(&err), (1, 12, 11));
        assert_eq!(err.location().unwrap().span(), 11..18);
    }

    #[test]
    fn evaluation_failure_on_a_later_line() {
        let t = Template::parse("${x}\n  é ${1 / 0}").unwrap();
        let err = t.evaluate(&Vars).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::DivideByZero));
        // `é` is two bytes, one column; the error is at the `/`
        assert_eq!(position(&err), (2, 9, 14));
        assert_eq!(err.to_string(), "divide by zero at line 2, column 9\n2 |   é ${1 / 0}\n  |         ^");
    }

    #[test]
    fn templates_can_be_reused_and_cloned() {
        let t = Template::parse("${x + 1}").unwrap();
        let copy = t.clone();
        assert_eq!(t.evaluate(&Vars).unwrap(), "11");
        assert_eq!(t.evaluate(&Vars).unwrap(), "11");
        assert_eq!(copy, t);
        assert_eq!(copy.evaluate(&Vars).unwrap(), "11");
    }

    /// Evaluating leaves nothing behind in the template: every rendering of it
    /// is the same.
    #[test]
    fn rendering_repeatedly_gives_the_same_text() {
        let t = Template::parse("${x} ${name.toUpper()} ${[x, x * 2][1]} ${{'k': name}['k']} ${x > 5 && name != ''} ${-(x ^ 2)} $${x}").unwrap();
        let first = t.evaluate(&Vars).unwrap();
        assert_eq!(first, "10 WORLD 20 world true -100 ${x}");
        for _ in 0..5 {
            assert_eq!(t.evaluate(&Vars).unwrap(), first);
            assert_eq!(t.evaluate_rendered(&Vars, &STANDARD, |v| Ok(v.to_string())).unwrap(), first);
        }
        // and a failure does not disturb the next rendering either
        let partial = Template::parse("${x} ${missing}").unwrap();
        for _ in 0..3 {
            assert!(partial.evaluate(&Vars).is_err());
        }
        assert_eq!(t.evaluate(&Vars).unwrap(), first);
    }

    /// The expressions share the template's source, so their spans are
    /// positions in the template.
    #[test]
    fn expressions_share_the_template_source() {
        // ............................0123456789012345 (é is two bytes)
        let t = Template::parse("ab ${ x + 1 } é${name}").unwrap();
        let exprs: Vec<_> = t
            .segments()
            .iter()
            .filter_map(|s| match s {
                Segment::Expression { expr, .. } => Some(expr),
                Segment::Literal(_) => None,
            })
            .collect();
        assert_eq!(exprs.len(), 2);
        for expr in &exprs {
            assert_eq!(expr.source(), t.source());
        }
        assert_eq!((exprs[0].span(), exprs[0].as_str()), (6..11, "x + 1"));
        assert_eq!((exprs[1].span(), exprs[1].as_str()), (18..22, "name"));
    }

    /// Renders scalars with `Display`, rejects anything else.
    fn scalars_only(value: &Value) -> Result<String> {
        match value {
            Value::Primitive(p) => Ok(p.to_string()),
            other => Err(ErrorKind::TypeMismatch(format!("cannot interpolate a {}", other.type_name())).into()),
        }
    }

    #[test]
    fn renderer_output_is_joined_to_the_literal_text() {
        let t = Template::parse("<${x}|${name}>").unwrap();
        assert_eq!(t.evaluate_rendered(&Vars, &STANDARD, |v| Ok(format!("[{}]", v))).unwrap(), "<[10]|[world]>");
    }

    #[test]
    fn rejected_value_identifies_the_expression() {
        // ...........................01234567
        let t = Template::parse("a${x}b${[1, 2]}").unwrap();
        let err = t.evaluate_rendered(&Vars, &STANDARD, scalars_only).unwrap_err();
        assert_eq!(position(&err), (1, 7, 6));
        // the whole `${...}`
        assert!(matches!(t.segments()[3], Segment::Expression { ref span, .. } if *span == err.location().unwrap().span()));
        // the caller's error, unchanged
        assert!(matches!(err.kind(), ErrorKind::TypeMismatch(m) if m == "cannot interpolate a list"), "{:?}", err);
    }

    #[test]
    fn rejected_value_on_a_later_line() {
        let t = Template::parse("one ${x}\ntwo ${{'a': 1}}").unwrap();
        let err = t.evaluate_rendered(&Vars, &STANDARD, scalars_only).unwrap_err();
        assert_eq!(position(&err), (2, 5, 13));
        assert_eq!(err.location().unwrap().snippet, "2 | two ${{'a': 1}}\n  |     ^^^^^^^^^^^");
    }

    /// A render error located in some other source is located again in this
    /// template, keeping its kind, with the render error as its cause.
    #[test]
    fn located_render_errors_become_the_cause() {
        let elsewhere = Template::parse("0123456789 ${nope}").unwrap().evaluate(&Vars).unwrap_err();
        let t = Template::parse("a ${x}").unwrap();
        let err = t.evaluate_rendered(&Vars, &STANDARD, |_| Err(elsewhere.clone())).unwrap_err();
        assert_eq!(err.kind(), elsewhere.kind());
        assert_eq!(err.location().unwrap().span(), 2..6);
        assert_eq!(err.cause(), Some(&elsewhere));
    }

    #[test]
    fn render_sees_each_successful_expression_once_in_order() {
        let seen = RefCell::new(Vec::new());
        let t = Template::parse("lit $${esc} ${x} more ${name}$${} ${x + 1} end").unwrap();
        let out = t
            .evaluate_rendered(&Vars, &STANDARD, |v| {
                seen.borrow_mut().push(v.to_string());
                Ok(v.to_string())
            })
            .unwrap();
        assert_eq!(out, "lit ${esc} 10 more world${} 11 end");
        // literal text and escapes never reach the renderer
        assert_eq!(*seen.borrow(), ["10", "world", "11"]);
    }

    #[test]
    fn literal_templates_never_call_render() {
        for input in ["", "abc", "$${x}", "a$b$$c"] {
            let t = Template::parse(input).unwrap();
            let out = t.evaluate_rendered(&Vars, &STANDARD, |_| panic!("render called for {:?}", input)).unwrap();
            assert_eq!(Some(out.as_str()), t.as_literal());
        }
    }

    #[test]
    fn evaluation_failure_wins_before_render() {
        let seen = RefCell::new(Vec::new());
        let t = Template::parse("${x}${missing}${name}").unwrap();
        let err = t
            .evaluate_rendered(&Vars, &STANDARD, |v| {
                seen.borrow_mut().push(v.to_string());
                Ok(v.to_string())
            })
            .unwrap_err();
        assert_eq!(position(&err), (1, 7, 6));
        assert!(matches!(err.kind(), ErrorKind::ResolveFailed(_)), "{:?}", err);
        // the failed expression's value never reached render, and evaluation stopped there
        assert_eq!(*seen.borrow(), ["10"]);
    }

    #[test]
    fn render_failure_stops_evaluation() {
        struct Counting(RefCell<Vec<String>>);
        impl VariableResolver for Counting {
            fn resolve(&self, name: &str) -> Option<Value> {
                self.0.borrow_mut().push(name.to_string());
                Some(Value::from(1i64))
            }
        }
        let resolver = Counting(RefCell::new(Vec::new()));
        let t = Template::parse("${a}${b}${c}").unwrap();
        let err = t.evaluate_rendered(&resolver, &STANDARD, |_| Err(ErrorKind::Custom("no".into()).into())).unwrap_err();
        assert_eq!(err.location().unwrap().span(), 0..4);
        assert_eq!(err.kind(), &ErrorKind::Custom("no".into()));
        assert_eq!(*resolver.0.borrow(), ["a"]);
    }
}
