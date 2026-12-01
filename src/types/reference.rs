//! The variables and calls an expression contains, found without evaluating it.
//!
//! [`Expression::references`] and [`Template::references`] list every variable
//! an expression reads, with the literal path of members, keys and indices
//! applied to it. [`Expression::calls`] and [`Template::calls`] list every call
//! site. Hosts use these before evaluation, to refuse expressions that read
//! anything outside an allowed set, or to evaluate named values in dependency
//! order.
//!
//! # What the answer means
//!
//! - **It is syntactic.** Every reference written in the text is listed,
//!   including ones in an operand that `&&` or `||` would skip at runtime. That
//!   is what makes it safe for validation and ordering.
//! - **Ordering by references can refuse what evaluation would accept.** If `a`
//!   is `false && b` and `b` reads `a`, the references form a cycle, although
//!   evaluating `a` never reads `b`. A host that requires an acyclic graph
//!   refuses this, as a deliberate policy.
//! - **Accessors are syntax; the host decides what they mean.** On a plain
//!   dictionary, `.name` reaches only built-ins (`length`, `keys`, `values`, …),
//!   not entries, so `vars.length` reports the path `["length"]`, and that is a
//!   built-in. Paths like `env.HOME` and `vars['x'].y` name data only when the
//!   root, or what it returns, is a host [`Object`] that gives members that
//!   meaning.
//! - **Validation is bounded by the resolver.** References cover what an
//!   expression asks the resolver for. They don't cover what a host object
//!   returned from the resolver might do once it is called or accessed.
//!
//! # Literal paths
//!
//! A reference's [`path`](Reference::path) is the run of literal accessors
//! applied directly to its root: members (`.HOME`), string keys (`['x']`) and
//! integer indices (`[0]`, `[-1]`). Parentheses are transparent, along the path
//! and inside an index: `(env).HOME` and `vars[('x')]` read as if they weren't
//! there. An index is literal when, without its parentheses, it is a string
//! literal, an integer literal, or a single `-` directly over an integer
//! literal. Anything else, including `vars[--1]`, `vars[1.5]` and `vars[true]`,
//! ends the path with [`PathEnd::ComputedIndex`]. A call applied to the path
//! ends it with [`PathEnd::Call`]. Whatever follows the end, such as `.y` in
//! `f(x).y`, is not reported.
//!
//! Expressions inside an index, call arguments and dictionary keys are
//! references in their own right: `vars[k]` reports `vars` and `k`, `f(x)`
//! reports `f` and `x`, and `{k: 1}` reports `k`.
//!
//! ```
//! use simple_expressions::types::expression::Expression;
//! use simple_expressions::types::reference::{Accessor, PathEnd};
//!
//! let expr = Expression::parse("env.HOME + vars['x'][k] + env.get('USER', '')").unwrap();
//! let refs: Vec<_> = expr.references().collect();
//!
//! let summary: Vec<_> = refs.iter().map(|r| (r.root(), r.path(), r.ended_by())).collect();
//! assert_eq!(
//!     summary,
//!     [
//!         ("env", &[Accessor::Member("HOME")][..], PathEnd::End),
//!         ("vars", &[Accessor::Key("x")][..], PathEnd::ComputedIndex),
//!         ("k", &[][..], PathEnd::End),
//!         ("env", &[Accessor::Member("get")][..], PathEnd::Call),
//!     ]
//! );
//! assert_eq!(&expr.source()[refs[1].span()], "vars['x']");
//! assert_eq!(&expr.source()[refs[1].root_span()], "vars");
//!
//! // a host that allows reading only `env` points at everything else
//! let refused: Vec<_> = refs.iter().filter(|r| r.root() != "env").map(|r| &expr.source()[r.span()]).collect();
//! assert_eq!(refused, ["vars['x']", "k"]);
//!
//! // and one that refuses calls needs only `calls()`
//! assert_eq!(expr.calls().map(|span| &expr.source()[span]).collect::<Vec<_>>(), ["env.get('USER', '')"]);
//! ```
//!
//! [`Expression::references`]: crate::types::expression::Expression::references
//! [`Expression::calls`]: crate::types::expression::Expression::calls
//! [`Template::references`]: crate::template::Template::references
//! [`Template::calls`]: crate::template::Template::calls
//! [`Object`]: crate::types::object::Object

use std::ops::Range;

use crate::types::expression::{Expression, NodeId, NodeKind, UnaryOp};
use crate::types::primitive::Primitive;

