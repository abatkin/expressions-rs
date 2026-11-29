use crate::types::error::{Error, Result};
use crate::types::expression::{BinaryOp, Expression, Node, NodeId, NodeKind, UnaryOp};
use crate::types::primitive::Primitive;
use pest::error::{Error as PestError, ErrorVariant, InputLocation, LineColLocation};
use pest::iterators::{Pair, Pairs};
use pest::{Parser, Position, Span};
use std::sync::Arc;

#[derive(pest_derive::Parser)]
#[grammar = "expr.pest"]
struct InnerParser;

/// Where the fragment being parsed sits inside the text the user actually wrote.
///
/// An interpolated expression is parsed from a slice starting mid-string, so pest
/// reports positions relative to that slice. Carrying the whole input alongside
/// the slice's byte offset lets errors be re-anchored onto what the user typed.
#[derive(Clone, Copy)]
struct Origin<'a> {
    input: &'a str,
    offset: usize,
}

impl<'a> Origin<'a> {
    /// The fragment begins at byte `offset` within `input`.
    fn fragment(input: &'a str, offset: usize) -> Self {
        Self { input, offset }
    }

    /// The fragment itself -- what gets handed to pest.
    fn text(&self) -> &'a str {
        &self.input[self.offset..]
    }

    /// Re-anchor a pest parse failure onto the whole input.
    fn convert(&self, err: PestError<Rule>) -> Error {
        match err.location {
            InputLocation::Pos(p) => self.build(err.variant, p, None),
            InputLocation::Span((s, e)) => self.build(err.variant, s, Some(e)),
        }
    }

    /// A parse failure we detect ourselves rather than one pest reports, covering
    /// the whole of `pair`.
    fn at_pair(&self, pair: &Pair<Rule>, message: String) -> Error {
        let span = pair.as_span();
        self.build(ErrorVariant::CustomError { message }, span.start(), Some(span.end()))
    }

    /// As [`Origin::at_pair`], for a single position within the fragment.
    fn at(&self, start: usize, message: String) -> Error {
        self.build(ErrorVariant::CustomError { message }, start, None)
    }

    /// Positions arrive relative to the fragment; shift them and rebuild the error
    /// through pest against the whole input. Shifting the reported line and column
    /// directly would not work -- the fragment's line 1 is not the input's line 1,
    /// and the source line pest renders in its caret diagram is the fragment's
    /// rather than the user's. Re-running pest's own machinery fixes all three at
    /// once, and keeps the diagram consistent with the numbers beside it.
    fn build(&self, variant: ErrorVariant<Rule>, start: usize, end: Option<usize>) -> Error {
        // A String, not the Rule: the grammar stays an implementation detail, so
        // renaming a rule is not a breaking change for callers.
        let message = variant.message().into_owned();
        let offset = self.offset + start;

        let rebased = match end {
            Some(end) => Span::new(self.input, offset, self.offset + end).map(|span| PestError::new_from_span(variant, span)),
            None => Position::new(self.input, offset).map(|pos| PestError::new_from_pos(variant, pos)),
        };

        match rebased {
            Some(err) => {
                let (line, column) = match err.line_col {
                    LineColLocation::Pos(pos) => pos,
                    LineColLocation::Span(start, _) => start,
                };
                Error::ParseError {
                    line,
                    column,
                    offset,
                    message,
                    rendered: err.to_string(),
                }
            }
            // Unreachable for offsets pest handed us, but guessing a position would
            // be worse than computing the one thing we can still be sure of.
            None => {
                let (line, column) = line_col(self.input, offset);
                Error::ParseError {
                    line,
                    column,
                    offset,
                    message: message.clone(),
                    rendered: message,
                }
            }
        }
    }
}

/// 1-based line and character column of `offset` within `text`.
///
/// Counts `\n` only, which matches both pest and the grammar's `NEWLINE`.
pub(crate) fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..offset];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (before.matches('\n').count() + 1, before[line_start..].chars().count() + 1)
}

/// How deeply an expression may nest, unless [`ParseOptions`] says otherwise.
pub const DEFAULT_MAX_DEPTH: usize = 64;

