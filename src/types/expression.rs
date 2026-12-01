//! The parsed form of an expression.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::evaluator::{Evaluator, VariableResolver};
use crate::parser::{self, ParseOptions};
use crate::types::coerce::Coercions;
use crate::types::error::{Error, Result};
use crate::types::primitive::Primitive;
use crate::types::reference::{self, Reference};
use crate::types::value::Value;

/// A parsed expression, ready to be evaluated any number of times.
///
/// Parse one with [`Expression::parse`]; a [`Template`](crate::template::Template)
/// holds one per `${...}`. An `Expression` keeps the text it was parsed from, and
/// is cheap to clone and safe to share between threads.
///
/// Parsing, evaluating and dropping one do not recurse, however deeply it nests,
/// so they need only a small, fixed amount of native stack. Nor do dropping,
/// comparing (`==`) and displaying (as in a template) built-in lists and
/// dictionaries, however deeply the values passed in nest: see [`Object`] for
/// where that stops. Resolvers, and host objects and functions it calls, need
/// whatever stack they use themselves.
///
/// [`Object`]: crate::types::object::Object
///
/// ```
/// use simple_expressions::evaluator::VariableResolver;
/// use simple_expressions::types::expression::Expression;
/// use simple_expressions::types::value::Value;
///
/// struct Vars;
/// impl VariableResolver for Vars {
///     fn resolve(&self, name: &str) -> Option<Value> {
///         (name == "x").then(|| Value::from(20i64))
///     }
/// }
///
/// // Syntax errors are reported here, before anything is resolved.
/// let expr = Expression::parse("x * 2 + 2").unwrap();
/// assert_eq!(expr.as_str(), "x * 2 + 2");
/// assert_eq!(expr.evaluate(&Vars).unwrap(), Value::from(42i64));
///
/// assert!(Expression::parse("x * ").is_err());
/// ```
#[derive(Clone, PartialEq)]
pub struct Expression {
    inner: Arc<Inner>,
}

#[derive(PartialEq)]
struct Inner {
    /// Everything the expression was parsed from: for one in a template, the
    /// whole template. Spans are byte offsets into it.
    source: Arc<str>,
    /// Children always come before their parents, so the root is last.
    nodes: Vec<Node>,
}

/// Index of a [`Node`] within its expression.
pub(crate) type NodeId = usize;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Node {
    pub(crate) kind: NodeKind,
    /// Byte range of the node's text in the expression's source.
    pub(crate) span: Range<usize>,
}