/// One occurrence of a variable in an expression, with the literal path applied
/// to it. See the [module documentation](self) for what is reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference<'a> {
    root: &'a str,
    path: Vec<Accessor<'a>>,
    ended_by: PathEnd,
    root_span: Range<usize>,
    span: Range<usize>,
}

impl<'a> Reference<'a> {
    /// The variable's name: `env` in `env.HOME`, or `f` in `f(x)`.
    pub fn root(&self) -> &'a str {
        self.root
    }

    /// The literal accessors applied directly to the root, in order.
    pub fn path(&self) -> &[Accessor<'a>] {
        &self.path
    }

    /// What ended the literal path.
    pub fn ended_by(&self) -> PathEnd {
        self.ended_by
    }

    /// Byte range of the root name alone, in the expression's
    /// [`source`](Expression::source): for an expression in a template,
    /// positions in the whole template.
    pub fn root_span(&self) -> Range<usize> {
        self.root_span.clone()
    }

    /// Byte range of the root through its last literal accessor, `env.HOME`,
    /// in the same coordinates as [`Reference::root_span`]. It never covers a
    /// call's arguments or a computed index. It starts where the outermost
    /// accessor starts, so for `(env).HOME` it starts at `(`. With an empty
    /// [`path`](Reference::path), as for `env`, `(env)` or `(env)[k]`, it is
    /// the same as [`Reference::root_span`].
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
}

/// A literal accessor in a [`Reference`]'s path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Accessor<'a> {
    /// `.name`
    Member(&'a str),
    /// `['key']`, a string literal index.
    Key(&'a str),
    /// `[0]` or `[-1]`, an integer literal index, perhaps negated.
    Index(i64),
}

/// What ended a [`Reference`]'s literal path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PathEnd {
    /// Nothing more was applied: `env.HOME + 1`.
    End,
    /// An index that isn't a literal string or integer: `vars[k]`.
    ComputedIndex,
    /// The path was called: `f(x)`, or `env.get('HOME', '')`.
    Call,
}

/// Every reference in `expr`, in source order.
pub(crate) fn references(expr: &Expression) -> Vec<Reference<'_>> {
    let count = expr.root() + 1;

    // Each node's parent. Children precede parents, so one pass fills it in.
    let mut parents: Vec<Option<NodeId>> = vec![None; count];
    for id in 0..count {
        for_each_child(&expr.node(id).kind, |child| parents[child] = Some(id));
    }

    let mut refs = Vec::new();
    for id in 0..count {
        let node = expr.node(id);
        let NodeKind::Var(name) = &node.kind else { continue };

        let mut path = Vec::new();
        let mut span = node.span.clone();
        let mut ended_by = PathEnd::End;
        // Climb while the node we are at is the object of its parent. Each
        // node is the object of at most one parent, so every node is climbed
        // through at most once in total.
        let mut current = id;
        while let Some(parent) = parents[current] {
            let parent_node = expr.node(parent);
            match &parent_node.kind {
                NodeKind::Group(_) => {}
                NodeKind::Member { object, field } if *object == current => {
                    path.push(Accessor::Member(field));
                    span = parent_node.span.clone();
                }
                NodeKind::Index { object, index } if *object == current => match literal_index(expr, *index) {
                    Some(accessor) => {
                        path.push(accessor);
                        span = parent_node.span.clone();
                    }
                    None => {
                        ended_by = PathEnd::ComputedIndex;
                        break;
                    }
                },
                NodeKind::Call { callee, .. } if *callee == current => {
                    ended_by = PathEnd::Call;
                    break;
                }
                _ => break,
            }
            current = parent;
        }

        refs.push(Reference {
            root: name,
            path,
            ended_by,
            root_span: node.span.clone(),
            span,
        });
    }

    // Variables are pushed as the parser reaches them, so this is already in
    // order; sorting keeps it so whatever the parser does.
    refs.sort_by_key(|r| r.root_span.start);
    refs
}

/// The span of every call in `expr`, in source order, inner first among calls
/// that start at the same place.
pub(crate) fn calls(expr: &Expression) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = (0..=expr.root()).map(|id| expr.node(id)).filter(|node| matches!(node.kind, NodeKind::Call { .. })).map(|node| node.span.clone()).collect();
    // A call that starts where another does is inside it, so it ends no later.
    spans.sort_by_key(|span| (span.start, span.end));
    spans
}