/// Limits applied while parsing an expression or a template.
///
/// ```
/// use simple_expressions::parser::{parse_expression_with, ParseOptions};
///
/// let shallow = ParseOptions::default().with_max_depth(3);
/// assert!(parse_expression_with("1 + 2", &shallow).is_ok());
/// assert!(parse_expression_with("(((1)))", &shallow).is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions {
    /// The deepest an expression may nest; [`DEFAULT_MAX_DEPTH`] unless changed.
    ///
    /// Literals and variables have depth one. A run of binary operators at
    /// one precedence level adds one to its deepest operand. For example,
    /// `a + b - c` has depth two and `a + b * c` has depth three.
    /// Each unary or postfix operation, list, dictionary, and pair of
    /// parentheses adds one level. Parsing fails with [`Error::ParseError`]
    /// at the first point past the limit.
    ///
    /// Parsing recurses once per level, so the limit keeps deep input from
    /// overflowing the stack. (Evaluating and dropping a parsed [`Expression`]
    /// do not recurse.) The default fits a 2 MiB thread in a debug build. Raise
    /// it only on threads with the stack to match.
    pub max_depth: usize,
}

impl ParseOptions {
    /// These options with [`ParseOptions::max_depth`] set to `max_depth`.
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { max_depth: DEFAULT_MAX_DEPTH }
    }
}

/// Parse `input` as a single expression. [`Expression::parse`] does the same.
pub fn parse_expression(input: &str) -> Result<Expression> {
    parse_expression_with(input, &ParseOptions::default())
}

/// As [`parse_expression`], with the given limits.
pub fn parse_expression_with(input: &str, options: &ParseOptions) -> Result<Expression> {
    parse_internal(&Arc::from(input), 0, Rule::program, options).map(|r| r.0)
}

/// Parses the expression starting at byte `offset` of `source`. Returns it with
/// how far past `offset` the parse consumed. Its spans are offsets into the
/// whole of `source`, which it shares.
pub(crate) fn parse_internal(source: &Arc<str>, offset: usize, rule: Rule, options: &ParseOptions) -> Result<(Expression, usize)> {
    let origin = Origin::fragment(source, offset);
    let mut pairs = InnerParser::parse(rule, origin.text()).map_err(|e| origin.convert(e))?;
    let pair = pairs.next().expect("program always produces one pair");

    debug_assert_eq!(pair.as_rule(), rule);
    let end_pos = pair.as_span().end_pos().pos();
    let expr_pair = pair.into_inner().next().expect("program contains expr");
    let mut builder = Builder {
        origin,
        max_depth: options.max_depth,
        nodes: Vec::new(),
    };
    let (root, _) = builder.expr(expr_pair, 0)?;
    debug_assert_eq!(root, builder.nodes.len() - 1, "the root is the last node");
    Ok((Expression::from_nodes(source.clone(), builder.nodes), end_pos))
}

fn precedence(rule: Rule) -> u8 {
    match rule {
        Rule::op_or => 1,
        Rule::op_and => 2,
        Rule::op_eq => 3,
        Rule::op_cmp => 4,
        Rule::op_add => 5,
        Rule::op_mul => 6,
        Rule::op_pow => 7,
        _ => unreachable!("expected a binary operator"),
    }
}

/// A node and its depth, counted as [`ParseOptions::max_depth`] counts it.
type Built = (NodeId, usize);

/// Turns pest's parse tree into an [`Expression`]'s nodes, enforcing the depth
/// limit. Each node is pushed after its children, so the last one is the root.
///
/// Each method takes `outer`, how many levels are known to enclose its pair, and
/// returns the depth of what it built. `outer` is a lower bound -- an operand
/// cannot know how many operators will end up above it -- so `outer + depth`
/// never overstates the true depth, which makes checking it at every node safe;
/// at the root `outer` is 0 and the check is exact. Checking on the way down as
/// well is what bounds this code's own recursion: a nested bracket is refused as
/// soon as it is entered, not after recursing to the bottom of it.
struct Builder<'a> {
    origin: Origin<'a>,
    max_depth: usize,
    nodes: Vec<Node>,
}

