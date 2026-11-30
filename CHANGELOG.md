# Changelog

## Unreleased

### Behavior changes

- The public `Expr` tree is gone, along with `UnaryOp` and `BinaryOp`. Parsing produces an opaque `types::expression::Expression`: a flat array of nodes, each with a byte span, sharing the source text it was parsed from. It is `Send + Sync`, and cloning it is a reference-count increment. `parse_expression` and `parse_expression_with` return one; `Expression::parse` and `Expression::parse_with` do the same.
- `Segment::Expression::expr` is an `Expression` whose `source()` is the whole template, so its spans are positions in the template. `Expression` equality compares what was parsed and the source text, so the same expression with different whitespace or comments is no longer equal. `Template` equality compares the source text alone, which decides the segments.
- Evaluating and dropping an expression no longer recurse, so they need a small, fixed amount of native stack however deeply it nests. Parsing still recurses and is still bounded by the nesting limit.
- Operands are evaluated left to right before their operation is applied; only `&&` and `||` skip their right side. This changes when some errors are reported, and which variables are looked up first:
  - `a[i]` evaluates `i` even when `a` cannot be indexed. It used to fail before evaluating `i`.
  - `f(x)` evaluates its arguments even when `f` is not callable. It used to fail before evaluating them.
  - A dictionary literal evaluates a key's value before checking that the key is a string. It used to check the key first.
- `Error` is a struct holding an `ErrorKind`, which callers match on with `err.kind()`, and, for errors from parsing or evaluation, a `Location` from `err.location()`. Build one from a kind with `ErrorKind::X(..).into()`.
  - Runtime errors are located at the subexpression that failed: the unresolved variable, the failing member, index or call (including errors returned by host objects and functions, replacing any location they carry), the operator token in an operator chain, the unary operation, or the dictionary key that is not a string. For an expression in a template, positions are in the whole template.
  - A `Location` has the byte offset and end, the 1-based line and column (in characters), and a snippet: the source line with a caret under the failing text, aligned by display width. `Display` shows the kind's message followed by the position and the snippet.
  - Parse errors have the same shape: `Error::ParseError { line, column, offset, message, rendered }` is now `ErrorKind::Parse(message)` with a location, and the snippet replaces pest's `rendered` diagram.
  - `Error::InterpolationFailed` is gone. A failure in a template is no longer wrapped; it is located at the failing subexpression, or for an error from an `evaluate_rendered` callback at the whole `${...}`.
  - `evaluate` and `evaluate_with` no longer wrap evaluation failures in `EvaluationFailed`, so the original kind can be matched.
  - `Error::EvaluationFailed(String)` is now `ErrorKind::Custom(String)`, for host code to report a failure in its own words. It displays as the message alone.

### Documentation

- The README is now a short overview with examples, which run as doctests. The language reference moved to the crate documentation.

### Added

- `Expression::evaluate` and `Expression::evaluate_with`, and `source`, `span` and `as_str` for the text an expression was parsed from.

### Dependencies

- Adds `unicode-width`, to align error snippets under wide characters.

## 0.6.0 Nesting limit, parser fixes

### Behavior changes

- Expressions may nest at most 64 levels deep (`parser::DEFAULT_MAX_DEPTH`); deeper input is a parse error. Nesting deep enough used to overflow the stack and abort the process: about 140 chained operators in a debug build on a 2 MiB thread, or 1,000 nested brackets on the main thread. A run of operators at one precedence, however long, counts as one level.
- `Expr::Binary` holds a whole run of operators at one precedence (`first`, then `rest` as operator and operand pairs) instead of a single operation, and `^` has its own `Expr::Power`. `BinaryOp::Pow` is gone. Long runs are parsed, evaluated, cloned, and dropped without recursing per operator.
- Inside `${...}`, a `}` in a comment closes the interpolation, so a comment there can no longer contain one (see Fixed).
- `a <= b` parses as `BinaryOp::Le` instead of being rewritten to `b >= a`, so operands are evaluated left to right again.

### Added

- `parser::ParseOptions`, with `parse_expression_with` and `Template::parse_with`, to change the nesting limit.
- A `stack-guard` feature, which turns on pest's native stack probing on targets where it is not automatic.

### Fixed

- `//` inside a string literal is no longer read as a comment.
- Inside `${...}`, a comment ends at the closing `}` as well as at a line break. It used to swallow the `}`, then fail to parse or silently drop template text up to a later `}`.
- The README's description of string escapes and integer literals matches the parser.

### Dependencies

- Requires pest 2.9.5 or later, for its native stack guard, and enables `pest_derive`'s `grammar-extras` feature.

## 0.5.0 Parsed templates, `$${` escape

### Behavior changes

- `$${` is an escape for a literal `${`. `"$${x}"` used to give `$` followed by the value of `x`; it now gives `${x}`.
- An evaluation failure inside `${...}` is now `Error::InterpolationFailed`, which locates the failing expression and wraps the original error, instead of `Error::EvaluationFailed`.

### Added

- `template::Template`: parse a string once with `Template::parse`, evaluate it later with `evaluate` / `evaluate_with`. `evaluate_interpolations` now uses it.
- `Template::evaluate_rendered`, which renders each value with a caller-supplied closure instead of `Display`. Its errors are reported as `InterpolationFailed` too.

## 0.4.1 Bug fixes

- Identifiers that begin with a boolean literal (`trueish`, `false_value`) parse as identifiers again; the literals now require a word boundary.
- Integer arithmetic is checked. `+`, `-`, `*`, unary `-` and `%` return the new `Error::IntegerOverflow` instead of panicking (debug) or silently wrapping (release). `i64::MIN % -1` panicked in every profile, since Rust checks remainder overflow regardless of `overflow-checks`.

## 0.4.0 Structured parse errors, custom coercion

## 0.3.0 Move from chumsky to pest for the parser

## 0.2.1 Add generic "Object" type

## 0.2.0 Major improvements to variable handling and language flexibility

## 0.1.1 Refactor errors to use an actual error type

## 0.1.0 Initial release
