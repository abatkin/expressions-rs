//! Runtime errors are located at the subexpression that failed, in the text the
//! caller wrote.

use std::rc::Rc;

use simple_expressions::evaluator::{VariableResolver, evaluate_with};
use simple_expressions::template::Template;
use simple_expressions::types::coerce::{Context, STANDARD};
use simple_expressions::types::error::{Error, ErrorKind, Result};
use simple_expressions::types::value::Value;
use simple_expressions::types::{dict, function};

struct Vars;

impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            "user" => Some(dict::new([("name".to_string(), Value::from("ada"))].into_iter().collect())),
            "add" => Some(function::new(Rc::new(|args: &[Value], cx: &Context| -> Result<Value> {
                if args.len() != 2 {
                    return Err(ErrorKind::Custom("need 2 args".into()).into());
                }
                Ok(Value::from(cx.to_number(&args[0])?.as_f64() + cx.to_number(&args[1])?.as_f64()))
            }))),
            _ => None,
        }
    }
}

struct NoVars;

impl VariableResolver for NoVars {
    fn resolve(&self, _: &str) -> Option<Value> {
        None
    }
}

/// `(offset, line, column, snippet)` of `err`'s location.
fn location(err: &Error) -> (usize, usize, usize, &str) {
    let location = err.location().unwrap_or_else(|| panic!("no location: {:?}", err));
    (location.offset, location.line, location.column, location.snippet.as_str())
}

fn failure(template: &str) -> Error {
    Template::parse(template).unwrap().evaluate(&Vars).unwrap_err()
}

#[test]
fn unknown_variable() {
    let err = failure("header\né ${missing}");
    assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "missing"), "{:?}", err);
    // `é` is two bytes and one column
    assert_eq!(location(&err), (12, 2, 5, "2 | é ${missing}\n  |     ^^^^^^^"));
    assert_eq!(err.location().unwrap().span(), 12..19);
    assert_eq!(err.to_string(), "unable to resolve variable: \"missing\" at line 2, column 5\n2 | é ${missing}\n  |     ^^^^^^^");
}

#[test]
fn unknown_variable_in_a_standalone_expression() {
    let err = evaluate_with("missing", &NoVars, &STANDARD).unwrap_err();
    match err.kind() {
        ErrorKind::ResolveFailed(name) => assert_eq!(name, "missing"),
        other => panic!("expected an unresolved variable, got: {:?}", other),
    }
    assert_eq!(location(&err), (0, 1, 1, "1 | missing\n  | ^^^^^^^"));
}

#[test]
fn unknown_member() {
    let err = failure("first line\n  hi ${user.nope}!");
    assert!(matches!(err.kind(), ErrorKind::UnknownMember { type_name, member } if type_name == "dict" && member == "nope"), "{:?}", err);
    assert_eq!(location(&err), (18, 2, 8, "2 |   hi ${user.nope}!\n  |        ^^^^^^^^^"));
}

/// The caret lands on the `+` that was applied, not on the `+` in the comment
/// between its operands, nor on the next one.
#[test]
fn type_mismatch_in_the_middle_of_an_operator_chain() {
    let template = "total:\n  ${10 + 2 // plus + here\n  + 'x' + 1}";
    let err = failure(template);
    assert!(matches!(err.kind(), ErrorKind::TypeMismatch(m) if m == "'+' expects numbers or strings"), "{:?}", err);
    let (offset, line, column, snippet) = location(&err);
    assert_eq!((line, column, snippet), (3, 3, "3 |   + 'x' + 1}\n  |   ^"));
    assert_eq!(offset, template.find("\n  + ").unwrap() + 3);
    assert_eq!(&template[err.location().unwrap().span()], "+");
}

#[test]
fn error_from_a_host_function() {
    let err = failure("a\nb ${add(1)}");
    // the host's kind and message, unchanged
    assert_eq!(err.kind(), &ErrorKind::Custom("need 2 args".into()));
    assert_eq!(location(&err), (6, 2, 5, "2 | b ${add(1)}\n  |     ^^^^^^"));
    assert_eq!(err.to_string(), "need 2 args at line 2, column 5\n2 | b ${add(1)}\n  |     ^^^^^^");
}

#[test]
fn error_from_a_render_callback() {
    let template = Template::parse("x = ${1}\n  ys = ${[1, 2]}").unwrap();
    let err = template
        .evaluate_rendered(&Vars, &STANDARD, |value| match value {
            Value::Primitive(p) => Ok(p.to_string()),
            other => Err(ErrorKind::TypeMismatch(format!("cannot render a {}", other.type_name())).into()),
        })
        .unwrap_err();
    assert!(matches!(err.kind(), ErrorKind::TypeMismatch(m) if m == "cannot render a list"), "{:?}", err);
    // the whole interpolation
    assert_eq!(location(&err), (16, 2, 8, "2 |   ys = ${[1, 2]}\n  |        ^^^^^^^^^"));
}

/// A host function that propagates an error from evaluating some other
/// source: the error is relocated to the call, so its span slices this
/// template, and its kind is kept.
#[test]
fn error_located_elsewhere_is_relocated_to_the_call() {
    struct Nested;
    impl VariableResolver for Nested {
        fn resolve(&self, name: &str) -> Option<Value> {
            (name == "f").then(|| function::new(Rc::new(|_: &[Value], _: &Context| evaluate_with("1000000000 + missing", &NoVars, &STANDARD))))
        }
    }
    let template = Template::parse("${f()}").unwrap();
    let err = template.evaluate(&Nested).unwrap_err();
    // before relocating, the span was 13..20, past the end of this template
    assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "missing"), "{:?}", err);
    assert_eq!(&template.source()[err.location().unwrap().span()], "f()");
}