impl Builder<'_> {
    /// Fails, at `pair`, if something `depth` levels deep would exceed the limit.
    fn check(&self, depth: usize, pair: &Pair<Rule>) -> Result<()> {
        if depth > self.max_depth {
            let message = format!("expression is nested too deeply (the limit is {} levels)", self.max_depth);
            return Err(self.origin.at(pair.as_span().start(), message));
        }
        Ok(())
    }

    /// Adds a node covering bytes `start..end` of the fragment.
    fn push(&mut self, kind: NodeKind, start: usize, end: usize) -> NodeId {
        let offset = self.origin.offset;
        self.nodes.push(Node { kind, span: offset + start..offset + end });
        self.nodes.len() - 1
    }

    /// Adds a node covering the whole of `pair`.
    fn push_pair(&mut self, kind: NodeKind, pair: &Pair<Rule>) -> NodeId {
        let span = pair.as_span();
        self.push(kind, span.start(), span.end())
    }

    /// Where `id` starts and ends in the fragment.
    fn bounds(&self, id: NodeId) -> (usize, usize) {
        let span = &self.nodes[id].span;
        (span.start - self.origin.offset, span.end - self.origin.offset)
    }

    fn expr(&mut self, pair: Pair<Rule>, outer: usize) -> Result<Built> {
        if pair.as_rule() != Rule::expr {
            return Err(Error::InternalParserError(format!("expected expr, got: {:?}", pair)));
        }
        self.check(outer + 1, &pair)?;
        let mut pairs = pair.into_inner();
        // Built at `outer`, a lower bound: it may yet end up beneath an operator.
        let mut left = self.unary(pairs.next().expect("first operand"), outer)?;
        while let Some(op) = pairs.peek() {
            left = self.binary_group(left, &mut pairs, precedence(op.as_rule()), outer)?;
        }
        Ok(left)
    }

    /// Precedence climbing: consumes every operator at `level` that follows
    /// `first`, folding any tighter-binding run into its right operand. Recursion
    /// only climbs to tighter levels, so it is at most seven deep.
    fn binary_group(&mut self, (first, first_depth): Built, pairs: &mut Pairs<Rule>, level: u8, outer: usize) -> Result<Built> {
        let mut depth = first_depth + 1;
        // Refuse at the first operator, before building anything to its right.
        self.check(outer + depth, &pairs.peek().expect("an operator at `level`"))?;
        let mut rest = Vec::new();
        while let Some(op) = pairs.peek() {
            if precedence(op.as_rule()) != level {
                break;
            }
            pairs.next();
            let mut right = self.unary(pairs.next().expect("right operand"), outer + 1)?;
            while let Some(next) = pairs.peek() {
                let next_level = precedence(next.as_rule());
                if next_level <= level {
                    break;
                }
                right = self.binary_group(right, pairs, next_level, outer + 1)?;
            }
            depth = depth.max(right.1 + 1);
            self.check(outer + depth, &op)?;
            rest.push((op, right.0));
        }

        let start = self.bounds(first).0;
        let end = self.bounds(rest.last().expect("at least one operator").1).1;
        let kind = if level == precedence(Rule::op_pow) {
            NodeKind::Power(std::iter::once(first).chain(rest.into_iter().map(|(_, operand)| operand)).collect())
        } else {
            let rest = rest.into_iter().map(|(op, operand)| Ok((binary_op(&op)?, operand))).collect::<Result<_>>()?;
            NodeKind::Binary { first, rest }
        };
        Ok((self.push(kind, start, end), depth))
    }

    fn unary(&mut self, pair: Pair<Rule>, outer: usize) -> Result<Built> {
        if pair.as_rule() != Rule::unary {
            return self.postfix(pair, outer);
        }
        let at = pair.clone();
        // Each operator with where it starts.
        let mut ops: Vec<(UnaryOp, usize)> = Vec::new();
        let mut inner = pair.into_inner();
        // Collect zero or more unary_op then the postfix expression
        while let Some(next) = inner.peek() {
            if !matches!(next.as_rule(), Rule::unary_op) {
                break;
            }
            let op_pair = inner.next().unwrap();
            let start = op_pair.as_span().start();
            let op_inner = op_pair.into_inner().next().unwrap();
            let op = match op_inner.as_rule() {
                Rule::not_op => UnaryOp::Not,
                Rule::neg_op => UnaryOp::Neg,
                r => {
                    return Err(Error::InternalParserError(format!("unexpected unary op: {:?}", r)));
                }
            };
            ops.push((op, start));
        }
        let post = inner.next().expect("unary must end with postfix");
        // The operand is beneath every operator.
        let (mut operand, depth) = self.postfix(post, outer + ops.len())?;
        let depth = depth + ops.len();
        self.check(outer + depth, &at)?;
        // Ends where the operand does: the `unary` pair can run on over
        // trailing whitespace and comments.
        let end = self.bounds(operand).1;
        for (op, start) in ops.into_iter().rev() {
            operand = self.push(NodeKind::Unary { op, operand }, start, end);
        }
        Ok((operand, depth))
    }

    fn postfix(&mut self, pair: Pair<Rule>, outer: usize) -> Result<Built> {
        if pair.as_rule() != Rule::postfix {
            return self.primary(pair, outer);
        }
        let start = pair.as_span().start();
        let mut inner = pair.into_inner();
        let (mut expr, mut depth) = self.primary(inner.next().expect("postfix starts with primary"), outer)?;
        // Each operation wraps everything to its left, one level above the deeper
        // of that and its own arguments.
        for op in inner {
            let at = op.clone();
            let end = op.as_span().end();
            let kind = match op.as_rule() {
                Rule::call => {
                    let (args, args_depth) = self.exprs(op.into_inner(), outer + 1)?;
                    depth = depth.max(args_depth);
                    NodeKind::Call { callee: expr, args: args.into() }
                }
                Rule::index => {
                    let (index, index_depth) = self.expr(op.into_inner().next().expect("index inner expr"), outer + 1)?;
                    depth = depth.max(index_depth);
                    NodeKind::Index { object: expr, index }
                }
                Rule::property => {
                    let field = op.into_inner().next().expect("property ident").as_str().into();
                    NodeKind::Member { object: expr, field }
                }
                r => {
                    return Err(Error::InternalParserError(format!("unexpected postfix op: {:?}", r)));
                }
            };
            expr = self.push(kind, start, end);
            depth += 1;
            self.check(outer + depth, &at)?;
        }
        Ok((expr, depth))
    }

    fn primary(&mut self, pair: Pair<Rule>, outer: usize) -> Result<Built> {
        self.check(outer + 1, &pair)?;
        let origin = self.origin;
        match pair.as_rule() {
            Rule::primary => self.primary(pair.into_inner().next().unwrap(), outer),
            // Parentheses count as a level: pest recurses through them like any
            // other bracket, so a limit that skipped them would leave `((((…))))`
            // to pest's stack guard.
            Rule::parens => {
                let at = pair.clone();
                let (inner, depth) = self.expr(pair.into_inner().next().unwrap(), outer + 1)?;
                Ok((self.push_pair(NodeKind::Group(inner), &at), depth + 1))
            }
            Rule::ident => Ok((self.push_pair(NodeKind::Var(pair.as_str().into()), &pair), 1)),
            Rule::number => {
                let literal = parse_number(&pair, origin)?;
                Ok((self.push_pair(NodeKind::Literal(literal), &pair), 1))
            }
            Rule::boolean => {
                let val = matches!(pair.clone().into_inner().next().unwrap().as_rule(), Rule::true_kw);
                Ok((self.push_pair(NodeKind::Literal(Primitive::Bool(val)), &pair), 1))
            }
            Rule::string => {
                let s = unescape_string(&pair, origin)?;
                Ok((self.push_pair(NodeKind::Literal(Primitive::Str(s)), &pair), 1))
            }
            Rule::list => {
                let at = pair.clone();
                let (elems, depth) = self.exprs(pair.into_inner(), outer + 1)?;
                Ok((self.push_pair(NodeKind::List(elems.into()), &at), depth + 1))
            }
            Rule::dict => self.dict(pair, outer),
            r => Err(Error::InternalParserError(format!("unexpected primary op: {:?}", r))),
        }
    }

    fn dict(&mut self, pair: Pair<Rule>, outer: usize) -> Result<Built> {
        let at = pair.clone();
        let mut items = Vec::new();
        let mut depth = 0;
        for p in pair.into_inner().filter(|p| p.as_rule() == Rule::pair) {
            let mut it = p.into_inner();
            let (key, key_depth) = self.expr(it.next().expect("pair key"), outer + 1)?;
            let (value, value_depth) = self.expr(it.next().expect("pair value"), outer + 1)?;
            depth = depth.max(key_depth).max(value_depth);
            items.push((key, value));
        }
        Ok((self.push_pair(NodeKind::Dict(items.into()), &at), depth + 1))
    }

    /// Builds every `expr` among `pairs`, skipping punctuation, each `outer` levels
    /// deep. Returns them with the greatest of their depths (0 if there are none).
    fn exprs<'i>(&mut self, pairs: impl Iterator<Item = Pair<'i, Rule>>, outer: usize) -> Result<(Vec<NodeId>, usize)> {
        let mut exprs = Vec::new();
        let mut depth = 0;
        for p in pairs.filter(|p| p.as_rule() == Rule::expr) {
            let (expr, expr_depth) = self.expr(p, outer)?;
            depth = depth.max(expr_depth);
            exprs.push(expr);
        }
        Ok((exprs, depth))
    }
}

