# Simple Expressions

A small expression language for Rust programs: variables, function calls, simple types and common operators, plus templates with `${...}` interpolation.

## Features

- Numbers, strings, booleans, lists and dictionaries, with arithmetic, comparison and logical operators
- Member access, indexing and calls on host-provided variables, objects and functions
- Templates: `"Hello ${name}!"`
- Parse once, evaluate many times; parsed expressions are `Send + Sync` and cheap to clone
- Errors point at the failing part of the source, with line, column and a caret snippet
- Find the variables and calls an expression uses without evaluating it (`references()`, `calls()`), to validate it up front or evaluate values in dependency order
- Pluggable coercion rules (truthiness, what counts as a number)
- Parsing, evaluation and disposal that don't recurse, so deeply nested input needs no extra native stack; nesting depth is bounded by a configurable limit
- Built-in lists and dictionaries drop, compare and display without recursing, however deeply the values a host builds from them nest

The language reference and full API are in the [crate documentation](https://docs.rs/simple-expressions).

## Usage

Implement `VariableResolver` to supply variables, then parse and evaluate:

```rust
use simple_expressions::evaluator::VariableResolver;
use simple_expressions::template::Template;
use simple_expressions::types::expression::Expression;
use simple_expressions::types::value::Value;

struct Vars;
impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            "price" => Some(Value::from(40i64)),
            "name" => Some(Value::from("Ada")),
            _ => None,
        }
    }
}

let total = Expression::parse("price + 2").unwrap();
assert_eq!(total.evaluate(&Vars).unwrap(), Value::from(42i64));

let line = Template::parse("${name.toUpper()} owes ${price * 1.5}").unwrap();
assert_eq!(line.evaluate(&Vars).unwrap(), "ADA owes 60");
```

For one-off use, `evaluator::evaluate` and `evaluator::evaluate_interpolations` parse and evaluate in one call.

### Functions and errors

Functions are values your resolver returns. Errors carry a kind to match on and the location of the failing subexpression:

```rust
use std::rc::Rc;
use simple_expressions::evaluator::VariableResolver;
use simple_expressions::template::Template;
use simple_expressions::types::coerce::Context;
use simple_expressions::types::error::ErrorKind;
use simple_expressions::types::function;
use simple_expressions::types::value::Value;

struct Vars;
impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        (name == "max").then(|| {
            function::new(Rc::new(|args: &[Value], cx: &Context| {
                let [a, b] = args else {
                    return Err(ErrorKind::Custom("max takes 2 arguments".into()).into());
                };
                Ok(Value::from(cx.to_number(a)?.as_f64().max(cx.to_number(b)?.as_f64())))
            }))
        })
    }
}

let template = Template::parse("Larger: ${max(3, 7)}").unwrap();
assert_eq!(template.evaluate(&Vars).unwrap(), "Larger: 7");

let err = Template::parse("Total:\n  ${max(1) + missing}").unwrap().evaluate(&Vars).unwrap_err();
assert_eq!(err.kind(), &ErrorKind::Custom("max takes 2 arguments".into()));
assert_eq!(
    err.to_string(),
    "max takes 2 arguments at line 2, column 5\n2 |   ${max(1) + missing}\n  |     ^^^^^^"
);
```

## Language at a glance

```text
1 + 2 * 3            // 7; also - / % and ^ (power)
"a" + "b"            // "ab"
x > 2 && !done       // comparison and logic
[1, 2, 3][-1]        // 3
{"a": 1}["a"]        // 1
user.name.length     // members, indexing and calls chain
items.join(", ")     // built-in members on strings, lists and dicts
```