/// One operation. Children are referred to by index rather than owned, so
/// dropping, cloning or comparing an expression never recurses, however deep.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NodeKind {
    Literal(Primitive),
    Var(Box<str>),
    /// `( ... )`: evaluates to its contents. Kept as a node so the parenthesized
    /// text has a span of its own.
    Group(NodeId),
    List(Box<[NodeId]>),
    /// Key and value of each entry.
    Dict(Box<[(NodeId, NodeId)]>),
    Member {
        object: NodeId,
        field: Box<str>,
    },
    Index {
        object: NodeId,
        index: NodeId,
    },
    Call {
        callee: NodeId,
        args: Box<[NodeId]>,
    },
    Unary {
        op: UnaryOp,
        operand: NodeId,
    },
    /// Operators of one precedence, applied left to right: `a - b + c` is
    /// `first: a, rest: [(Sub, b), (Add, c)]`, each operator with the span of
    /// its token, so a failure can point at the operator that failed.
    Binary {
        first: NodeId,
        rest: Box<[(BinaryOp, Range<usize>, NodeId)]>,
    },
    /// A run of `^`, at least one, evaluated left to right and combined right
    /// to left. Each operand after the first comes with the span of the `^`
    /// before it.
    Power {
        first: NodeId,
        rest: Box<[(Range<usize>, NodeId)]>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl Expression {
    /// Parse `input` as a single expression, with the default [`ParseOptions`].
    pub fn parse(input: &str) -> Result<Expression> {
        parser::parse_expression(input)
    }

    /// As [`Expression::parse`], with the given limits.
    pub fn parse_with(input: &str, options: &ParseOptions) -> Result<Expression> {
        parser::parse_expression_with(input, options)
    }

    /// Evaluate with the standard coercion policy.
    pub fn evaluate<R: VariableResolver>(&self, resolver: &R) -> Result<Value> {
        Evaluator::new(resolver).evaluate(self)
    }

    /// Evaluate with an explicit coercion policy.
    pub fn evaluate_with<R: VariableResolver>(&self, resolver: &R, coercions: &dyn Coercions) -> Result<Value> {
        Evaluator::new_with_coercions(resolver, coercions).evaluate(self)
    }

    /// The text the expression was parsed from. For an expression in a
    /// [`Template`](crate::template::Template) this is the whole template, so
    /// positions in it are positions in the template.
    pub fn source(&self) -> &str {
        &self.inner.source
    }

    /// Byte range of the expression within [`Expression::source`], without
    /// surrounding whitespace, comments or `${ }`.
    pub fn span(&self) -> Range<usize> {
        self.node(self.root()).span.clone()
    }

    /// The expression's own text: [`Expression::source`] sliced to
    /// [`Expression::span`].
    pub fn as_str(&self) -> &str {
        &self.inner.source[self.span()]
    }

    /// Every variable the expression reads, without evaluating it: one
    /// [`Reference`] per occurrence, so `x + x` gives two, in order of where
    /// each variable's name starts in the source.
    ///
    /// The answer is syntactic: it includes variables in an operand that `&&`
    /// or `||` would skip. See the [`reference`](mod@reference) module for
    /// what each reference reports and what it means.
    ///
    /// ```
    /// use simple_expressions::types::expression::Expression;
    /// use simple_expressions::types::reference::{Accessor, PathEnd};
    ///
    /// let expr = Expression::parse("(env).HOME + f(x).y").unwrap();
    /// let refs: Vec<_> = expr.references().collect();
    /// assert_eq!(refs.iter().map(|r| r.root()).collect::<Vec<_>>(), ["env", "f", "x"]);
    /// assert_eq!(refs[0].path(), [Accessor::Member("HOME")]);
    /// assert_eq!(&expr.source()[refs[0].span()], "(env).HOME");
    /// assert_eq!(refs[1].ended_by(), PathEnd::Call);
    /// ```
    pub fn references(&self) -> impl Iterator<Item = Reference<'_>> {
        reference::references(self).into_iter()
    }

    /// The byte range of every call in the expression, from the start of the
    /// callee through the closing parenthesis, in [`Expression::source`].
    ///
    /// Calls come in order of where they start; of calls that start at the same
    /// place, the inner one comes first. Like [`Expression::references`], the
    /// answer is syntactic, and it includes every call, not only those applied
    /// to a variable's literal path.
    ///
    /// The calls are found and sorted before the first is returned: even
    /// `calls().next()` scans the whole expression, collects the span of every
    /// call and sorts them. It builds no references, though, so checking for
    /// calls with `calls().next().is_none()` costs less than
    /// [`Expression::references`].
    ///
    /// ```
    /// use simple_expressions::types::expression::Expression;
    ///
    /// let expr = Expression::parse("g(f(x)(y))").unwrap();
    /// let calls: Vec<_> = expr.calls().map(|span| &expr.source()[span]).collect();
    /// assert_eq!(calls, ["g(f(x)(y))", "f(x)", "f(x)(y)"]);
    /// assert!(Expression::parse("a.b[0] + 1").unwrap().calls().next().is_none());
    /// ```
    pub fn calls(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        reference::calls(self).into_iter()
    }

    /// Children must precede their parents, and the root must be last.
    pub(crate) fn from_nodes(source: Arc<str>, nodes: Vec<Node>) -> Expression {
        debug_assert!(!nodes.is_empty(), "an expression has at least one node");
        Expression { inner: Arc::new(Inner { source, nodes }) }
    }

    pub(crate) fn root(&self) -> NodeId {
        self.inner.nodes.len() - 1
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        &self.inner.nodes[id]
    }

    /// Locates an error at bytes `span` of the source, for `map_err`.
    pub(crate) fn locate<'a>(&'a self, span: &'a Range<usize>) -> impl FnOnce(Error) -> Error + 'a {
        move |error| error.located(self.source(), span.clone())
    }
}