fn binary_op(op: &Pair<Rule>) -> Result<BinaryOp> {
    Ok(match op.as_rule() {
        Rule::op_or => BinaryOp::Or,
        Rule::op_and => BinaryOp::And,
        Rule::op_eq => {
            if op.as_str() == "==" {
                BinaryOp::Eq
            } else {
                BinaryOp::Ne
            }
        }
        Rule::op_cmp => match op.as_str() {
            "<=" => BinaryOp::Le,
            ">=" => BinaryOp::Ge,
            "<" => BinaryOp::Lt,
            _ => BinaryOp::Gt,
        },
        Rule::op_add => {
            if op.as_str() == "-" {
                BinaryOp::Sub
            } else {
                BinaryOp::Add
            }
        }
        Rule::op_mul => match op.as_str() {
            "*" => BinaryOp::Mul,
            "/" => BinaryOp::Div,
            _ => BinaryOp::Mod,
        },
        r => return Err(Error::InternalParserError(format!("unexpected infix op: {:?}", r))),
    })
}

fn parse_number(pair: &Pair<Rule>, origin: Origin) -> Result<Primitive> {
    let inner = pair.clone().into_inner().next().unwrap();
    match inner.as_rule() {
        Rule::int => {
            let s = inner.as_str();
            let v: i64 = s.parse().map_err(|_| origin.at_pair(&inner, format!("integer literal out of range for a 64-bit signed integer: {}", s)))?;
            Ok(Primitive::Int(v))
        }
        Rule::float => {
            let s = inner.as_str();
            let v: f64 = s.parse().map_err(|_| origin.at_pair(&inner, format!("invalid float literal: {}", s)))?;
            Ok(Primitive::Float(v))
        }
        r => Err(Error::InternalParserError(format!("unexpected number: {:?}", r))),
    }
}

