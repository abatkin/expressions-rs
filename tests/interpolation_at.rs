//! `parse_interpolation_at` reads exactly one `${...}` out of a larger source,
//! by the same rules as a template.

use std::ops::Range;
use std::sync::Arc;

use simple_expressions::evaluator::VariableResolver;
use simple_expressions::parser::{ParseOptions, parse_interpolation_at};
use simple_expressions::template::{BlockTemplate, Segment, Template};
use simple_expressions::types::error::{Error, ErrorKind, Result};
use simple_expressions::types::expression::Expression;
use simple_expressions::types::value::Value;

fn parse_at(source: &str, start: usize) -> Result<(Expression, usize)> {
    parse_interpolation_at(&Arc::from(source), start, &ParseOptions::default())
}

/// The message and span of `err`, which must be a located parse error.
fn failure(err: &Error) -> (&str, Range<usize>) {
    let ErrorKind::Parse(message) = err.kind() else { panic!("expected a parse error, got: {err:?}") };
    (message, err.location().expect("located").span())
}

#[test]
fn returns_the_expression_and_the_offset_past_the_brace() {
    let source = "é ${x}tail";
    let (expr, end) = parse_at(source, 3).unwrap();
    assert_eq!(end, 7);
    assert_eq!(expr.span(), 5..6);
    assert_eq!(expr.as_str(), "x");
    assert_eq!(&source[end..], "tail");
}

#[test]
fn whitespace_and_comments_are_in_the_range_but_not_the_span() {
    let source = "${ // note\n x\t}tail";
    let (expr, end) = parse_at(source, 0).unwrap();
    assert_eq!(expr.as_str(), "x");
    assert_eq!(&source[end..], "tail");
}

#[test]
fn a_brace_ends_a_comment_but_not_a_string() {
    for source in ["${x // note}tail", "${'//}'}tail", r#"${"\"}"}tail"#, "${{'}': [1, {'a': '}'}]}}tail"] {
        let (_, end) = parse_at(source, 0).unwrap();
        assert_eq!(&source[end..], "tail", "source: {source:?}");
    }
}

/// A Unicode escape in a string is a character of the string, so an escaped `}`
/// does not close the interpolation.
#[test]
fn a_unicode_escape_in_a_string_is_not_a_brace() {
    struct Empty;
    impl VariableResolver for Empty {
        fn resolve(&self, _: &str) -> Option<Value> {
            None
        }
    }
    let source = r"${'\u007D'}tail";
    let (expr, end) = parse_at(source, 0).unwrap();
    assert_eq!(&source[end..], "tail");
    assert_eq!(expr.evaluate(&Empty).unwrap(), Value::from("}"));

    assert_eq!(Template::parse(source).unwrap().evaluate(&Empty).unwrap(), "}tail");
    assert_eq!(Template::parse(r"a${'\u000D'}b").unwrap().evaluate(&Empty).unwrap(), "a\rb");
    let block = r#"{% if "\u0025}" == '%}' %}${'\u007D\u000d'}{% endif %}tail"#;
    assert_eq!(BlockTemplate::parse(block).unwrap().evaluate(&Empty).unwrap(), "}\rtail");

    // a malformed one is located at its backslash, in the whole source
    for source in [r"ab ${'\u00D'}", r"ab ${'\uD800'}"] {
        let err = parse_at(source, 3).unwrap_err();
        assert_eq!(failure(&err).1, 6..6, "source: {source:?}");
        assert_eq!(Template::parse(source).unwrap_err(), err);
        assert_eq!(BlockTemplate::parse(source).unwrap_err(), err);
    }
}

/// Text after the `}` is not even split into tokens.
#[test]
fn what_follows_is_left_alone() {
    let source = "${x}${unfinished";
    let (_, end) = parse_at(source, 0).unwrap();
    assert_eq!(&source[end..], "${unfinished");
    assert_eq!(failure(&parse_at(source, end).unwrap_err()), ("unclosed interpolation, expected '}'", 4..6));

    for tail in ["'", "@", "//", "}", ".5", "(", "\r"] {
        assert_eq!(parse_at(&format!("${{x}}{tail}"), 0).unwrap().1, 4, "tail: {tail:?}");
    }
}

#[test]
fn the_source_is_shared() {
    let source: Arc<str> = "${a} ${b}".into();
    for start in [0, 5] {
        let (expr, _) = parse_interpolation_at(&source, start, &ParseOptions::default()).unwrap();
        assert!(std::ptr::eq(expr.source(), &*source));
    }
}

