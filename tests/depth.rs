//! Parsing, evaluating and dropping an expression need only a small, fixed
//! amount of native stack, however deeply it nests. Each case runs all three on
//! a 64 KiB thread, which in a debug build is far less than a parser that
//! recursed per level would need even at the default limit. Deep input that is
//! malformed or over the limit must fail with a parse error, not overflow.
//!
//! The expressions evaluate to scalars: dropping deeply nested list and
//! dictionary *values* may still recurse, and is out of scope here.

use std::any::Any;
use std::rc::Rc;

use simple_expressions::evaluator::{VariableResolver, evaluate};
use simple_expressions::parser::{DEFAULT_MAX_DEPTH, ParseOptions, parse_expression, parse_expression_with};
use simple_expressions::template::Template;
use simple_expressions::types::coerce::Context;
use simple_expressions::types::error::{Error, ErrorKind, Result};
use simple_expressions::types::function;
use simple_expressions::types::object::Object;
use simple_expressions::types::value::Value;

/// Its member `n` is 1; every other member, index and call gives back another
/// of itself.
struct Echo;

impl Object for Echo {
    fn type_name(&self) -> &'static str {
        "echo"
    }
    fn get_member(&self, name: &str) -> Result<Value> {
        Ok(if name == "n" { Value::from(1i64) } else { Value::Object(Rc::new(Echo)) })
    }
    fn get_index(&self, _: i64) -> Result<Value> {
        Ok(Value::Object(Rc::new(Echo)))
    }
    fn call(&self, _: &[Value], _: &Context) -> Result<Value> {
        Ok(Value::Object(Rc::new(Echo)))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

struct Vars;
impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            "x" => Some(Value::from(1i64)),
            "o" => Some(Value::Object(Rc::new(Echo))),
            // the identity function
            "f" => Some(function::new(Rc::new(|args: &[Value], _: &Context| Ok(args[0].clone())))),
            _ => None,
        }
    }
}

const SMALL: usize = 64 * 1024;
const RAISED: usize = 100_000;

fn on_stack<T: Send + 'static>(bytes: usize, f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(bytes).spawn(f).unwrap().join().expect("the thread failed")
}

/// `core`, `core_depth` levels deep, in enough parentheses to be `depth` deep.
fn padded(core: String, core_depth: usize, depth: usize) -> String {
    let n = depth - core_depth;
    format!("{}{}{}", "(".repeat(n), core, ")".repeat(n))
}

/// Every construct that nests, as an expression exactly `depth` levels deep,
/// with what it evaluates to.
fn nested(depth: usize) -> Vec<(&'static str, String, String)> {
    let n = depth - 1;
    // shapes that add two levels at a time
    let pairs = n / 2;
    vec![
        ("parens", format!("{}1{}", "(".repeat(n), ")".repeat(n)), "1".into()),
        ("neg", format!("{}1", "-".repeat(n)), if n.is_multiple_of(2) { "1" } else { "-1" }.into()),
        ("not", format!("{}x", "!".repeat(n)), if n.is_multiple_of(2) { "true" } else { "false" }.into()),
        ("member", format!("o{}.n", ".m".repeat(n - 1)), "1".into()),
        ("index", format!("o{}.n", "[0]".repeat(n - 1)), "1".into()),
        ("call", format!("o{}.n", "()".repeat(n - 1)), "1".into()),
        ("call args", format!("{}1{}", "f(".repeat(n), ")".repeat(n)), "1".into()),
        // `[X][0]`: the list is indexed straight away, so no value nests
        ("list", padded(format!("{}1{}", "[".repeat(pairs), "][0]".repeat(pairs)), 1 + 2 * pairs, depth), "1".into()),
        ("dict", padded(format!("{}1{}", "{'a': ".repeat(pairs), "}['a']".repeat(pairs)), 1 + 2 * pairs, depth), "1".into()),
        // `(1 + X)`
        ("operators", padded(format!("{}1{}", "(1 + ".repeat(pairs), ")".repeat(pairs)), 1 + 2 * pairs, depth), (pairs + 1).to_string()),
    ]
}

/// How parsing and evaluating `src` ended, as an expression and inside a
/// template, each parsed with `options`, evaluated and dropped on a small stack.
fn end_to_end(src: String, options: ParseOptions) -> (std::result::Result<String, Failure>, std::result::Result<String, Failure>) {
    on_stack(SMALL, move || {
        let expression = parse_expression_with(&src, &options).and_then(|expr| {
            let value = expr.evaluate(&Vars).map(|v| v.to_string());
            drop(expr);
            value
        });
        let template = format!("line one\nline two ${{{}}} end", src);
        let template = Template::parse_with(&template, &options).and_then(|t| {
            let text = t.evaluate(&Vars);
            drop(t);
            text
        });
        (expression.map_err(Failure::from), template.map_err(Failure::from))
    })
}

/// What a test needs to know about an error: built on the small stack, checked
/// on the test's own.
#[derive(Debug)]
struct Failure {
    kind: ErrorKind,
    offset: usize,
    line: usize,
}

impl From<Error> for Failure {
    fn from(err: Error) -> Self {
        let location = err.location().expect("parse and evaluation errors are located");
        let (offset, line) = (location.offset, location.line);
        Failure { kind: err.into_kind(), offset, line }
    }
}

fn is_too_deep(failure: &Failure) -> bool {
    matches!(&failure.kind, ErrorKind::Parse(m) if m.contains("nested too deeply"))
}