fn unescape_string(pair: &Pair<Rule>, origin: Origin) -> Result<String> {
    // The grammar guarantees matching single-byte quotes around the contents.
    let src = pair.as_str();
    let escape_char = src.chars().next().unwrap();
    let inner = &src[1..src.len() - 1];
    // Offsets from `char_indices` are into `inner`, so shift past the open quote to
    // point at the backslash in the fragment.
    let inner_start = pair.as_span().start() + 1;

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, next)) if next == escape_char => out.push(escape_char),
                next => {
                    let message = match next {
                        Some((_, next)) => format!("unknown escape sequence: \\{}", next),
                        None => "string literal ends in a trailing backslash".to_string(),
                    };
                    return Err(origin.at(inner_start + i, message));
                }
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::expression::tests::structure;

    /// The structure of `input`, parsed as an expression.
    fn parsed(input: &str) -> String {
        structure(&parse_expression(input).unwrap_or_else(|e| panic!("{:?}: {}", input, e)))
    }

    #[test]
    fn test_interpolated_expr() {
        let input: Arc<str> = Arc::from("ab${123}x");
        let (expr, idx) = parse_internal(&input, 4, Rule::delimited_expr, &ParseOptions::default()).unwrap();
        assert_eq!(structure(&expr), "123");
        assert_eq!(idx, 4);
        // positions are in the whole input, which the expression shares
        assert_eq!(expr.source(), "ab${123}x");
        assert_eq!(expr.span(), 4..7);
        assert_eq!(expr.as_str(), "123");
    }

    /// `(line, column, offset, message)` of the parse error for `input`.
    fn parse_failure(input: &str) -> (usize, usize, usize, String) {
        match parse_expression(input).unwrap_err() {
            Error::ParseError { line, column, offset, message, .. } => (line, column, offset, message),
            other => panic!("expected a parse error, got: {:?}", other),
        }
    }

    #[test]
    fn parse_errors_carry_a_position() {
        let (line, column, offset, message) = parse_failure("1 + + ");
        assert_eq!((line, column, offset), (1, 5, 4));
        assert_eq!(message, "expected unary");
    }

    /// The type renders its own prefix; the payload must not repeat it.
    #[test]
    fn parse_error_message_is_not_doubly_prefixed() {
        let rendered = parse_expression("1 + + ").unwrap_err().to_string();
        assert_eq!(rendered.matches("parse error").count(), 1);
    }

    /// The caret diagram is the useful part of a pest error, so it survives.
    #[test]
    fn parse_errors_keep_the_caret_diagram() {
        let Error::ParseError { rendered, .. } = parse_expression("1 + + ").unwrap_err() else {
            panic!("expected a parse error");
        };
        assert!(rendered.contains("1 | 1 + + "), "{}", rendered);
        assert!(rendered.contains('^'), "{}", rendered);
    }

    #[test]
    fn positions_count_lines_and_are_columns_within_them() {
        let (line, column, offset, _) = parse_failure("1 +\n2 * * 3");
        assert_eq!((line, column, offset), (2, 5, 8));
    }

    /// The grammar's `NEWLINE` is deliberately narrower than pest's builtin: it
    /// omits the lone `\r`, which pest's position reporting does not count as a
    /// line break. Accepting one would put the reported line out of step with the
    /// line the parser is actually on.
    #[test]
    fn a_lone_carriage_return_is_not_whitespace() {
        let (line, column, offset, _) = parse_failure("1 +\r2");
        assert_eq!((line, column, offset), (1, 4, 3));

        // And so does not end a comment, which runs to the end of the input.
        assert!(parse_expression("1 + // c\r2").is_err());
        assert!(parse_expression("1 + // c\r\n2").is_ok());
        assert!(parse_expression("1 + // c\n2").is_ok());
    }

    /// Narrowing `NEWLINE` must not change what a string literal holds. A raw line
    /// break inside one is matched by `string_char` (`string` is atomic, so
    /// `WHITESPACE` never runs inside it), and `unescape_string` reads the raw span.
    #[test]
    fn raw_line_breaks_in_string_literals_are_preserved() {
        for (input, expected) in [("'a\rb'", "a\rb"), ("'a\nb'", "a\nb")] {
            assert_eq!(parsed(input), format!("{:?}", expected), "input: {:?}", input);
        }
    }

    /// Both accepted terminators have to count, and both have to leave the reported
    /// offset slicing the caller's own input.
    #[test]
    fn newline_style_does_not_move_reported_positions() {
        for input in ["'a'\n+ 'b' + 99999999999999999999", "'a'\r\n+ 'b' + 99999999999999999999"] {
            let (line, column, offset, _) = parse_failure(input);
            assert_eq!((line, column), (2, 9), "input: {:?}", input);
            assert_eq!(&input[offset..], "99999999999999999999", "input: {:?}", input);
        }
    }

    /// The diagram has to agree with the numbers reported beside it.
    #[test]
    fn rendered_diagram_splits_on_newlines() {
        let Error::ParseError { rendered, .. } = parse_expression("1 +\r\n2 * * 3").unwrap_err() else {
            panic!("expected a parse error");
        };
        assert!(rendered.contains("2 | 2 * * 3"), "{}", rendered);
    }

    /// A literal too large for an `i64` is a user error, not an internal one.
    #[test]
    fn integer_overflow_points_at_the_literal() {
        let (line, column, _, message) = parse_failure("1 + 99999999999999999999");
        assert_eq!((line, column), (1, 5));
        assert!(message.starts_with("integer literal out of range"), "{}", message);
    }

    /// `primary` tries `boolean` before `ident`, so the boolean literals need a
    /// trailing word boundary or every identifier starting with one of them is a
    /// parse error.
    #[test]
    fn identifiers_may_start_with_a_boolean_literal() {
        for name in ["trueish", "true_", "true1", "falsey", "false_value", "false2"] {
            let expr = parse_expression(name).unwrap_or_else(|e| panic!("{:?}: {}", name, e));
            assert!(matches!(&expr.node(expr.root()).kind, NodeKind::Var(v) if &**v == name), "input: {:?}", name);
        }

        // and the literals themselves still parse as literals
        let literal = |src: &str| {
            let expr = parse_expression(src).unwrap();
            matches!(expr.node(expr.root()).kind, NodeKind::Literal(Primitive::Bool(_)))
        };
        assert!(literal("true"));
        assert!(literal("false"));
        assert_eq!(parsed("(true)"), "group(true)");

        // a boundary that is not alphanumeric still ends the literal
        assert_eq!(parsed("true.length"), "true.length");
    }

    #[test]
    fn unknown_escape_points_at_the_backslash() {
        let (line, column, offset, message) = parse_failure(r"'a\tb'");
        assert_eq!((line, column, offset), (1, 3, 2));
        assert_eq!(message, r"unknown escape sequence: \t");
    }

    #[test]
    fn test_comments_in_string() {
        assert_eq!(parsed("'a // not a comment'"), r#""a // not a comment""#);
    }

    /// Outside an interpolation there is no "}" to stop at, so a comment still runs
    /// to the end of the line.
    #[test]
    fn top_level_comments_do_not_end_at_a_brace() {
        assert_eq!(parsed("1 // a } b"), "1");
        assert_eq!(parsed("{'a': 1 // }\n}"), parsed("{'a': 1}"));
    }

    /// Depth as `ParseOptions::max_depth` documents it: each input parses at
    /// exactly its own depth and fails one below.
    #[test]
    fn depth_counts_every_level() {
        for (input, depth) in [
            ("1", 1),
            ("x", 1),
            ("-1", 2),
            ("!!x", 3),
            ("(1)", 2),
            ("((1))", 3),
            ("a + b", 2),
            ("a + b + c", 2),
            ("1 + 2 * 3", 3),
            ("2 ^ 3 ^ 4", 2),
            ("x.a.b", 3),
            ("x[0]", 2),
            ("f(a)(b)", 3),
            ("f(a + b)", 3),
            ("-(x[0])", 4),
            ("[]", 1),
            ("[1, [2]]", 3),
            ("{}", 1),
            ("{'a': [1]}", 3),
            ("{[1]: 2}", 3),
        ] {
            let at = |max_depth| parse_expression_with(input, &ParseOptions::default().with_max_depth(max_depth));
            assert!(at(depth).is_ok(), "{:?} should fit in {}: {:?}", input, depth, at(depth));
            assert!(at(depth - 1).is_err(), "{:?} should not fit in {}", input, depth - 1);
        }
    }

    /// The error points into the part of the expression that goes past the limit:
    /// the operator or postfix operation for a chain of them, otherwise the deepest
    /// part.
    #[test]
    fn too_deep_points_into_the_part_past_the_limit() {
        let shallow = ParseOptions::default().with_max_depth(3);
        let failure = |input: &str| match parse_expression_with(input, &shallow).unwrap_err() {
            Error::ParseError { offset, message, .. } => (offset, message),
            other => panic!("expected a parse error, got: {:?}", other),
        };
        // ........................0123456789012
        assert_eq!(failure("1 + 2 * 3 ^ 4"), (10, "expression is nested too deeply (the limit is 3 levels)".to_string()));
        // ....................012345678
        assert_eq!(failure("[[1]] ^ 2").0, 6);
        assert_eq!(failure("[[[1]]]").0, 3);
        assert_eq!(failure("---1").0, 3);
        // ....................0123456
        assert_eq!(failure("x.a.b.c").0, 5);
        assert_eq!(failure("f(1)(2)(3)").0, 7);
    }

    /// `a <= b` must stay `a <= b`, not become `b >= a`: operands are evaluated
    /// left to right, so swapping them changes which side runs (and fails) first.
    #[test]
    fn less_or_equal_keeps_its_operand_order() {
        for src in ["a <= b", "a >= b", "a < b", "a > b"] {
            assert_eq!(parsed(src), format!("({})", src), "input: {:?}", src);
        }
    }

    /// A run of operators at one precedence is one node, however long.
    #[test]
    fn binary_operators_group_by_precedence() {
        let cases = [
            ("a + b", "(a + b)"),
            ("a - b + c", "(a - b + c)"),
            ("a * b + c", "((a * b) + c)"),
            ("a + b * c - d", "(a + (b * c) - d)"),
            ("a ^ b", "(a ^ b)"),
            ("a ^ b ^ c", "(a ^ b ^ c)"),
            ("a * b ^ c", "(a * (b ^ c))"),
            ("a || b && c", "(a || (b && c))"),
            ("-a.b(c)[d]", "(-a.b(c)[d])"),
            ("[1, 2.5, {'k': x}]", r#"[1, 2.5, {"k": x}]"#),
        ];
        for (src, expected) in cases {
            assert_eq!(parsed(src), expected, "input: {:?}", src);
        }
    }
}