/// Shows the expression's text rather than its nodes.
impl fmt::Debug for Expression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Expression").field(&self.as_str()).finish()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fully parenthesized rendering of the structure, for tests to compare.
    /// Recursive, so only for shallow expressions.
    pub(crate) fn structure(expr: &Expression) -> String {
        fn go(expr: &Expression, id: NodeId) -> String {
            let list = |ids: &[NodeId]| ids.iter().map(|&i| go(expr, i)).collect::<Vec<_>>().join(", ");
            match &expr.node(id).kind {
                NodeKind::Literal(Primitive::Int(i)) => i.to_string(),
                NodeKind::Literal(Primitive::Float(f)) => format!("{:?}", f),
                NodeKind::Literal(Primitive::Str(s)) => format!("{:?}", s),
                NodeKind::Literal(Primitive::Bool(b)) => b.to_string(),
                NodeKind::Var(name) => name.to_string(),
                NodeKind::Group(inner) => format!("group({})", go(expr, *inner)),
                NodeKind::List(items) => format!("[{}]", list(items)),
                NodeKind::Dict(pairs) => {
                    let pairs = pairs.iter().map(|&(k, v)| format!("{}: {}", go(expr, k), go(expr, v))).collect::<Vec<_>>();
                    format!("{{{}}}", pairs.join(", "))
                }
                NodeKind::Member { object, field } => format!("{}.{}", go(expr, *object), field),
                NodeKind::Index { object, index } => format!("{}[{}]", go(expr, *object), go(expr, *index)),
                NodeKind::Call { callee, args } => format!("{}({})", go(expr, *callee), list(args)),
                NodeKind::Unary { op, operand } => format!("({}{})", if *op == UnaryOp::Not { "!" } else { "-" }, go(expr, *operand)),
                NodeKind::Binary { first, rest } => {
                    let mut out = format!("({}", go(expr, *first));
                    for (op, _, operand) in rest.iter() {
                        out.push_str(&format!(" {} {}", symbol(*op), go(expr, *operand)));
                    }
                    out + ")"
                }
                NodeKind::Power { first, rest } => {
                    let mut out = format!("({}", go(expr, *first));
                    for (_, operand) in rest.iter() {
                        out.push_str(&format!(" ^ {}", go(expr, *operand)));
                    }
                    out + ")"
                }
            }
        }
        go(expr, expr.root())
    }

    fn symbol(op: BinaryOp) -> &'static str {
        use BinaryOp::*;
        match op {
            Or => "||",
            And => "&&",
            Eq => "==",
            Ne => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Mod => "%",
        }
    }

    #[test]
    fn expressions_are_send_sync_and_cheap_to_clone() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Expression>();

        let expr = Expression::parse("1 + 2").unwrap();
        let copy = expr.clone();
        assert!(Arc::ptr_eq(&expr.inner, &copy.inner));
        assert_eq!(copy, expr);
    }

    #[test]
    fn debug_shows_the_text() {
        assert_eq!(format!("{:?}", Expression::parse("  a + b // c").unwrap()), r#"Expression("a + b")"#);
    }

    /// Every node's span, rendered as the text it covers, children first.
    fn spans(src: &str) -> Vec<&str> {
        let expr = Expression::parse(src).unwrap();
        (0..=expr.root()).map(|id| &src[expr.node(id).span.clone()]).collect()
    }

    #[test]
    fn every_node_has_a_span() {
        assert_eq!(spans(" 1 "), ["1"]);
        assert_eq!(spans("a + b * c"), ["a", "b", "c", "b * c", "a + b * c"]);
        assert_eq!(spans("2 ^ 3 ^ x"), ["2", "3", "x", "2 ^ 3 ^ x"]);
        assert_eq!(spans("--x"), ["x", "-x", "--x"]);
        assert_eq!(spans("( a )"), ["a", "( a )"]);
        assert_eq!(spans("f(a)[b].c"), ["f", "a", "f(a)", "b", "f(a)[b]", "f(a)[b].c"]);
        assert_eq!(spans("[1, 'x']"), ["1", "'x'", "[1, 'x']"]);
        assert_eq!(spans("{'k': v}"), ["'k'", "v", "{'k': v}"]);
        assert_eq!(spans("!(a || b)"), ["a", "b", "a || b", "(a || b)", "!(a || b)"]);
    }

    /// The text of each operator token in the root's run of operators.
    fn operators(src: &str) -> Vec<(usize, &str)> {
        let expr = Expression::parse(src).unwrap();
        let spans: Vec<Range<usize>> = match &expr.node(expr.root()).kind {
            NodeKind::Binary { rest, .. } => rest.iter().map(|(_, span, _)| span.clone()).collect(),
            NodeKind::Power { rest, .. } => rest.iter().map(|(span, _)| span.clone()).collect(),
            other => panic!("not an operator chain: {:?}", other),
        };
        spans.into_iter().map(|span| (span.start, &src[span])).collect()
    }

    /// Operator tokens keep their spans, wherever whitespace and comments put
    /// them, including comments that contain the same operator.
    #[test]
    fn operators_have_spans() {
        assert_eq!(operators("a + b - c"), [(2, "+"), (6, "-")]);
        assert_eq!(operators("a<=b"), [(1, "<=")]);
        assert_eq!(operators("a || b || c"), [(2, "||"), (7, "||")]);
        assert_eq!(operators("a // + \n + b"), [(9, "+")]);
        assert_eq!(operators("a // ^\n ^ b ^ c"), [(8, "^"), (12, "^")]);
    }

    /// Trailing whitespace and comments belong to no node, after a unary
    /// operator as anywhere else.
    #[test]
    fn spans_stop_at_the_last_token() {
        assert_eq!(Expression::parse("- x // note").unwrap().as_str(), "- x");
        assert_eq!(Expression::parse("!x\n").unwrap().as_str(), "!x");
        assert_eq!(spans("1 + -2  "), ["1", "2", "-2", "1 + -2"]);
        assert_eq!(spans("--x // c"), ["x", "-x", "--x"]);
        assert_eq!(spans("-a.b  + c"), ["a", "a.b", "-a.b", "c", "-a.b  + c"]);

        // and in a template, where the source goes on after the expression
        let t = crate::template::Template::parse("a ${ -x // note\n } b ${!y }").unwrap();
        let texts: Vec<_> = t
            .segments()
            .iter()
            .filter_map(|s| match s {
                crate::template::Segment::Expression { expr, .. } => Some(expr.as_str()),
                crate::template::Segment::Literal(_) => None,
            })
            .collect();
        assert_eq!(texts, ["-x", "!y"]);
    }
}
