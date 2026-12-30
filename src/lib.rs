//! A small expression language with variables, function calls, simple types and
//! common operators, plus templates with `${...}` interpolation.
//!
//! Supply variables with an [`evaluator::VariableResolver`], parse with
//! [`Expression::parse`](types::expression::Expression::parse) or
//! [`Template::parse`](template::Template::parse), and evaluate as often as you
//! like. Errors are [`types::error::Error`]s, located in the source text.
//! To check what an expression reads before evaluating it, ask it for its
//! [`references`](types::expression::Expression::references) and
//! [`calls`](types::expression::Expression::calls); see [`types::reference`].
//!
//! # Language
//!
//! **Literals.** Integers are 64-bit and signed (`42`); a sign is a unary operator,
//! so `-5` is `-` applied to `5`. Floats need digits after the point or an
//! exponent (`1.5`, `.5`, `1e10`). Strings use `'` or `"`; the only escapes are
//! `\n`, `\\`, the string's own quote and `\uXXXX`, and raw line breaks are kept.
//! `\uXXXX` is the character with that code, written as exactly four hexadecimal
//! digits in either case (`\u000D` is a carriage return); a surrogate, `\uD800` to
//! `\uDFFF`, is an error. Booleans are `true` and `false`.
//!
//! **Collections.** Lists `[1, "a", x]` and dictionaries `{"a": 1, k: v}`. A key
//! may be any expression that evaluates to a string; a duplicate key replaces the
//! earlier one.
//!
//! **Variables and postfix operations.** Identifiers start with a letter or `_`.
//! Member access `.name`, indexing `[i]` and calls `(a, b)` chain left to right:
//! `a.b(1)[0].c`. Lists take integer indices, negative ones counting from the end;
//! dictionaries take string keys. Members reach the built-ins below, not
//! dictionary entries: use `d["key"]` for those.
//!
//! **Operators**, loosest first: `||`; `&&`; `==` `!=`; `<` `<=` `>` `>=`; `+` `-`;
//! `*` `/` `%`; `^` (right-associative); unary `!` and `-`. Parentheses group.
//! - `+` adds numbers or concatenates two strings. Comparisons take two numbers or
//!   two strings. `==` and `!=` never coerce: `1 == 1.0` is false.
//! - Arithmetic on integers stays integral, except `/` and `^`, which give floats.
//!   Integer overflow and division by zero are errors.
//! - Operands are evaluated left to right, then the operation is applied. Only
//!   `&&` and `||` skip their right side.
//!
//! **Truthiness**, for `!`, `&&` and `||`, under the default
//! [`StandardCoercions`](types::coerce::StandardCoercions): numbers are true unless
//! zero, the strings `"true"` and `"false"` are what they say, and lists and
//! dictionaries are true unless empty. Anything else is an error. Pass another
//! [`Coercions`](types::coerce::Coercions) policy to change this.
//!
//! **Comments** run from `//` to the end of the line, or inside `${...}` to the
//! `}` that closes it, whichever comes first.
//!
//! **Templates.** Each `${expr}` is replaced by the value of `expr`; `$${` is a
//! literal `${`, and any other `$` is literal text. To read a single `${...}`
//! embedded in a format of your own, use [`parser::parse_interpolation_at`].
//! Use [`template::BlockTemplate`] to opt into conditional blocks, loops
//! and comments. In directives, `//` stops at the line ending or `%}`.
//!
//! **Nesting** is limited to [`parser::DEFAULT_MAX_DEPTH`] levels, changeable with
//! [`parser::ParseOptions`].
//!
//! # Built-in members
//!
//! | Type   | Members |
//! |--------|---------|
//! | string | `length`, `toUpper()`, `toLower()`, `trim()`, `contains(s)`, `substring(start[, end])` |
//! | list   | `length`, `contains(v)`, `get(index, default)`, `join(sep)` |
//! | dict   | `length`, `keys()`, `values()`, `contains(key)`, `get(key, default)` |
//!
//! `substring` and list `get` accept negative indices, counting from the end.

pub mod evaluator;
pub mod parser;
pub mod template;
pub mod types;

/// The README's examples, run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
