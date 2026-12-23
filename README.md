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

## Command line

The [se-render](se-render/README.md) workspace member renders block templates
from stdin or a file. Install it from this checkout with
`cargo install --path se-render`, or run it directly with Cargo.

```sh
printf '%s\n' 'Hello ${name}!' | cargo run -q -p se-render -- --var name=Ada
# Hello Ada!
```

Use `--expr` for typed values, `--var-file` for data and `--expr-file` for
computed values. The CLI supports JSON, YAML, TOML and Java properties files.
Its dependencies are separate from the library.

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

## Block templates

Use `template::BlockTemplate` for text with conditionals and loops. Existing
`Template` and `Segment` callers keep their original behavior, including literal
`{% ... %}` and `{# ... #}` text. Run `cargo run --example block_template` to
see how to inspect a template before rendering and reuse a typed list.

```text
{% if work %}
profile = work
{% elif personal %}
profile = personal
{% else %}
profile = default
{% endif %}
{% for i, model in models %}
${i} = ${model}
{% endfor %}
```

All branches are parsed. Predicates run in order up to the first match, and
only the chosen body runs. Standard coercions treat zero as false and other
numbers as true. Only the strings `"true"` and `"false"` work as predicates.
Use `name != ""` to test for a nonempty string. Define flags in the host,
since reading an undefined variable fails. `evaluate_with` applies your own
coercions to both expressions and predicates.

Each loop evaluates its source once before binding any names. Lists yield
items in order with `for item in items`, or a zero-based index and item with
`for i, item in items`. Dictionaries require two names for key and value in
sorted key order, even when empty. Use `dict.keys()` or `dict.values()` for a
single name. Strings and host objects cannot be iterated. Names must be
distinct identifiers other than `true` and `false`. They shadow outer bindings
only inside the loop. There is no implicit `loop` variable.

Blocks can nest or appear inline. A single directive or comment surrounded
only by spaces and tabs on its line removes that whole line, including its
LF or CRLF. For multiline tags this applies from the opening line through
the closing line. Everything else preserves whitespace, including lines with
multiple tags, interpolation-only lines and a missing final newline.

- `{# ... #}` skips through the first `#}`, even across lines.
- `$${`, `{%%` and `{##` emit literal `${`, `{%` and `{#`. The leftmost opener
  wins and an escape consumes the entire opener.
- Expressions use the usual grammar. In directives, `//` ends at a newline
  or `%}`. A quoted `"%}"` does not close the directive.

`references()` lists free reads and `calls()` lists call sites across all
branches in source order. Byte spans refer to the original template.
Errors inside a loop identify the source location without an item number.

`ParseOptions::with_max_block_depth` sets a separate limit of 256 by default.
Each `if` and `for` counts once. Use `BlockTemplate::with_limits` with
`EvalLimits::default().with_max_iterations(1000).with_max_output_bytes(65536)`
to bound a render. Both budgets default to unlimited and span all nested
loops. Even an empty body costs one iteration per item. Literal and
interpolated bytes count before appending. Each interpolation is rendered
in full first, so the byte budget does not bound temporary allocations.

The host handles file I/O and any application-specific escaping through
`evaluate_rendered`. Rendered values are never parsed again as template text.
Use `Evaluator::evaluate` for standalone typed expressions.