/// The accessor `index` is, if it is literal.
fn literal_index(expr: &Expression, index: NodeId) -> Option<Accessor<'_>> {
    match &expr.node(ungroup(expr, index)).kind {
        NodeKind::Literal(Primitive::Str(key)) => Some(Accessor::Key(key)),
        NodeKind::Literal(Primitive::Int(i)) => Some(Accessor::Index(*i)),
        NodeKind::Unary { op: UnaryOp::Neg, operand } => match &expr.node(ungroup(expr, *operand)).kind {
            NodeKind::Literal(Primitive::Int(i)) => i.checked_neg().map(Accessor::Index),
            _ => None,
        },
        _ => None,
    }
}

/// `id` without any parentheses around it.
fn ungroup(expr: &Expression, mut id: NodeId) -> NodeId {
    while let NodeKind::Group(inner) = &expr.node(id).kind {
        id = *inner;
    }
    id
}

fn for_each_child(kind: &NodeKind, mut f: impl FnMut(NodeId)) {
    match kind {
        NodeKind::Literal(_) | NodeKind::Var(_) => {}
        NodeKind::Group(inner) => f(*inner),
        NodeKind::List(items) => items.iter().copied().for_each(f),
        NodeKind::Dict(pairs) => {
            for &(key, value) in pairs.iter() {
                f(key);
                f(value);
            }
        }
        NodeKind::Member { object, .. } => f(*object),
        NodeKind::Index { object, index } => {
            f(*object);
            f(*index);
        }
        NodeKind::Call { callee, args } => {
            f(*callee);
            args.iter().copied().for_each(f);
        }
        NodeKind::Unary { operand, .. } => f(*operand),
        NodeKind::Binary { first, rest } => {
            f(*first);
            rest.iter().for_each(|(_, _, operand)| f(*operand));
        }
        NodeKind::Power { first, rest } => {
            f(*first);
            rest.iter().for_each(|(_, operand)| f(*operand));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::template::Template;
    use Accessor::{Index, Key, Member};
    use PathEnd::{Call, ComputedIndex, End};

    /// Root, path and end of each reference.
    fn paths(src: &str) -> Vec<(String, Vec<String>, PathEnd)> {
        let expr = Expression::parse(src).unwrap();
        expr.references()
            .map(|r| {
                let path = r
                    .path()
                    .iter()
                    .map(|a| match a {
                        Member(m) => format!(".{}", m),
                        Key(k) => format!("[{:?}]", k),
                        Index(i) => format!("[{}]", i),
                    })
                    .collect();
                (r.root().to_string(), path, r.ended_by())
            })
            .collect()
    }

    fn p(root: &str, path: &[&str], end: PathEnd) -> (String, Vec<String>, PathEnd) {
        (root.to_string(), path.iter().map(|s| s.to_string()).collect(), end)
    }

    /// The text of each reference's `span()`.
    fn spans(src: &str) -> Vec<&str> {
        let expr = Expression::parse(src).unwrap();
        expr.references().map(|r| &src[r.span()]).collect()
    }

    fn calls_in(src: &str) -> Vec<&str> {
        let expr = Expression::parse(src).unwrap();
        expr.calls().map(|span| &src[span]).collect()
    }

    #[test]
    fn plain_variables() {
        let expr = Expression::parse("env").unwrap();
        let r = expr.references().collect::<Vec<_>>();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].root(), r[0].path(), r[0].ended_by(), r[0].root_span(), r[0].span()), ("env", &[][..], End, 0..3, 0..3));
        assert_eq!(paths("1 + 'a'"), []);
        assert_eq!(paths("x + x"), [p("x", &[], End), p("x", &[], End)]);
        assert_eq!(spans("a + b * c"), ["a", "b", "c"]);
    }

    #[test]
    fn literal_paths() {
        let expr = Expression::parse("env.HOME + 1").unwrap();
        let r = expr.references().next().unwrap();
        assert_eq!((r.root(), r.path(), r.ended_by(), r.root_span(), r.span()), ("env", &[Member("HOME")][..], End, 0..3, 0..8));
        let expr = Expression::parse("v['k'][-2]").unwrap();
        assert_eq!(expr.references().next().unwrap().path(), [Key("k"), Index(-2)]);
        assert_eq!(paths("vars['x'].y[0][-1]"), [p("vars", &["[\"x\"]", ".y", "[0]", "[-1]"], End)]);
        assert_eq!(spans("vars['x'].y[0][-1] + 1"), ["vars['x'].y[0][-1]"]);
        assert_eq!(paths("vars.length"), [p("vars", &[".length"], End)]);
    }

    #[test]
    fn computed_indexes() {
        assert_eq!(paths("vars[k]"), [p("vars", &[], ComputedIndex), p("k", &[], End)]);
        assert_eq!(spans("vars[k]"), ["vars", "k"]);
        assert_eq!(paths("vars.x[k]"), [p("vars", &[".x"], ComputedIndex), p("k", &[], End)]);
        assert_eq!(spans("vars.x[k].y"), ["vars.x", "k"]);
        assert_eq!(paths("vars[a.b]"), [p("vars", &[], ComputedIndex), p("a", &[".b"], End)]);
        for src in ["vars[1.5]", "vars[true]", "vars[--1]", "vars[1 + 1]", "vars[!1]", "vars[[0]]", "vars[-1.5]", "vars[-'x']"] {
            assert_eq!(paths(src), [p("vars", &[], ComputedIndex)], "{}", src);
        }
    }

    #[test]
    fn calls_end_the_path() {
        assert_eq!(paths("f(x)"), [p("f", &[], Call), p("x", &[], End)]);
        assert_eq!(spans("f(x)"), ["f", "x"]);
        assert_eq!(paths("env.get('HOME', '')"), [p("env", &[".get"], Call)]);
        assert_eq!(spans("env.get('HOME', '')"), ["env.get"]);
        assert_eq!(paths("f(x).y"), [p("f", &[], Call), p("x", &[], End)]);
        assert_eq!(paths("a.b()"), [p("a", &[".b"], Call)]);
        // a call not applied directly to a literal path is not seen
        assert_eq!(paths("env[k]()"), [p("env", &[], ComputedIndex), p("k", &[], End)]);
        assert_eq!(paths("[env.get][0]('HOME', '')"), [p("env", &[".get"], End)]);
        assert_eq!(paths("(f(x))(y)"), [p("f", &[], Call), p("x", &[], End), p("y", &[], End)]);
    }

    #[test]
    fn groups_are_transparent() {
        assert_eq!(paths("(env).HOME"), [p("env", &[".HOME"], End)]);
        assert_eq!(paths("(a.b).c"), [p("a", &[".b", ".c"], End)]);
        assert_eq!(paths("((a).b).c"), [p("a", &[".b", ".c"], End)]);
        assert_eq!(paths("vars[('x')]"), [p("vars", &["[\"x\"]"], End)]);
        assert_eq!(paths("vars[(-1)]"), [p("vars", &["[-1]"], End)]);
        assert_eq!(paths("vars[-(1)]"), [p("vars", &["[-1]"], End)]);
        assert_eq!(paths("vars[((-((2))))]"), [p("vars", &["[-2]"], End)]);
        assert_eq!(paths("(f)(x)"), [p("f", &[], Call), p("x", &[], End)]);
        assert_eq!(paths("(env)[k]"), [p("env", &[], ComputedIndex), p("k", &[], End)]);
    }

    #[test]
    fn span_is_the_outermost_accessor() {
        let src = "(env).HOME";
        let expr = Expression::parse(src).unwrap();
        let r = expr.references().next().unwrap();
        assert_eq!(&src[r.root_span()], "env");
        assert_eq!(&src[r.span()], "(env).HOME");

        // with no path, `span()` is `root_span()`, whatever surrounds it
        for src in ["env", "(env)", "((env))", "(env)[k]", "(env)(1)", " env "] {
            let expr = Expression::parse(src).unwrap();
            let r = expr.references().next().unwrap();
            assert_eq!(r.span(), r.root_span(), "{}", src);
            assert_eq!(&src[r.span()], "env", "{}", src);
        }

        // groups around the whole path add nothing
        assert_eq!(spans("((env).HOME)"), ["(env).HOME"]);
        assert_eq!(spans("((env).HOME)[k]"), ["(env).HOME", "k"]);
    }

    #[test]
    fn nested_references() {
        assert_eq!(paths("{k: 1}"), [p("k", &[], End)]);
        assert_eq!(paths("{'k': v.w}"), [p("v", &[".w"], End)]);
        assert_eq!(paths("[a, b.c, d[0]]"), [p("a", &[], End), p("b", &[".c"], End), p("d", &["[0]"], End)]);
        assert_eq!(paths("-a.b ^ c"), [p("a", &[".b"], End), p("c", &[], End)]);
        assert_eq!(paths("!a || b && c"), [p("a", &[], End), p("b", &[], End), p("c", &[], End)]);
        // syntactic: the skipped operand is reported too
        assert_eq!(paths("false && b"), [p("b", &[], End)]);
        assert_eq!(paths("f(g(x), y[z])"), [p("f", &[], Call), p("g", &[], Call), p("x", &[], End), p("y", &[], ComputedIndex), p("z", &[], End)]);
    }

    #[test]
    fn references_come_in_source_order() {
        let src = "g(f(a)(b))[c.d].e + h";
        let expr = Expression::parse(src).unwrap();
        let starts: Vec<_> = expr.references().map(|r| r.root_span().start).collect();
        let mut sorted = starts.clone();
        sorted.sort();
        assert_eq!(starts, sorted);
        assert_eq!(expr.references().map(|r| r.root()).collect::<Vec<_>>(), ["g", "f", "a", "b", "c", "h"]);
    }

    #[test]
    fn calls_are_every_call_site() {
        assert_eq!(calls_in("a + b.c[0]"), Vec::<&str>::new());
        assert_eq!(calls_in("f(x)"), ["f(x)"]);
        assert_eq!(calls_in("env.get('HOME', '')"), ["env.get('HOME', '')"]);
        assert_eq!(calls_in("env[k]()"), ["env[k]()"]);
        assert_eq!(calls_in("[env.get][0]('HOME', '')"), ["[env.get][0]('HOME', '')"]);
        assert_eq!(calls_in("(f(x))(y)"), ["(f(x))(y)", "f(x)"]);
        assert_eq!(calls_in("'a'.toUpper().trim()"), ["'a'.toUpper()", "'a'.toUpper().trim()"]);
        assert_eq!(calls_in("f(1) + g(h(2))"), ["f(1)", "g(h(2))", "h(2)"]);
    }

    /// Calls that start at the same place come inner first.
    #[test]
    fn inner_calls_come_first() {
        assert_eq!(calls_in("f(x)(y)"), ["f(x)", "f(x)(y)"]);
        assert_eq!(calls_in("f()()(z)"), ["f()", "f()()", "f()()(z)"]);
        assert_eq!(calls_in("g(f(x)(y))"), ["g(f(x)(y))", "f(x)", "f(x)(y)"]);
    }

    #[test]
    fn templates() {
        let src = "${env.HOME}/bin:${profile}/bin $${skip} ${f(x)}";
        let t = Template::parse(src).unwrap();
        let found: Vec<_> = t.references().map(|r| (r.root(), &src[r.root_span()], &src[r.span()], r.ended_by())).collect();
        assert_eq!(found, [("env", "env", "env.HOME", End), ("profile", "profile", "profile", End), ("f", "f", "f", Call), ("x", "x", "x", End)]);
        assert_eq!(t.calls().map(|span| &src[span]).collect::<Vec<_>>(), ["f(x)"]);

        let literal = Template::parse("no $${refs} here").unwrap();
        assert_eq!(literal.references().count(), 0);
        assert_eq!(literal.calls().count(), 0);
    }

    #[test]
    fn references_compare_and_clone() {
        let a = Expression::parse("x.y").unwrap();
        let b = Expression::parse("x.y").unwrap();
        let ra = a.references().next().unwrap();
        assert_eq!(ra.clone(), b.references().next().unwrap());
        let shifted = Expression::parse(" x.y").unwrap();
        assert_ne!(ra, shifted.references().next().unwrap());
    }

    /// Deep nesting needs no recursion.
    #[test]
    fn deep_expressions() {
        let options = crate::parser::ParseOptions::default().with_max_depth(100_000);
        let depth = 20_000;
        let src = format!("{}x{}", "(".repeat(depth), ").a".repeat(depth));
        let expr = Expression::parse_with(&src, &options).unwrap();
        let r = expr.references().next().unwrap();
        assert_eq!(r.path().len(), depth);
        assert_eq!(r.span(), 0..src.len());

        let src = format!("{}x{}", "f(".repeat(depth), ")".repeat(depth));
        let expr = Expression::parse_with(&src, &options).unwrap();
        assert_eq!(expr.references().count(), depth + 1);
        assert_eq!(expr.calls().count(), depth);
    }
}