/// Every interpolation of a valid template parses to the same expression and
/// range on its own.
#[test]
fn agrees_with_templates() {
    let more = ["a ${{'k': [1, {'z': '}'}]}['k'][1]} b ${'\\'}'} c", "é\r\n${f(\n  [1, 2,], // note\n  \"}\\\"\"\n)}${x}\nend", "$${a} $$${b} ${c} $"];
    let mut compared = 0;
    for source in include_str!("interpolator_cases.txt").lines().chain(more) {
        let Ok(template) = Template::parse(source) else { continue };
        for segment in template.segments() {
            if let Segment::Expression { expr, span } = segment {
                assert_eq!(parse_at(source, span.start).unwrap(), (expr.clone(), span.end), "source: {source:?}");
                compared += 1;
            }
        }
    }
    assert!(compared > 20, "only {compared}");
}

/// Wherever the end of the source cuts an interpolation off, it is the opener
/// that is reported, here and by both kinds of template.
#[test]
fn unclosed_interpolations_are_located_at_the_opener() {
    for body in ["", "x", "x ", "x // note", "1 +", "-", "x.", "f(", "f(1", "x[1", "[", "[1,", "(1", "{", "{'a'", "{'a':", "{'a': 1", "{'a': 1}", "x\n  + y\n"] {
        let source = format!("é\n  ${{{body}");
        let err = parse_at(&source, 5).unwrap_err();
        assert_eq!(failure(&err), ("unclosed interpolation, expected '}'", 5..7), "source: {source:?}");
        assert_eq!(Template::parse(&source).unwrap_err(), err, "source: {source:?}");
        assert_eq!(BlockTemplate::parse(&source).unwrap_err(), err, "source: {source:?}");
    }

    let err = parse_at("a\ndest=~/${data.paths[\"notes\"]\n\n", 9).unwrap_err();
    assert_eq!(
        err.to_string(),
        "parse error: unclosed interpolation, expected '}' at line 2, column 8\n\
         2 | dest=~/${data.paths[\"notes\"]\n  \
           |        ^^"
    );
}

/// Errors in the expression itself stay where they are, whether or not the
/// interpolation is closed.
#[test]
fn other_errors_are_located_where_they_occur() {
    let prefix = "é\n é ";
    for (body, message, at) in [
        ("${}", "expected an expression, found '}'", 2..3),
        ("${ // note\n}", "expected an expression, found '}'", 11..12),
        ("${1 + * 2}", "expected an expression, found '*'", 6..7),
        ("${1 + * 2", "expected an expression, found '*'", 6..7),
        ("${x y}", "expected an operator or '}', found 'y'", 4..5),
        ("${x\ny}", "expected an operator or '}', found 'y'", 4..5),
        ("${(1}", "expected an operator or ')', found '}'", 4..5),
        ("${x @", "unexpected character '@'", 4..5),
        ("${'abc", "unterminated string literal", 2..3),
    ] {
        let source = format!("{prefix}{body}");
        let start = prefix.len();
        let err = parse_at(&source, start).unwrap_err();
        assert_eq!(failure(&err), (message, start + at.start..start + at.end), "source: {source:?}");
        assert_eq!(Template::parse(&source).unwrap_err(), err, "source: {source:?}");
        assert_eq!(BlockTemplate::parse(&source).unwrap_err(), err, "source: {source:?}");
    }

    // the column counts characters, the offset bytes
    let err = parse_at("é\n é ${1 + * 2}", 7).unwrap_err();
    let location = err.location().unwrap();
    assert_eq!((location.offset, location.line, location.column), (13, 2, 10));
    assert_eq!(location.snippet, "2 |  é ${1 + * 2}\n  |          ^");
}

#[test]
fn invalid_starts_are_located_errors() {
    let source = "é ${x}";
    for (start, at) in [(0, 0), (1, 0), (2, 2), (4, 4), (5, 5), (7, 7), (8, 7), (usize::MAX, 7)] {
        let err = parse_at(source, start).unwrap_err();
        assert_eq!(failure(&err), (format!("expected '${{' at byte {start}").as_str(), at..at));
    }
    assert_eq!(failure(&parse_at("", 0).unwrap_err()).1, 0..0);
    assert_eq!(failure(&parse_at("$", 0).unwrap_err()).1, 0..0);
}

/// `$${` is the host's to recognize.
#[test]
fn escapes_are_left_to_the_host() {
    assert!(parse_at("$${x}", 0).is_err());
    assert_eq!(parse_at("$${x}", 1).unwrap().1, 5);
}

#[test]
fn the_depth_limit_applies() {
    let source: Arc<str> = "a ${((x))} b".into();
    let at = |depth| parse_interpolation_at(&source, 2, &ParseOptions::default().with_max_depth(depth));
    assert_eq!(at(3).unwrap().1, 10);
    let err = at(2).unwrap_err();
    assert_eq!(failure(&err), ("expression is nested too deeply (the limit is 2 levels)", 6..6));
    assert_eq!(Template::parse_with(&source, &ParseOptions::default().with_max_depth(2)).unwrap_err(), err);
}
