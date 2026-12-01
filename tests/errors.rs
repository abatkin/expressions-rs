//! Runtime errors are located at the subexpression that failed, in the text the
//! caller wrote.

use std::rc::Rc;

use simple_expressions::evaluator::{VariableResolver, evaluate_with};
use simple_expressions::parser::parse_expression;
use simple_expressions::template::Template;
use simple_expressions::types::coerce::{Context, STANDARD};
use simple_expressions::types::error::{Error, ErrorKind, Result};
use simple_expressions::types::value::Value;
use simple_expressions::types::{dict, function, list};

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
/// source: the error is located again at the call, so its span slices this
/// template, and its kind is kept. The host's error is its cause.
#[test]
fn error_located_elsewhere_is_located_at_the_call_with_it_as_the_cause() {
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
    let cause = err.cause().expect("the host's error");
    assert_eq!(cause.kind(), err.kind());
    assert_eq!(cause.location().unwrap().span(), 13..20);
    assert_eq!(cause.location().unwrap().snippet, "1 | 1000000000 + missing\n  |              ^^^^^^^");
}

/// Every error in `err`'s chain, outermost first, found the way error
/// reporters find them: through `source()`.
fn chain(err: &Error) -> Vec<&Error> {
    let mut errors = vec![err];
    let mut next = std::error::Error::source(err);
    while let Some(source) = next {
        let source = source.downcast_ref::<Error>().expect("only our errors in the chain");
        errors.push(source);
        next = std::error::Error::source(source);
    }
    errors
}

/// The chain as a reporter like `anyhow` prints it: each error's message.
fn report(err: &Error) -> String {
    chain(err).iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\ncaused by: ")
}

/// A host error with no location of its own is located at the call, with no
/// cause, so a reporter shows it once.
#[test]
fn fresh_host_error_has_no_cause() {
    let err = evaluate_with("1 + add(1)", &Vars, &STANDARD).unwrap_err();
    assert_eq!(err.kind(), &ErrorKind::Custom("need 2 args".into()));
    assert_eq!(location(&err), (4, 1, 5, "1 | 1 + add(1)\n  |     ^^^^^^"));
    assert!(std::error::Error::source(&err).is_none());
    assert_eq!(err.cause(), None);
    let report = report(&err);
    assert_eq!(report.matches("need 2 args").count(), 1, "{}", report);
    assert_eq!(report, "need 2 args at line 1, column 5\n1 | 1 + add(1)\n  |     ^^^^^^");
}

/// A render callback evaluates `load()`, and `load` returns the error from
/// parsing a third source. Each of the three keeps its own location.
#[test]
fn render_callback_evaluating_a_host_function_that_fails_to_parse() {
    struct Loader;
    impl VariableResolver for Loader {
        fn resolve(&self, name: &str) -> Option<Value> {
            (name == "load").then(|| function::new(Rc::new(|_: &[Value], _: &Context| parse_expression("[1,\n 2 + * 3]").map(|_| Value::from(0)))))
        }
    }
    let template = Template::parse("first\nv = ${1 + 1}").unwrap();
    let err = template.evaluate_rendered(&NoVars, &STANDARD, |_| evaluate_with("load()", &Loader, &STANDARD).map(|v| v.to_string())).unwrap_err();

    let errors = chain(&err);
    assert_eq!(errors.len(), 3, "{}", report(&err));
    // the interpolation in the template
    assert_eq!(location(errors[0]), (10, 2, 5, "2 | v = ${1 + 1}\n  |     ^^^^^^^^"));
    // the call, in the callback's expression
    assert_eq!(location(errors[1]), (0, 1, 1, "1 | load()\n  | ^^^^^^"));
    // the parse failure, in the text `load` parsed
    assert_eq!(location(errors[2]), (9, 2, 6, "2 |  2 + * 3]\n  |      ^"));
    // every error keeps the parse error's kind and payload
    let ErrorKind::Parse(message) = errors[2].kind() else { panic!("expected a parse error, got {:?}", errors[2]) };
    for error in &errors {
        assert_eq!(error.kind(), &ErrorKind::Parse(message.clone()));
    }
    assert_eq!(errors[2].cause(), None);
}

/// The example from the docs: an object's member is defined by an expression
/// of its own, evaluated when the member is read.
#[test]
fn object_member_defined_by_a_failing_expression() {
    use simple_expressions::types::object::Object;
    use std::any::Any;

    struct Config;
    impl Object for Config {
        fn get_member(&self, name: &str) -> Result<Value> {
            match name {
                "url" => evaluate_with("\"https://\" + host + \":\" + port", &Hosts, &STANDARD),
                _ => Err(ErrorKind::UnknownMember {
                    type_name: "config".into(),
                    member: name.into(),
                }
                .into()),
            }
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }
    struct Hosts;
    impl VariableResolver for Hosts {
        fn resolve(&self, name: &str) -> Option<Value> {
            match name {
                "host" => Some(Value::from("example.com")),
                "port" => Some(list::new(vec![Value::from(80)])),
                _ => None,
            }
        }
    }
    struct Caller;
    impl VariableResolver for Caller {
        fn resolve(&self, name: &str) -> Option<Value> {
            match name {
                "config" => Some(Value::Object(Rc::new(Config))),
                "fetch" => Some(function::new(Rc::new(|args: &[Value], _: &Context| Ok(args[0].clone())))),
                _ => None,
            }
        }
    }

    let err = evaluate_with("fetch(config.url)", &Caller, &STANDARD).unwrap_err();
    assert!(matches!(err.kind(), ErrorKind::TypeMismatch(m) if m == "'+' expects numbers or strings"), "{:?}", err);
    assert_eq!(
        report(&err),
        "type mismatch: '+' expects numbers or strings at line 1, column 7\n\
         1 | fetch(config.url)\n  \
           |       ^^^^^^^^^^\n\
         caused by: type mismatch: '+' expects numbers or strings at line 1, column 25\n\
         1 | \"https://\" + host + \":\" + port\n  \
           |                         ^"
    );
}