/// Valid input exactly at the limit parses, evaluates and drops; one level
/// deeper is refused.
fn at_the_limit(max_depth: usize) {
    let options = ParseOptions::default().with_max_depth(max_depth);
    for (name, src, expected) in nested(max_depth) {
        let (expression, template) = end_to_end(src, options.clone());
        assert_eq!(expression.as_ref().ok(), Some(&expected), "{}: {:?}", name, expression);
        assert_eq!(template.ok(), Some(format!("line one\nline two {} end", expected)), "{}", name);
    }
    for (name, src, _) in nested(max_depth + 1) {
        let (expression, template) = end_to_end(src, options.clone());
        let expression = expression.unwrap_err();
        assert!(is_too_deep(&expression), "{}: {:?}", name, expression);
        // located in the template, on the line the interpolation is on
        let template = template.unwrap_err();
        assert!(is_too_deep(&template), "template {}: {:?}", name, template);
        assert_eq!(template.line, 2, "template {}", name);
        assert_eq!(template.offset, expression.offset + "line one\nline two ${".len(), "template {}", name);
    }
}

#[test]
fn the_default_limit_works_end_to_end_on_a_small_stack() {
    at_the_limit(DEFAULT_MAX_DEPTH);
}

#[test]
fn a_raised_limit_works_end_to_end_on_a_small_stack() {
    at_the_limit(RAISED);
}

/// Where the limit is first exceeded: for brackets and unary operators, at the
/// innermost operand; for postfix operations and operators, at the operation
/// that goes past it.
#[test]
fn the_error_points_at_the_first_level_past_the_limit() {
    let src = format!("{}1{}", "(".repeat(DEFAULT_MAX_DEPTH), ")".repeat(DEFAULT_MAX_DEPTH));
    assert_eq!(end_to_end(src, ParseOptions::default()).0.unwrap_err().offset, DEFAULT_MAX_DEPTH);
    let src = format!("o{}", ".m".repeat(DEFAULT_MAX_DEPTH));
    assert_eq!(end_to_end(src, ParseOptions::default()).0.unwrap_err().offset, 1 + 2 * (DEFAULT_MAX_DEPTH - 1));
}

/// Far past the limit, input is refused once it goes past, without reading
/// any deeper.
#[test]
fn far_past_the_limit_is_a_parse_error_on_a_small_stack() {
    for (max_depth, depth) in [(DEFAULT_MAX_DEPTH, 20_000), (RAISED, 3 * RAISED)] {
        let options = ParseOptions::default().with_max_depth(max_depth);
        for (name, src, _) in nested(depth) {
            let (expression, template) = end_to_end(src, options.clone());
            for failure in [expression.unwrap_err(), template.unwrap_err()] {
                assert!(is_too_deep(&failure), "{} past {}: {:?}", name, max_depth, failure);
            }
        }
    }
}

/// Deep input with a syntax error is a parse error -- or, where the parser
/// comes to the excess depth first, a depth error.
#[test]
fn malformed_deep_input_is_a_parse_error_on_a_small_stack() {
    for max_depth in [DEFAULT_MAX_DEPTH, RAISED] {
        let options = ParseOptions::default().with_max_depth(max_depth);
        for (name, src, _) in nested(max_depth) {
            let truncated = src[..src.len() - 1].to_string();
            let variants = [truncated, format!("{})", src), format!("{} +", src), format!("* {}", src), format!("({}", src)];
            for (i, malformed) in variants.into_iter().enumerate() {
                let (expression, template) = end_to_end(malformed, options.clone());
                for failure in [expression.unwrap_err(), template.unwrap_err()] {
                    assert!(matches!(failure.kind, ErrorKind::Parse(_)), "{} variant {} at {}: {:?}", name, i, max_depth, failure);
                }
            }
        }
    }
}

#[test]
fn the_limit_can_be_raised_and_lowered() {
    let deep = format!("{}1", "-".repeat(DEFAULT_MAX_DEPTH + 42));
    assert!(parse_expression(&deep).is_err());
    let raised = ParseOptions::default().with_max_depth(DEFAULT_MAX_DEPTH + 43);
    let value = on_stack(SMALL, move || parse_expression_with(&deep, &raised).unwrap().evaluate(&Vars).unwrap().to_string());
    assert_eq!(value, "1");

    let lowered = ParseOptions::default().with_max_depth(2);
    assert!(Template::parse_with("${1 + 2}", &lowered).is_ok());
    assert!(Template::parse_with("${1 + 2 * 3}", &lowered).is_err());
    // the limit applies to each expression on its own
    assert!(Template::parse_with("${1 + 2} ${1 + 2}", &lowered).is_ok());
}

#[test]
fn long_binary_chains_on_a_small_stack() {
    on_stack(SMALL, || {
        let source = format!("x{}", "+x".repeat(19_999));
        let template = Template::parse(&format!("${{{source}}}")).unwrap();
        assert_eq!(template.clone().evaluate(&Vars).unwrap(), "20000");

        let powers = format!("1{}", "^1".repeat(20_000));
        assert_eq!(evaluate(&powers, &Vars).unwrap().to_string(), "1");

        // alternating precedence opens and closes runs of operators
        let mixed = format!("x{}", "+x*x^x".repeat(10_000));
        assert_eq!(evaluate(&mixed, &Vars).unwrap().to_string(), "10001");
    });
}
