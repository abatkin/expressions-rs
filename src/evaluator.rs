use crate::parser;
use crate::template::Template;
use crate::types::coerce::{Coercions, Context, Number, STANDARD};
use crate::types::error::{Error, ErrorKind, Result};
use crate::types::expression::{BinaryOp, Expression, NodeId, NodeKind, UnaryOp};
use crate::types::primitive::Primitive;
use crate::types::value::Value;
use crate::types::{dict, list};
use std::collections::BTreeMap;
use std::ops::Range;

/// Parse `input` and evaluate it.
///
/// Parses with the default [`parser::ParseOptions`]; for other limits, or to parse
/// once and evaluate many times, use [`Expression::parse_with`] and
/// [`Expression::evaluate`].
pub fn evaluate<T: VariableResolver>(input: &str, resolver: &T) -> Result<Value> {
    evaluate_with(input, resolver, &STANDARD)
}

/// Like [`evaluate`], with an explicit coercion policy.
pub fn evaluate_with<T: VariableResolver>(input: &str, resolver: &T, coercions: &dyn Coercions) -> Result<Value> {
    parser::parse_expression(input)?.evaluate_with(resolver, coercions)
}

/// Replace each `${...}` in `input` with the value of the expression inside it.
///
/// Parses and evaluates in one call; use [`Template`] to parse once and evaluate
/// later or repeatedly. `$${` produces a literal `${`. Parses with the default
/// [`parser::ParseOptions`]; for other limits use [`Template::parse_with`].
pub fn evaluate_interpolations<T: VariableResolver>(input: &str, resolver: &T) -> Result<String> {
    evaluate_interpolations_with(input, resolver, &STANDARD)
}

/// Like [`evaluate_interpolations`], with an explicit coercion policy.
pub fn evaluate_interpolations_with<T: VariableResolver>(input: &str, resolver: &T, coercions: &dyn Coercions) -> Result<String> {
    Template::parse(input)?.evaluate_with(resolver, coercions)
}

pub trait VariableResolver {
    fn resolve(&self, name: &str) -> Option<Value>;
}

/// The standard notion of "this value is a number".
///
/// Used by the operators that overload on type -- comparison and `+` -- where a
/// non-number selects the string form of the operator rather than being an
/// error. That dispatch is fixed language behavior, so it asks [`STANDARD`]
/// rather than the active policy; letting a policy answer here would silently
/// redefine what `+` means. Arithmetic proper does go through the policy.
///
/// Returns the [`Number`] rather than an `f64` so that callers can keep integer
/// operands exact.
fn standard_number(v: &Value) -> Option<Number> {
    STANDARD.to_number(v).ok()
}

/// Compare two numbers, exactly when both are integers. Routing an `i64` through
/// `f64` loses precision above 2^53, which otherwise makes '<' disagree with '=='.
/// `None` means unordered, i.e. one side is NaN.
fn compare_numbers(a: Number, b: Number) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Number::Int(a), Number::Int(b)) => Some(a.cmp(&b)),
        (a, b) => a.as_f64().partial_cmp(&b.as_f64()),
    }
}

/// The values an evaluation is holding.
#[derive(Default)]
struct Pending {
    /// Operands evaluated so far, each on top of those to its left.
    values: Vec<Value>,
    /// Lists, argument lists, bases of `^` and dictionaries being built,
    /// innermost on top, each with the number of values beneath it, which
    /// were evaluated before it began.
    frames: Vec<(usize, Frame)>,
}

/// A collection being built, which holds its completed elements apart from
/// the value stack, as a recursive evaluator held them in a local.
enum Frame {
    /// The elements of a list, the arguments of a call, or the bases of a
    /// `^` chain, first to last.
    Items(Vec<Value>),
    /// The entries of a dictionary. Entries go in as soon as they are
    /// evaluated, so a value overwritten by a later duplicate key is released
    /// straight away.
    Dict(BTreeMap<String, Value>),
}

impl Pending {
    /// The innermost list, argument list or bases being built.
    fn items(&mut self) -> &mut Vec<Value> {
        match self.frames.last_mut() {
            Some((_, Frame::Items(items))) => items,
            _ => unreachable!("a list being built"),
        }
    }

    /// The innermost dictionary being built.
    fn dict(&mut self) -> &mut BTreeMap<String, Value> {
        match self.frames.last_mut() {
            Some((_, Frame::Dict(dict))) => dict,
            _ => unreachable!("a dictionary being built"),
        }
    }

    /// Begin a list, argument list or bases above the values there are now.
    fn begin_items(&mut self) {
        self.frames.push((self.values.len(), Frame::Items(Vec::new())));
    }

    /// Begin a dictionary above the values there are now.
    fn begin_dict(&mut self) {
        self.frames.push((self.values.len(), Frame::Dict(BTreeMap::new())));
    }

    /// The innermost frame, removed.
    fn finish(&mut self) -> Frame {
        self.frames.pop().expect("a collection being built").1
    }

    /// The innermost list, argument list or bases, removed.
    fn finish_items(&mut self) -> Vec<Value> {
        match self.finish() {
            Frame::Items(items) => items,
            Frame::Dict(_) => unreachable!("a list being built"),
        }
    }
}

/// When evaluation fails, releases what it held as unwinding a recursive
/// evaluator did: innermost first, so a host object that restores some state
/// when dropped is undone in the reverse of the order it was set up, but the
/// completed elements of each collection being built first to last.
impl Drop for Pending {
    fn drop(&mut self) {
        while let Some((below, frame)) = self.frames.pop() {
            while self.values.len() > below {
                drop(self.values.pop());
            }
            drop(frame);
        }
        while let Some(value) = self.values.pop() {
            drop(value);
        }
    }
}

/// A step of [`Evaluator::evaluate`]. Spans are operator tokens in the
/// expression, where a failing operator is reported.
#[derive(Clone, Copy)]
enum EvalStep<'e> {
    /// Evaluate the node, leaving its value on top of the value stack.
    Eval(NodeId),
    /// Apply the node's operation to its operands, on top of the value stack.
    Apply(NodeId),
    /// Move the value on top of the value stack into the innermost list,
    /// argument list or bases being built.
    Collect,
    /// Begin an argument list, above the callee.
    BeginItems,
    /// The bases of a `^` chain are all used: remove their frame.
    FinishItems,
    /// Check that the dictionary key just beneath the top of the value stack is
    /// a string, and move it and the value on top into the dictionary being
    /// built. Names the key's node, where a key that is not a string is
    /// reported.
    InsertEntry(NodeId),
    /// The binary node's operators from this one on remain to be applied; the
    /// value to their left is on top of the value stack.
    Binary(NodeId, usize),
    /// The innermost dictionary being built is complete: move it onto the value
    /// stack.
    FinishDict,
    /// Apply the operator to the two values on top of the value stack.
    ApplyBinary(BinaryOp, &'e Range<usize>),
    /// Replace the two values on top of the value stack, the left and right
    /// sides of an `&&` or `||`, with the truth value of the right. The left
    /// stays alive until then, as a host object may depend on it.
    ToBool(&'e Range<usize>),
    /// Replace the value on top of the value stack with the last of the
    /// bases being built raised to its power, removing that base.
    ApplyPower(&'e Range<usize>),
}

/// The value on top of the evaluator's value stack, removed.
fn pop(values: &mut Vec<Value>) -> Value {
    values.pop().expect("an operand on the value stack")
}

/// Evaluates [`Expression`]s against one resolver and coercion policy.
///
/// [`Expression::evaluate`] and [`Template::evaluate`] create one for you; use
/// one directly to evaluate several expressions with the same settings.
pub struct Evaluator<'a, R: VariableResolver> {
    resolver: &'a R,
    context: Context<'a>,
}

impl<'a, R: VariableResolver> Evaluator<'a, R> {
    pub fn new(resolver: &'a R) -> Self {
        Self { resolver, context: Context::new(&STANDARD) }
    }

    pub fn new_with_coercions(resolver: &'a R, coercions: &'a dyn Coercions) -> Self {
        Self { resolver, context: Context::new(coercions) }
    }

    /// Evaluate `expr`.
    ///
    /// Operands are evaluated left to right, then their operation is applied;
    /// only `&&` and `||` skip their right operand. So `a[i]` evaluates `a` and
    /// `i` before checking either's type, a dictionary literal evaluates each key
    /// and then its value before checking that the key is a string, and a call
    /// evaluates the callee and then every argument before calling.
    ///
    /// An error is located at the part of `expr` that failed: the variable that
    /// did not resolve; the member, index or call whose lookup or host callback
    /// failed; the operator token in a run of binary operators or `^`; the
    /// unary operation; or the dictionary key that is not a string. Every
    /// operand is evaluated before its operation's type checks, so a type error
    /// is located at the operation rather than at an operand. An error from
    /// host code that already has a location, in some other source, is kept as
    /// the [`cause`](Error::cause) of the located error.
    ///
    /// Uses an explicit work stack rather than recursion, so the native stack
    /// it needs does not grow with how deeply `expr` nests, nor with how deeply
    /// built-in lists and dictionaries nest in the values it compares or
    /// displays. Resolvers, and host objects and functions it calls out to,
    /// need whatever stack they use themselves.
    pub fn evaluate(&self, expr: &Expression) -> Result<Value> {
        // What remains to do, last first.
        let mut steps = vec![EvalStep::Eval(expr.root())];
        let mut pending = Pending::default();

        while let Some(step) = steps.pop() {
            match step {
                EvalStep::Eval(id) => match &expr.node(id).kind {
                    NodeKind::Literal(p) => pending.values.push(Value::Primitive(p.clone())),
                    NodeKind::Var(name) => pending.values.push(self.eval_var(name).map_err(expr.locate(&expr.node(id).span))?),
                    NodeKind::Group(inner) => steps.push(EvalStep::Eval(*inner)),
                    NodeKind::List(items) => {
                        pending.begin_items();
                        steps.push(EvalStep::Apply(id));
                        steps.extend(items.iter().rev().flat_map(|&item| [EvalStep::Collect, EvalStep::Eval(item)]));
                    }
                    NodeKind::Dict(pairs) => {
                        pending.begin_dict();
                        steps.push(EvalStep::FinishDict);
                        for &(key, value) in pairs.iter().rev() {
                            steps.extend([EvalStep::InsertEntry(key), EvalStep::Eval(value), EvalStep::Eval(key)]);
                        }
                    }
                    NodeKind::Member { object, .. } => steps.extend([EvalStep::Apply(id), EvalStep::Eval(*object)]),
                    NodeKind::Index { object, index } => steps.extend([EvalStep::Apply(id), EvalStep::Eval(*index), EvalStep::Eval(*object)]),
                    NodeKind::Call { callee, args } => {
                        steps.push(EvalStep::Apply(id));
                        steps.extend(args.iter().rev().flat_map(|&arg| [EvalStep::Collect, EvalStep::Eval(arg)]));
                        steps.extend([EvalStep::BeginItems, EvalStep::Eval(*callee)]);
                    }
                    NodeKind::Unary { operand, .. } => steps.extend([EvalStep::Apply(id), EvalStep::Eval(*operand)]),
                    NodeKind::Binary { first, .. } => steps.extend([EvalStep::Binary(id, 0), EvalStep::Eval(*first)]),
                    NodeKind::Power { first, rest } => {
                        // operands left to right, the bases collected and the
                        // exponent left on the value stack, then combined right
                        // to left, each pair at the `^` between them
                        let (&(_, exponent), middle) = rest.split_last().expect("a power has an operator");
                        pending.begin_items();
                        steps.push(EvalStep::FinishItems);
                        steps.extend(rest.iter().map(|(op_span, _)| EvalStep::ApplyPower(op_span)));
                        steps.push(EvalStep::Eval(exponent));
                        steps.extend(middle.iter().rev().flat_map(|&(_, base)| [EvalStep::Collect, EvalStep::Eval(base)]));
                        steps.extend([EvalStep::Collect, EvalStep::Eval(*first)]);
                    }
                },
                EvalStep::Apply(id) => {
                    let node = expr.node(id);
                    let value = match &node.kind {
                        NodeKind::List(_) => Ok(list::new(pending.finish_items())),
                        NodeKind::Call { .. } => {
                            let args = pending.finish_items();
                            self.call(pop(&mut pending.values), args)
                        }
                        kind => self.apply(kind, &mut pending.values),
                    };
                    pending.values.push(value.map_err(expr.locate(&node.span))?);
                }
                EvalStep::Collect => {
                    let value = pop(&mut pending.values);
                    pending.items().push(value);
                }
                EvalStep::BeginItems => pending.begin_items(),
                EvalStep::FinishItems => {
                    let bases = pending.finish_items();
                    debug_assert!(bases.is_empty(), "every base is used");
                }
                EvalStep::InsertEntry(key_id) => {
                    let value = pop(&mut pending.values);
                    let Value::Primitive(Primitive::Str(key)) = pop(&mut pending.values) else {
                        let error = Error::from(ErrorKind::TypeMismatch("dict key must be a string".into()));
                        return Err(error.located(expr.source(), expr.node(key_id).span.clone()));
                    };
                    // duplicates allowed: last wins
                    pending.dict().insert(key, value);
                }
                EvalStep::FinishDict => {
                    let Frame::Dict(entries) = pending.finish() else {
                        unreachable!("a dictionary being built");
                    };
                    pending.values.push(dict::new(entries));
                }
                EvalStep::Binary(id, i) => {
                    let NodeKind::Binary { rest, .. } = &expr.node(id).kind else {
                        unreachable!("EvalStep::Binary names a binary node");
                    };
                    // past the last operator, the value on top is the result
                    let Some((op, op_span, right)) = rest.get(i) else { continue };
                    match op {
                        BinaryOp::Or | BinaryOp::And => {
                            let left = pending.values.last().expect("the left operand");
                            let left = self.context.to_bool(left).map_err(expr.locate(op_span))?;
                            steps.push(EvalStep::Binary(id, i + 1));
                            // `true || ...` and `false && ...` are settled by the left
                            if left == (*op == BinaryOp::Or) {
                                drop(pop(&mut pending.values));
                                pending.values.push(Value::from(left));
                            } else {
                                // the left operand stays beneath the right until
                                // `ToBool`, so it outlives the right side's evaluation
                                steps.extend([EvalStep::ToBool(op_span), EvalStep::Eval(*right)]);
                            }
                        }
                        _ => steps.extend([EvalStep::Binary(id, i + 1), EvalStep::ApplyBinary(*op, op_span), EvalStep::Eval(*right)]),
                    }
                }
                EvalStep::ApplyBinary(op, op_span) => {
                    let right = pop(&mut pending.values);
                    let left = pop(&mut pending.values);
                    pending.values.push(self.apply_binary(op, left, right).map_err(expr.locate(op_span))?);
                }
                EvalStep::ToBool(op_span) => {
                    let right = pop(&mut pending.values);
                    let value = self.context.to_bool(&right).map_err(expr.locate(op_span))?;
                    // dropped as when each side was a local: the right, then the left
                    drop(right);
                    drop(pop(&mut pending.values));
                    pending.values.push(Value::from(value));
                }
                EvalStep::ApplyPower(op_span) => {
                    let exponent = pop(&mut pending.values);
                    let base = pending.items().pop().expect("a base");
                    pending.values.push(self.power(base, exponent).map_err(expr.locate(op_span))?);
                }
            }
        }

        debug_assert_eq!(pending.values.len(), 1, "evaluation leaves exactly the result");
        Ok(pop(&mut pending.values))
    }

    /// Applies the operation `kind` to its operands, which are on top of
    /// `values`, the last one topmost. Removes them.
    fn apply(&self, kind: &NodeKind, values: &mut Vec<Value>) -> Result<Value> {
        match kind {
            NodeKind::Member { field, .. } => pop(values).get_member(field),
            NodeKind::Index { .. } => {
                let index = pop(values);
                match pop(values) {
                    Value::Object(obj) => match index {
                        Value::Primitive(Primitive::Int(i)) => obj.get_index(i),
                        Value::Primitive(Primitive::Str(s)) => obj.get_key_value(&s),
                        other => Err(ErrorKind::NotIndexable(other.as_str_lossy()).into()),
                    },
                    other => Err(ErrorKind::NotIndexable(other.type_name().into()).into()),
                }
            }
            NodeKind::Unary { op, .. } => {
                let v = pop(values);
                match op {
                    UnaryOp::Not => {
                        let b = self.context.to_bool(&v)?;
                        Ok(Value::Primitive(Primitive::Bool(!b)))
                    }
                    // '-' only ever means negation -- there is no other operator to
                    // fall back to -- so like the rest of arithmetic it asks the
                    // policy, and keeps an integer operand exact
                    UnaryOp::Neg => match self.context.to_number(&v)? {
                        // i64::MIN has no positive counterpart
                        Number::Int(i) => Ok(Value::from(i.checked_neg().ok_or(ErrorKind::IntegerOverflow { op: "-" })?)),
                        Number::Float(f) => Ok(Value::from(-f)),
                    },
                }
            }
            NodeKind::Literal(_) | NodeKind::Var(_) | NodeKind::Group(_) | NodeKind::List(_) | NodeKind::Dict(_) | NodeKind::Call { .. } | NodeKind::Binary { .. } | NodeKind::Power { .. } => {
                unreachable!("evaluated without EvalStep::Apply")
            }
        }
    }

    /// Call `callee` with `args`, then drop the arguments, first to last, and
    /// then the callee, as when both were locals of a recursive evaluator.
    fn call(&self, callee: Value, args: Vec<Value>) -> Result<Value> {
        let result = match &callee {
            Value::Object(obj) => obj.call(&args, &self.context),
            _ => Err(ErrorKind::NotCallable.into()),
        };
        drop(args);
        drop(callee);
        result
    }

    fn eval_var(&self, name: &str) -> Result<Value> {
        match self.resolver.resolve(name) {
            Some(v) => Ok(v),
            None => Err(ErrorKind::ResolveFailed(name.to_string()).into()),
        }
    }

    /// Applies an operator that always needs both operands, i.e. any but `||` and `&&`.
    fn apply_binary(&self, op: BinaryOp, left: Value, right: Value) -> Result<Value> {
        use BinaryOp::*;
        match op {
            Or | And => unreachable!("logical operators short-circuit in evaluate"),
            Eq => Ok(Value::Primitive(Primitive::Bool(left == right))),
            Ne => Ok(Value::Primitive(Primitive::Bool(left != right))),
            Lt | Le | Gt | Ge => {
                // NOTE: STANDARD, not the active policy. "Is it a number?" is the
                // operator's dispatch test here, not a conversion -- failing it selects
                // string comparison instead. See Add, below.
                if let (Some(a), Some(b)) = (standard_number(&left), standard_number(&right)) {
                    let res = match compare_numbers(a, b) {
                        Some(ord) => match op {
                            Lt => ord.is_lt(),
                            Le => ord.is_le(),
                            Gt => ord.is_gt(),
                            Ge => ord.is_ge(),
                            _ => unreachable!(),
                        },
                        // NaN is unordered: every comparison against it is false
                        None => false,
                    };
                    return Ok(Value::Primitive(Primitive::Bool(res)));
                }
                if let (Value::Primitive(Primitive::Str(a)), Value::Primitive(Primitive::Str(b))) = (&left, &right) {
                    let res = match op {
                        Lt => a < b,
                        Le => a <= b,
                        Gt => a > b,
                        Ge => a >= b,
                        _ => unreachable!(),
                    };
                    return Ok(Value::Primitive(Primitive::Bool(res)));
                }
                Err(ErrorKind::TypeMismatch("comparison requires two numbers or two strings".into()).into())
            }
            Add => {
                // NOTE: STANDARD here too. A policy that read strings as numbers
                // would silently turn '"2" + "3"' from "23" into 5 -- an
                // operator-dispatch change, not a coercion.
                match (standard_number(&left), standard_number(&right)) {
                    // once dispatch has settled on arithmetic, integers stay integers
                    (Some(Number::Int(a)), Some(Number::Int(b))) => Ok(Value::from(a.checked_add(b).ok_or(ErrorKind::IntegerOverflow { op: "+" })?)),
                    (Some(a), Some(b)) => Ok(Value::from(a.as_f64() + b.as_f64())),
                    _ => {
                        if let (Value::Primitive(Primitive::Str(as_)), Value::Primitive(Primitive::Str(bs_))) = (&left, &right) {
                            Ok(Value::Primitive(Primitive::Str(format!("{}{}", as_, bs_))))
                        } else {
                            Err(ErrorKind::TypeMismatch("'+' expects numbers or strings".into()).into())
                        }
                    }
                }
            }
            Sub | Mul | Div | Mod => {
                // these operators only ever mean arithmetic, so the policy decides
                // outright what counts as a number -- and reports whether it found
                // an integer, which is what lets the result stay one
                let (left, right) = (self.context.to_number(&left)?, self.context.to_number(&right)?);
                if let (Number::Int(a), Number::Int(b)) = (left, right) {
                    match op {
                        Sub => return Ok(Value::from(a.checked_sub(b).ok_or(ErrorKind::IntegerOverflow { op: "-" })?)),
                        Mul => return Ok(Value::from(a.checked_mul(b).ok_or(ErrorKind::IntegerOverflow { op: "*" })?)),
                        Mod if b == 0 => return Err(ErrorKind::DivideByZero.into()),
                        // i64::MIN % -1 is mathematically 0, but Rust treats it as
                        // overflow (it checks against the quotient) and panics in
                        // every profile, so it has to go through checked_rem too
                        Mod => return Ok(Value::from(a.checked_rem(b).ok_or(ErrorKind::IntegerOverflow { op: "%" })?)),
                        // Div is always float: 5 / 2 is 2.5, not 2
                        _ => {}
                    }
                }
                let (a, b) = (left.as_f64(), right.as_f64());
                let res = match op {
                    Sub => a - b,
                    Mul => a * b,
                    Div => {
                        if b == 0.0 {
                            return Err(ErrorKind::DivideByZero.into());
                        }
                        a / b
                    }
                    Mod => {
                        if b == 0.0 {
                            return Err(ErrorKind::DivideByZero.into());
                        }
                        a % b
                    }
                    _ => unreachable!(),
                };
                Ok(Value::from(res))
            }
        }
    }

    /// Like the other arithmetic operators, but always float, as `/` is.
    fn power(&self, base: Value, exponent: Value) -> Result<Value> {
        let (base, exponent) = (self.context.to_number(&base)?, self.context.to_number(&exponent)?);
        Ok(Value::from(base.as_f64().powf(exponent.as_f64())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::rc::Rc;

    use crate::types::function;
    use crate::types::value::Object;

    struct MockResolver;
    impl MockResolver {
        fn new() -> Self {
            Self
        }
    }
    impl VariableResolver for MockResolver {
        fn resolve(&self, key: &str) -> Option<Value> {
            match key {
                "hi" => Some(Value::from("hello")),
                "x" => Some(Value::from(10i64)),
                "truth" => Some(Value::from(true)),
                // names that a boolean literal is a prefix of: legal identifiers, and
                // only reachable because the literals carry a word boundary
                "trueish" => Some(Value::from(1i64)),
                "false_value" => Some(Value::from(2i64)),
                "math.add" | "add" => Some(function::new(Rc::new(|args: &[Value], cx: &Context| -> Result<Value> {
                    if args.len() != 2 {
                        return Err(ErrorKind::Custom("need 2 args".into()).into());
                    }
                    // goes through the active policy, not a hardcoded conversion
                    Ok(Value::from(cx.to_number(&args[0])?.as_f64() + cx.to_number(&args[1])?.as_f64()))
                }))),
                "global" => Some(Value::Object(Rc::new(MockGlobal {}))),
                "epoch" => Some(Value::Object(Rc::new(IntOnly(100)))),
                "big" => Some(Value::Object(Rc::new(IntOnly(9007199254740992)))),
                "bigger" => Some(Value::Object(Rc::new(IntOnly(9007199254740993)))),
                _ => None,
            }
        }
    }

    /// An object that reports an integer and nothing else, like a timestamp.
    struct IntOnly(i64);

    impl Object for IntOnly {
        fn type_name(&self) -> &'static str {
            "int_only"
        }
        fn as_int(&self) -> Option<i64> {
            Some(self.0)
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }

    struct MockGlobal;

    impl Object for MockGlobal {
        fn type_name(&self) -> &'static str {
            "global"
        }

        fn get_member(&self, name: &str) -> Result<Value> {
            match name {
                "a" => Ok(Value::Primitive(Primitive::Str("a".to_string()))),
                "fun" => Ok(function::new(Rc::new(|_args: &[Value], _cx: &Context| -> Result<Value> { Ok(Value::Primitive(Primitive::Str("yes".to_string()))) }))),
                _ => Err(ErrorKind::ResolveFailed(name.to_string()).into()),
            }
        }

        fn get_index(&self, index: i64) -> Result<Value> {
            if index == 0 {
                Ok(Value::Primitive(Primitive::Str("zero".to_string())))
            } else {
                Err(ErrorKind::IndexOutOfBounds { index, len: 1 }.into())
            }
        }

        fn get_key_value(&self, key: &str) -> Result<Value> {
            if key == "k" {
                Ok(Value::Primitive(Primitive::Str("v".to_string())))
            } else {
                Err(ErrorKind::ResolveFailed(key.to_string()).into())
            }
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }

    #[test]
    fn eval_basic_expressions() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        assert_eq!(ev.evaluate(&parser::parse_expression("1").unwrap()).unwrap(), Value::from(1i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("1").unwrap()).unwrap().to_string(), "1");
        assert_eq!(ev.evaluate(&parser::parse_expression("true").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("true || false").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("true && false").unwrap()).unwrap(), Value::from(false));
    }

    #[test]
    fn eval_literals_and_ops() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        assert_eq!(ev.evaluate(&parser::parse_expression("1 + 2 * 3").unwrap()).unwrap(), Value::from(7i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("true && !false").unwrap()).unwrap(), Value::from(true));
        match ev.evaluate(&parser::parse_expression("1/0").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::DivideByZero) => (),
            other => panic!("expected div by zero, got {:?}", other),
        }
    }

    #[test]
    fn eval_paths_and_calls() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        assert_eq!(ev.evaluate(&parser::parse_expression("x").unwrap()).unwrap(), Value::from(10i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("truth || false").unwrap()).unwrap(), Value::from(true));
        let v = ev.evaluate(&parser::parse_expression("add(2, 3)").unwrap()).unwrap();
        match v {
            Value::Primitive(Primitive::Float(f)) => assert!((f - 5.0).abs() < 1e-9),
            _ => panic!("expected float"),
        }
    }

    #[test]
    fn eval_from_file_cases() {
        // Load test cases file at compile time
        const CASES: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/evaluator_cases.txt"));
        let resolver = MockResolver::new();
        eval_from_file(CASES, |expr_src| evaluate(expr_src, &resolver).map(|v| v.to_string()));
    }

    fn eval_from_file<F>(cases: &str, evaluator: F)
    where
        F: Fn(&str) -> Result<String>,
    {
        for (idx, raw_line) in cases.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let parts: Vec<&str> = line.splitn(2, "=>").collect();
            assert_eq!(parts.len(), 2, "Invalid test case format on line {}: '{}'", line_no, raw_line);
            let expr_src = parts[0].trim();
            let expected_str = parts[1].trim();

            let actual_val = evaluator(expr_src);
            assert!(actual_val.is_ok(), "Evaluation failed on line {} for expr '{}': {}", line_no, expr_src, actual_val.unwrap_err());
            let actual_str = actual_val.unwrap();

            assert_eq!(actual_str, expected_str, "Mismatch on line {} for expr '{}': got '{}', expected '{}'", line_no, expr_src, actual_str, expected_str);
        }
    }

    #[test]
    fn eval_lists_and_indexing() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        // [10, 20, 30][1] => 20
        assert_eq!(ev.evaluate(&parser::parse_expression("[10, 20, 30][1]").unwrap()).unwrap(), Value::from(20i64));
        // [10][1] => IndexOutOfBounds
        match ev.evaluate(&parser::parse_expression("[10][1]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::IndexOutOfBounds { index, len }) => {
                assert_eq!(index, 1);
                assert_eq!(len, 1);
            }
            other => panic!("expected IndexOutOfBounds, got {:?}", other),
        }
        // [10]["0"] => WrongIndexType
        match ev.evaluate(&parser::parse_expression("[10][\"0\"]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotIndexable(idx)) => assert_eq!(idx, "0"),
            other => panic!("expected NotIndexable(0), got {:?}", other),
        }
        // negative indices
        assert_eq!(ev.evaluate(&parser::parse_expression("[10, 20, 30][-1]").unwrap()).unwrap(), Value::from(30i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("[10, 20, 30][-3]").unwrap()).unwrap(), Value::from(10i64));
        match ev.evaluate(&parser::parse_expression("[10, 20, 30][-4]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::IndexOutOfBounds { index, len }) => {
                assert_eq!(index, -4);
                assert_eq!(len, 3);
            }
            other => panic!("expected IndexOutOfBounds, got {:?}", other),
        }
    }

    #[test]
    fn eval_dict_and_member() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        // Dict via [key]
        assert_eq!(ev.evaluate(&parser::parse_expression("{\"a\": 1, \"b\": 2}[\"b\"]").unwrap()).unwrap(), Value::from(2i64));
        match ev.evaluate(&parser::parse_expression("{\"a\": 1}[\"z\"]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NoSuchKey(k)) => assert_eq!(k, "z"),
            other => panic!("expected NoSuchKey, got {:?}", other),
        }
        match ev.evaluate(&parser::parse_expression("{\"a\": 1}[0]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotIndexable(idx)) => assert_eq!(idx, "0"),
            other => panic!("expected NotIndexable(0), got {:?}", other),
        }
        // Members: properties and methods
        // string.length property
        assert_eq!(ev.evaluate(&parser::parse_expression("'abc'.length").unwrap()).unwrap(), Value::from(3i64));
        // string methods
        assert_eq!(ev.evaluate(&parser::parse_expression("'ab'.toUpper()").unwrap()).unwrap().to_string(), "AB");
        assert_eq!(ev.evaluate(&parser::parse_expression("' Ab '.trim().length").unwrap()).unwrap(), Value::from(2i64));
        // list.length property
        assert_eq!(ev.evaluate(&parser::parse_expression("[1,2,3].length").unwrap()).unwrap(), Value::from(3i64));
        // dict.length property and keys()/values()
        assert_eq!(ev.evaluate(&parser::parse_expression("{\"a\":1, \"b\":2}.length").unwrap()).unwrap(), Value::from(2i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("{\"a\":1}.keys().length").unwrap()).unwrap(), Value::from(1i64));
        // errors: dict dot key is unknown member now
        match ev.evaluate(&parser::parse_expression("{\"a\": 1}.a").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::UnknownMember { member, .. }) => assert_eq!(member, "a"),
            other => panic!("expected UnknownMember, got {:?}", other),
        }
        // errors: unknown member on list
        match ev.evaluate(&parser::parse_expression("[1].toUpper").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::UnknownMember { member, .. }) => assert_eq!(member, "toUpper"),
            other => panic!("expected UnknownMember, got {:?}", other),
        }
        // calling non-call property is NotCallable
        match ev.evaluate(&parser::parse_expression("'abc'.length()").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCallable) => (),
            other => panic!("expected NotCallable, got {:?}", other),
        }
        // Nested
        assert_eq!(ev.evaluate(&parser::parse_expression("{\"xs\": [10, 20]}[\"xs\"][1]").unwrap()).unwrap(), Value::from(20i64));

        // Computed dict key in literal and runtime enforcement of key type
        assert_eq!(ev.evaluate(&parser::parse_expression("{\"a\" + \"b\": 1}[\"ab\"]").unwrap()).unwrap(), Value::from(1i64));
        match ev.evaluate(&parser::parse_expression("{1: 2}").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::TypeMismatch(msg)) => assert_eq!(msg, "dict key must be a string"),
            other => panic!("expected TypeMismatch for dict key, got {:?}", other),
        }
    }

    #[test]
    fn eval_truthiness_lists_dicts() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        assert_eq!(ev.evaluate(&parser::parse_expression("![]").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("!![]").unwrap()).unwrap(), Value::from(false));
        assert_eq!(ev.evaluate(&parser::parse_expression("![1]").unwrap()).unwrap(), Value::from(false));
        assert_eq!(ev.evaluate(&parser::parse_expression("!![1]").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("!{}").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("!!{\"a\":1}").unwrap()).unwrap(), Value::from(true));
    }

    /// Every operator agrees on what a number is. An object reporting only
    /// `as_int` used to work in arithmetic but not in comparison or '+', because
    /// those went through a second, subtly different definition.
    #[test]
    fn operators_agree_on_what_is_a_number() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        let eval = |src: &str| ev.evaluate(&parser::parse_expression(src).unwrap()).unwrap();

        // arithmetic, and the integer survives
        assert_eq!(eval("epoch * 2"), Value::from(200i64));
        assert_eq!(eval("epoch - 1"), Value::from(99i64));
        // unary negation, same rule
        assert_eq!(eval("-epoch"), Value::from(-100i64));
        // comparison
        assert_eq!(eval("epoch < 200"), Value::from(true));
        assert_eq!(eval("epoch >= 100"), Value::from(true));
        // '+' overload picks the numeric branch, and stays integral there too
        assert_eq!(eval("epoch + 1"), Value::from(101i64));
        // ... but string concatenation is still reachable
        assert_eq!(eval("'a' + 'b'"), Value::from("ab"));

        // object-backed integers compare exactly, not via f64
        assert_eq!(eval("big < bigger"), Value::from(true));
        assert_eq!(eval("bigger > big"), Value::from(true));
        assert_eq!(eval("big >= bigger"), Value::from(false));
    }

    /// Unary '-' used to evaluate its operand a second time, so a side-effecting
    /// or expensive call underneath it ran twice.
    #[test]
    fn unary_operators_evaluate_their_operand_once() {
        struct Counting {
            hits: std::cell::Cell<u32>,
        }
        impl VariableResolver for Counting {
            fn resolve(&self, name: &str) -> Option<Value> {
                if name == "x" {
                    self.hits.set(self.hits.get() + 1);
                    return Some(Value::from(5i64));
                }
                None
            }
        }
        let check = |src: &str, expected: Value, expected_hits: u32| {
            let r = Counting { hits: std::cell::Cell::new(0) };
            let ev = Evaluator::new(&r);
            assert_eq!(ev.evaluate(&parser::parse_expression(src).unwrap()).unwrap(), expected, "value of '{}'", src);
            assert_eq!(r.hits.get(), expected_hits, "resolver hits for '{}'", src);
        };

        check("x", Value::from(5i64), 1);
        check("-x", Value::from(-5i64), 1);
        check("-(x + x)", Value::from(-10i64), 2);
        check("!x", Value::from(false), 1);
        check("!!x", Value::from(true), 1);
    }

    /// Integer operands keep integer results. The .txt corpus cannot catch this,
    /// because Int(5) and Float(5.0) both display as "5".
    #[test]
    fn numeric_tower_preserves_ints() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        let eval = |src: &str| ev.evaluate(&parser::parse_expression(src).unwrap()).unwrap();

        assert_eq!(eval("5 - 2"), Value::from(3i64));
        assert_eq!(eval("2 * 3"), Value::from(6i64));
        assert_eq!(eval("7 % 3"), Value::from(1i64));
        assert_eq!(eval("1 + 2"), Value::from(3i64));

        // Div and Pow are always float, even for integer operands
        assert_eq!(eval("5 / 2"), Value::from(2.5f64));
        assert_eq!(eval("4 / 2"), Value::from(2.0f64));
        assert_eq!(eval("2 ^ 3"), Value::from(8.0f64));

        // one float operand promotes the result
        assert_eq!(eval("2 * 3.0"), Value::from(6.0f64));
        assert_eq!(eval("5.0 - 2"), Value::from(3.0f64));

        // divide-by-zero still fires on the integer path
        match ev.evaluate(&parser::parse_expression("1 % 0").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::DivideByZero) => (),
            other => panic!("expected DivideByZero, got {:?}", other),
        }
        match ev.evaluate(&parser::parse_expression("1 / 0").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::DivideByZero) => (),
            other => panic!("expected DivideByZero, got {:?}", other),
        }
    }

    /// Integer arithmetic that leaves the i64 range is an error, not a panic and
    /// not a wrapped result. Without `checked_*`, `+ - *` abort in debug and wrap
    /// silently in release, and `%` aborts in *both* -- Rust checks remainder
    /// overflow regardless of `overflow-checks`.
    #[test]
    fn integer_overflow_is_an_error() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        // i64::MIN, which is not writable as a literal: '-' is a unary operator here
        // and its operand would be one past i64::MAX.
        let min = "(-9223372036854775807 - 1)";

        for (src, expected_op) in [
            ("9223372036854775807 + 1".to_string(), "+"),
            (format!("{} + -1", min), "+"),
            (format!("{} - 1", min), "-"),
            ("9223372036854775807 * 2".to_string(), "*"),
            (format!("{} % -1", min), "%"),
            (format!("-{}", min), "-"),
        ] {
            match ev.evaluate(&parser::parse_expression(&src).unwrap()).map_err(Error::into_kind) {
                Err(ErrorKind::IntegerOverflow { op }) => assert_eq!(op, expected_op, "input: {}", src),
                other => panic!("expected IntegerOverflow for {:?}, got {:?}", src, other),
            }
        }

        // the same operations well inside the range are untouched, including the
        // i64::MIN edge cases that do have an answer
        let eval = |src: &str| ev.evaluate(&parser::parse_expression(src).unwrap()).unwrap();
        assert_eq!(eval(&format!("{} % 2", min)), Value::from(0i64));
        assert_eq!(eval(&format!("{} + 1", min)), Value::from(-9223372036854775807i64));
        assert_eq!(eval("9223372036854775806 + 1"), Value::from(i64::MAX));

        // floats saturate to infinity rather than erroring -- that is IEEE 754, not
        // an integer overflow
        assert_eq!(eval("1e308 * 10.0"), Value::from(f64::INFINITY));
    }

    /// Above 2^53 an i64 does not survive a round trip through f64, so comparing
    /// two integers must not go through one.
    #[test]
    fn large_integers_compare_exactly() {
        let resolver = MockResolver::new();
        let ev = Evaluator::new(&resolver);
        let eval = |src: &str| ev.evaluate(&parser::parse_expression(src).unwrap()).unwrap();

        assert_eq!(eval("9007199254740992 < 9007199254740993"), Value::from(true));
        assert_eq!(eval("9007199254740993 > 9007199254740992"), Value::from(true));
        assert_eq!(eval("9007199254740992 >= 9007199254740993"), Value::from(false));
        // consistent with equality, which was always exact
        assert_eq!(eval("9007199254740992 == 9007199254740993"), Value::from(false));
        // mixed int/float comparison still goes through f64
        assert_eq!(eval("1 < 1.5"), Value::from(true));
        assert_eq!(eval("2.5 > 2"), Value::from(true));
    }

    /// Only bools are bools; everything else is a type error.
    #[test]
    fn strict_coercions_reject_truthiness() {
        use crate::types::coerce::StrictCoercions;
        let resolver = MockResolver::new();
        let strict = StrictCoercions;
        let ev = Evaluator::new_with_coercions(&resolver, &strict);

        // standard policy accepts these
        let std_ev = Evaluator::new(&resolver);
        assert_eq!(std_ev.evaluate(&parser::parse_expression("1 && true").unwrap()).unwrap(), Value::from(true));
        assert_eq!(std_ev.evaluate(&parser::parse_expression("![]").unwrap()).unwrap(), Value::from(true));

        // strict policy does not
        match ev.evaluate(&parser::parse_expression("1 && true").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCoercible { type_name, target }) => {
                assert_eq!(type_name, "number");
                assert_eq!(target, "bool");
            }
            other => panic!("expected NotCoercible, got {:?}", other),
        }
        match ev.evaluate(&parser::parse_expression("![]").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCoercible { type_name, .. }) => assert_eq!(type_name, "list"),
            other => panic!("expected NotCoercible, got {:?}", other),
        }
        // actual bools still work
        assert_eq!(ev.evaluate(&parser::parse_expression("true && !false").unwrap()).unwrap(), Value::from(true));
    }

    /// A custom policy overrides only what it cares about and delegates the rest,
    /// and the override is visible both to operators and inside function bodies.
    #[test]
    fn custom_coercions_reach_function_bodies() {
        use crate::types::coerce::{Coercions, STANDARD};

        struct NumericStrings;
        impl Coercions for NumericStrings {
            fn to_bool(&self, v: &Value) -> Result<bool> {
                // empty string is false, any other string is true
                if let Value::Primitive(Primitive::Str(s)) = v {
                    return Ok(!s.is_empty());
                }
                STANDARD.to_bool(v)
            }
            fn to_number(&self, v: &Value) -> Result<Number> {
                if let Value::Primitive(Primitive::Str(s)) = v {
                    // an integral string stays an integer
                    if let Ok(i) = s.parse::<i64>() {
                        return Ok(Number::Int(i));
                    }
                    if let Ok(f) = s.parse::<f64>() {
                        return Ok(Number::Float(f));
                    }
                }
                STANDARD.to_number(v)
            }
        }

        let resolver = MockResolver::new();
        let policy = NumericStrings;
        let ev = Evaluator::new_with_coercions(&resolver, &policy);

        // truthiness override, used by the '!' operator
        assert_eq!(ev.evaluate(&parser::parse_expression("!''").unwrap()).unwrap(), Value::from(true));
        assert_eq!(ev.evaluate(&parser::parse_expression("!'xyz'").unwrap()).unwrap(), Value::from(false));
        // the standard policy has no opinion on arbitrary strings
        match Evaluator::new(&resolver).evaluate(&parser::parse_expression("!'xyz'").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCoercible { type_name, target }) => {
                assert_eq!(type_name, "string");
                assert_eq!(target, "bool");
            }
            other => panic!("expected NotCoercible, got {:?}", other),
        }

        // the number override reaches inside add(), which calls cx.to_number()
        match ev.evaluate(&parser::parse_expression("add('2', 3)").unwrap()).unwrap() {
            Value::Primitive(Primitive::Float(f)) => assert!((f - 5.0).abs() < 1e-9),
            other => panic!("expected float, got {:?}", other),
        }
        // ... and the default policy still rejects it
        match Evaluator::new(&resolver).evaluate(&parser::parse_expression("add('2', 3)").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCoercible { target, .. }) => assert_eq!(target, "number"),
            other => panic!("expected NotCoercible, got {:?}", other),
        }

        // a policy can yield exact integers, and the operator keeps them
        assert_eq!(ev.evaluate(&parser::parse_expression("'2' * 3").unwrap()).unwrap(), Value::from(6i64));
        assert_eq!(ev.evaluate(&parser::parse_expression("'2.5' * 2").unwrap()).unwrap(), Value::from(5.0f64));
        // unary negation goes through the policy as well
        assert_eq!(ev.evaluate(&parser::parse_expression("-'2'").unwrap()).unwrap(), Value::from(-2i64));
        match Evaluator::new(&resolver).evaluate(&parser::parse_expression("-'2'").unwrap()).map_err(Error::into_kind) {
            Err(ErrorKind::NotCoercible { target, .. }) => assert_eq!(target, "number"),
            other => panic!("expected NotCoercible, got {:?}", other),
        }
        // '+' still concatenates strings even under a numeric-string policy
        assert_eq!(ev.evaluate(&parser::parse_expression("'2' + '3'").unwrap()).unwrap(), Value::from("23"));

        // delegated conversions are unchanged
        assert_eq!(ev.evaluate(&parser::parse_expression("![]").unwrap()).unwrap(), Value::from(true));
    }

    #[test]
    fn eval_interpolation() {
        let resolver = MockResolver::new();
        let cases = [
            ("${'abc'}", "abc"),
            ("${   'abc' }", "abc"),
            ("${   'abc' } ", "abc "),
            ("x${'abc'}y", "xabcy"),
            ("x${'abc\"\\''}\"y", "xabc\"'\"y"),
            ("x${[1,2,3][1]}y", "x2y"),
            ("x${{'foo': 'bar', 'baz': 'bam'}['foo']}y", "xbary"),
            ("x${{\"foo\": \"bar\", \"baz\": \"bam\"}[\"foo\"]}y", "xbary"),
            // `$${` is a literal `${`
            ("$${x}", "${x}"),
            ("$$${x}", "$${x}"),
            ("a$${b}${'c'}", "a${b}c"),
        ];
        for (input, expected) in cases {
            assert_eq!(evaluate_interpolations(input, &resolver).unwrap(), expected, "{:?}", input);
            assert_eq!(evaluate_interpolations_with(input, &resolver, &STANDARD).unwrap(), expected, "{:?}", input);
            let template = Template::parse(input).unwrap();
            assert_eq!(template.source(), input);
            assert_eq!(template.evaluate(&resolver).unwrap(), expected, "{:?}", input);
            assert_eq!(template.evaluate_with(&resolver, &STANDARD).unwrap(), expected, "{:?}", input);
            assert_eq!(template.evaluate_rendered(&resolver, &STANDARD, |v| Ok(v.to_string())).unwrap(), expected, "{:?}", input);
        }
    }

    #[test]
    fn interpolation_from_file_cases() {
        const CASES: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/interpolator_cases.txt"));
        let resolver = MockResolver::new();
        eval_from_file(CASES, |src| evaluate_interpolations(src, &resolver));
        eval_from_file(CASES, |src| Template::parse(src)?.evaluate(&resolver));
    }

    /// The failure is located in the template, and still carries the
    /// underlying error.
    #[test]
    fn interpolation_evaluation_errors_say_which_expression_failed() {
        let err = evaluate_interpolations("${x} ${nope} ${x}", &MockResolver::new()).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "nope"), "{:?}", err);
        let location = err.location().unwrap();
        assert_eq!((location.offset, location.line, location.column), (7, 1, 8));
    }

    /// The coercion policy reaches template evaluation.
    #[test]
    fn interpolation_uses_the_given_coercions() {
        use crate::types::coerce::StrictCoercions;
        let template = Template::parse("${!0}").unwrap();
        assert_eq!(template.evaluate(&MockResolver::new()).unwrap(), "true");
        let err = template.evaluate_with(&MockResolver::new(), &StrictCoercions).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::NotCoercible { .. }), "{:?}", err);
        assert_eq!(err.location().unwrap().span(), 2..4);
        assert!(evaluate_interpolations_with("${!0}", &MockResolver::new(), &StrictCoercions).is_err());
    }

    mod deep {
        use super::*;
        use crate::types::expression::{Node, NodeKind};
        use std::sync::Arc;

        const DEPTH: usize = 100_000;
        const STACK: usize = 64 * 1024;

        /// Its members, indexes and calls all give back another of itself.
        struct Echo;

        impl Object for Echo {
            fn type_name(&self) -> &'static str {
                "echo"
            }
            fn get_member(&self, _: &str) -> Result<Value> {
                Ok(Value::Object(Rc::new(Echo)))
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
                (name == "o").then(|| Value::Object(Rc::new(Echo)))
            }
        }

        /// Builds nodes directly, to reach shapes and depths without a source to
        /// parse. Spans all cover the whole (made-up) source.
        struct Nodes(Vec<Node>);

        impl Nodes {
            fn push(&mut self, kind: NodeKind) -> NodeId {
                self.0.push(Node { kind, span: 0..1 });
                self.0.len() - 1
            }

            fn int(&mut self, i: i64) -> NodeId {
                self.push(NodeKind::Literal(Primitive::Int(i)))
            }

            fn finish(self) -> Expression {
                Expression::from_nodes(Arc::from("x"), self.0)
            }
        }

        /// `wrap` applied `DEPTH` times on top of `leaf`, each time to the result
        /// of the last.
        fn nested(leaf: impl FnOnce(&mut Nodes) -> NodeId, wrap: impl Fn(&mut Nodes, NodeId) -> NodeKind) -> Expression {
            let mut nodes = Nodes(Vec::new());
            let mut inner = leaf(&mut nodes);
            for _ in 0..DEPTH {
                let kind = wrap(&mut nodes, inner);
                inner = nodes.push(kind);
            }
            nodes.finish()
        }

        fn var(nodes: &mut Nodes) -> NodeId {
            nodes.push(NodeKind::Var("o".into()))
        }

        /// Each shape, and what it evaluates to.
        fn shapes() -> Vec<(&'static str, Expression, &'static str)> {
            use BinaryOp::*;
            let flat = |op: BinaryOp, operand: fn(&mut Nodes) -> NodeId| {
                let mut nodes = Nodes(Vec::new());
                let first = operand(&mut nodes);
                let rest = (0..DEPTH).map(|_| (op, 0..1, operand(&mut nodes))).collect();
                nodes.push(NodeKind::Binary { first, rest });
                nodes.finish()
            };
            vec![
                // ((((1))))
                ("parentheses", nested(|n| n.int(1), |_, inner| NodeKind::Group(inner)), "1"),
                // ----1
                ("negation", nested(|n| n.int(1), |_, operand| NodeKind::Unary { op: UnaryOp::Neg, operand }), "1"),
                // !!!!true
                ("not", nested(|n| n.push(NodeKind::Literal(Primitive::Bool(true))), |_, operand| NodeKind::Unary { op: UnaryOp::Not, operand }), "true"),
                // o.m.m.m.m
                ("member chain", nested(var, |_, object| NodeKind::Member { object, field: "m".into() }), "echo"),
                // o()()()()
                ("call chain", nested(var, |_, callee| NodeKind::Call { callee, args: Box::new([]) }), "echo"),
                // o(o(o(o(o))))
                ("nested call arguments", nested(var, |n, arg| NodeKind::Call { callee: var(n), args: Box::new([arg]) }), "echo"),
                // o[0][0][0][0]
                ("index chain", nested(var, |n, object| NodeKind::Index { object, index: n.int(0) }), "echo"),
                // (((1 + 1) + 1) + 1), without the parentheses' own nodes
                (
                    "left-nested +",
                    nested(
                        |n| n.int(1),
                        |n, first| NodeKind::Binary {
                            first,
                            rest: Box::new([(Add, 0..1, n.int(1))]),
                        },
                    ),
                    "100001",
                ),
                // 1 + (1 + (1 + 1))
                (
                    "right-nested +",
                    nested(
                        |n| n.int(1),
                        |n, right| NodeKind::Binary {
                            first: n.int(1),
                            rest: Box::new([(Add, 0..1, right)]),
                        },
                    ),
                    "100001",
                ),
                // ((f || f) || f) and so on, never settled early
                (
                    "left-nested ||",
                    nested(
                        |n| n.push(NodeKind::Literal(Primitive::Bool(false))),
                        |n, first| NodeKind::Binary {
                            first,
                            rest: Box::new([(Or, 0..1, n.push(NodeKind::Literal(Primitive::Bool(false))))]),
                        },
                    ),
                    "false",
                ),
                // 1 + 1 + 1 + 1, one node
                ("long + chain", flat(Add, |n| n.int(1)), "100001"),
                ("long && chain", flat(And, |n| n.push(NodeKind::Literal(Primitive::Bool(true)))), "true"),
                // 1 ^ 1 ^ 1 ^ 1
                (
                    "long ^ chain",
                    {
                        let mut nodes = Nodes(Vec::new());
                        let first = nodes.int(1);
                        let rest = (0..DEPTH).map(|_| (0..1, nodes.int(1))).collect();
                        nodes.push(NodeKind::Power { first, rest });
                        nodes.finish()
                    },
                    "1",
                ),
            ]
        }

        /// The native stack evaluation and disposal need does not grow with
        /// depth: a 64 KiB thread is enough, even in a debug build.
        #[test]
        fn deep_expressions_evaluate_and_drop_on_a_small_stack() {
            for (name, expr, expected) in shapes() {
                let result = std::thread::Builder::new()
                    .stack_size(STACK)
                    .spawn(move || {
                        let result = expr.evaluate(&Vars).map(|v| v.to_string()).map_err(|e| e.to_string());
                        // a clone shares the nodes, so only the last one frees them
                        let copy = expr.clone();
                        drop(expr);
                        drop(copy);
                        result
                    })
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| panic!("{}: the thread failed", name));
                assert_eq!(result.as_deref(), Ok(expected), "{}", name);
            }
        }
    }

    /// Records every name it is asked for, in order.
    struct Recording {
        lookups: std::cell::RefCell<Vec<String>>,
    }

    impl VariableResolver for Recording {
        fn resolve(&self, name: &str) -> Option<Value> {
            self.lookups.borrow_mut().push(name.to_string());
            match name {
                "t" => Some(Value::from(true)),
                "f" => Some(Value::from(false)),
                "n" => Some(Value::from(2i64)),
                "s" => Some(Value::from("k")),
                "xs" => Some(list::new(vec![Value::from(1i64), Value::from(2i64), Value::from(3i64)])),
                "d" => Some(dict::new([("k".to_string(), Value::from(1i64))].into_iter().collect())),
                "id" => Some(function::new(Rc::new(|args: &[Value], _: &Context| Ok(args.first().cloned().unwrap_or(Value::from(0i64)))))),
                // anything else stands for a number, named after itself
                other if other.starts_with('v') => Some(Value::from(other[1..].parse::<i64>().unwrap_or(0))),
                _ => None,
            }
        }
    }

    /// The result of `src`, rendered, and the names it looked up, in order.
    fn lookups(src: &str) -> (std::result::Result<String, String>, Vec<String>) {
        let resolver = Recording { lookups: Default::default() };
        let result = parser::parse_expression(src).unwrap().evaluate(&resolver).map(|v| v.to_string()).map_err(|e| e.kind().to_string());
        (result, resolver.lookups.into_inner())
    }

    /// Operands are evaluated left to right, then the operation is applied --
    /// including its type checks, which therefore come after every operand.
    #[test]
    fn operands_are_evaluated_left_to_right_before_the_operation() {
        let ok = |src: &str, value: &str, names: &[&str]| {
            assert_eq!(lookups(src), (Ok(value.to_string()), names.iter().map(|n| n.to_string()).collect()), "{}", src);
        };
        ok("v1 + v2 * v3 - v4", "3", &["v1", "v2", "v3", "v4"]);
        ok("v1 * v2 + v3 * v4", "14", &["v1", "v2", "v3", "v4"]);
        ok("-v1 - v2", "-3", &["v1", "v2"]);
        ok("!f == t", "true", &["f", "t"]);
        ok("[v1, v2, [v3]].length", "3", &["v1", "v2", "v3"]);
        ok("{s: v1, 'b': v2}[s]", "1", &["s", "v1", "v2", "s"]);
        ok("id(v1 + v2)", "3", &["id", "v1", "v2"]);
        ok("xs[n]", "3", &["xs", "n"]);
        ok("d[s]", "1", &["d", "s"]);
        ok("s.length", "1", &["s"]);
        // power: operands left to right, combined right to left: 2 ^ (3 ^ 2)
        ok("v2 ^ v3 ^ v2", "512", &["v2", "v3", "v2"]);
        ok("(v1 < v2) == (v3 > v4)", "false", &["v1", "v2", "v3", "v4"]);
    }

    /// Each of these used to fail before evaluating the later operands; now
    /// every operand is evaluated first, and the failure is the same.
    #[test]
    fn type_checks_follow_every_operand() {
        let err = |src: &str, message: &str, names: &[&str]| {
            assert_eq!(lookups(src), (Err(message.to_string()), names.iter().map(|n| n.to_string()).collect()), "{}", src);
        };
        // index: the target, then the index, then the checks
        err("n[v0]", "not indexable: number", &["n", "v0"]);
        err("n[missing]", "unable to resolve variable: \"missing\"", &["n", "missing"]);
        err("xs[t]", "not indexable: true", &["xs", "t"]);
        // dict: a key, then its value, then the key's check -- and the next key not at all
        err("{n: v1, s: v2}", "type mismatch: dict key must be a string", &["n", "v1"]);
        err("{s: v1, n: v2, s: v3}", "type mismatch: dict key must be a string", &["s", "v1", "n", "v2"]);
        // call: the callee, then the arguments, then the call
        err("n(v1, v2)", "variable is not callable", &["n", "v1", "v2"]);
        // binary: both sides, then the operator
        err("s - v1", "cannot use string as number", &["s", "v1"]);
        // an operand that fails stops everything after it
        err("v1 + missing + v2", "unable to resolve variable: \"missing\"", &["v1", "missing"]);
        err("id(v1, missing, v2)", "unable to resolve variable: \"missing\"", &["id", "v1", "missing"]);
    }

    /// A value overwritten by a later duplicate key is released as soon as it
    /// is replaced, not kept until the dictionary is complete.
    #[test]
    fn overwritten_dictionary_values_are_released_as_the_dictionary_is_built() {
        use std::cell::Cell;

        #[derive(Default)]
        struct Counts {
            live: Cell<usize>,
            peak: Cell<usize>,
        }
        struct Tracked(Rc<Counts>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.live.set(self.0.live.get() - 1);
            }
        }
        impl Object for Tracked {
            fn as_any(&self) -> &dyn Any {
                self
            }
            fn as_any_mut(&mut self) -> &mut dyn Any {
                self
            }
        }
        struct Making(Rc<Counts>);
        impl VariableResolver for Making {
            fn resolve(&self, _: &str) -> Option<Value> {
                let counts = &self.0;
                counts.live.set(counts.live.get() + 1);
                counts.peak.set(counts.peak.get().max(counts.live.get()));
                Some(Value::Object(Rc::new(Tracked(counts.clone()))))
            }
        }

        let src = format!("{{{}}}.length", vec!["'k': o"; 1000].join(", "));
        let counts = Rc::new(Counts::default());
        let value = parser::parse_expression(&src).unwrap().evaluate(&Making(counts.clone())).unwrap();
        assert_eq!(value, Value::from(1i64));
        // the one in the dictionary, and the one about to replace it
        assert_eq!(counts.peak.get(), 2);
        assert_eq!(counts.live.get(), 0);
    }

    /// `&&` and `||` evaluate their right side only when the left does not
    /// settle the result, and a skipped side looks nothing up.
    #[test]
    fn short_circuited_operands_look_nothing_up() {
        let ok = |src: &str, value: &str, names: &[&str]| {
            assert_eq!(lookups(src), (Ok(value.to_string()), names.iter().map(|n| n.to_string()).collect()), "{}", src);
        };
        ok("t || v1", "true", &["t"]);
        ok("f && v1", "false", &["f"]);
        ok("t || id(v1)[v2].x", "true", &["t"]);
        ok("f && {s: [v1]}", "false", &["f"]);
        ok("t || v1 || v2", "true", &["t"]);
        ok("f && v1 && v2", "false", &["f"]);
        // when the left does not settle it, the right is evaluated
        ok("f || v1", "true", &["f", "v1"]);
        ok("t && v0", "false", &["t", "v0"]);
        ok("f || f || t", "true", &["f", "f", "t"]);
        // `&&` binds tighter: `f && v1` is skipped as a whole, `v2` is not
        ok("f && v1 || v2", "true", &["f", "v2"]);
        ok("t || v1 && v2", "true", &["t"]);
        // a skipped operand inside a larger expression
        ok("[f && v1, v2].length", "2", &["f", "v2"]);
        ok("id(t || v1)", "true", &["id", "t"]);
    }

    /// The offset and text an error from `src` is located at, with its kind.
    fn located_at<'a>(src: &'a str, coercions: &dyn Coercions) -> (usize, &'a str, String) {
        let err = parser::parse_expression(src).unwrap().evaluate_with(&MockResolver::new(), coercions).unwrap_err();
        let location = err.location().unwrap_or_else(|| panic!("{:?}: no location in {:?}", src, err));
        // the evaluator locates each of its own errors once, so none has a cause
        assert_eq!(err.cause(), None, "{:?}", src);
        (location.offset, &src[location.span()], err.kind().to_string())
    }

    /// Errors point at the operation that failed: the operator token in a
    /// chain, or the whole lookup, call, unary operation or dictionary key.
    #[test]
    fn errors_are_located_at_the_operation_that_failed() {
        let cases: &[(&str, usize, &str, &str)] = &[
            // operator chains, at the operator token that failed
            ("x + 'a' - 1", 2, "+", "type mismatch: '+' expects numbers or strings"),
            ("1 - 2 // - here\n - 'a' - 3", 17, "-", "cannot use string as number"),
            ("1 < 'a'", 2, "<", "type mismatch: comparison requires two numbers or two strings"),
            ("1 + 9223372036854775807 + 1", 2, "+", "integer overflow in '+'"),
            ("1 + 2 * 9223372036854775807 * 1", 6, "*", "integer overflow in '*'"),
            ("x / 0", 2, "/", "divide by zero"),
            // `^` is right-associative: the right-hand pair is applied first
            ("2 ^ 'a' ^ 3", 8, "^", "cannot use string as number"),
            ("'a' ^ 2 ^ 3", 4, "^", "cannot use string as number"),
            ("'a' // ^\n ^ 2", 10, "^", "cannot use string as number"),
            // inside brackets and groups, still the operator
            ("[1, 2][(x + 'a')]", 10, "+", "type mismatch: '+' expects numbers or strings"),
            // lookups, calls and unary operations, as a whole
            ("x[0]", 0, "x[0]", "not indexable: number"),
            ("x(1)", 0, "x(1)", "variable is not callable"),
            ("1 + -'a'", 4, "-'a'", "cannot use string as number"),
            ("[1].nope", 0, "[1].nope", "unknown member 'nope' for type list"),
            // errors from host objects and functions, at the lookup or call
            ("global.a + global.nope", 11, "global.nope", "unable to resolve variable: \"nope\""),
            ("global[0] + global[5]", 12, "global[5]", "index out of bounds: 5 (len: 1)"),
            ("1 + add(1)", 4, "add(1)", "need 2 args"),
            ("hi + add(1, 'a')", 5, "add(1, 'a')", "cannot use string as number"),
            // a dictionary key that is not a string, at the key
            ("{'a': 1, x: 2}", 9, "x", "type mismatch: dict key must be a string"),
            // a variable that does not resolve
            ("[x,\n  nope]", 6, "nope", "unable to resolve variable: \"nope\""),
        ];
        for &(src, offset, text, kind) in cases {
            assert_eq!(located_at(src, &STANDARD), (offset, text, kind.to_string()), "{:?}", src);
        }
    }

    /// Both truth checks of `&&` and `||` belong to the operator.
    #[test]
    fn logical_operators_locate_truth_checks_at_the_operator() {
        use crate::types::coerce::StrictCoercions;
        let cases: &[(&str, usize)] = &[
            // the left side
            ("1 && true", 2),
            ("x || truth", 2),
            // the right side
            ("true && 1", 5),
            ("false || false || 1", 15),
            ("false || x && truth", 11),
        ];
        for &(src, offset) in cases {
            let (at, text, kind) = located_at(src, &StrictCoercions);
            assert_eq!((at, kind.as_str()), (offset, "cannot use number as bool"), "{:?}", src);
            assert!(text == "&&" || text == "||", "{:?}: {:?}", src, text);
        }
    }

    /// `evaluate_with` returns the evaluator's error itself, not a wrapper
    /// around its message.
    #[test]
    fn evaluate_returns_the_error_unwrapped() {
        let err = evaluate("1 +\n  nope", &MockResolver::new()).unwrap_err();
        assert_eq!(err.kind(), &ErrorKind::ResolveFailed("nope".into()));
        assert_eq!(err.to_string(), "unable to resolve variable: \"nope\" at line 2, column 3\n2 |   nope\n  |   ^^^^");
    }

    /// `(line, column, offset)` of the parse error for `input`.
    fn interpolation_failure(input: &str) -> (usize, usize, usize) {
        let err = evaluate_interpolations(input, &MockResolver::new()).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::Parse(_)), "expected a parse error, got: {:?}", err);
        let location = err.location().unwrap();
        (location.line, location.column, location.offset)
    }

    /// An interpolated expression starts mid-string, so its positions are
    /// offsets into the whole input the caller passed.
    #[test]
    fn interpolation_errors_point_into_the_original_input() {
        // ...........................0123456789012345678
        assert_eq!(interpolation_failure("aaaaaaaaaa ${1 + + }"), (1, 18, 17));
    }

    /// The shift is a byte offset, so the line has to be recounted rather than
    /// having the offset added to a column within the interpolation.
    #[test]
    fn interpolation_errors_survive_earlier_lines() {
        assert_eq!(interpolation_failure("line one\nline two ${1 + + }\n"), (2, 16, 24));
    }

    /// The offset accumulates across segments already consumed.
    #[test]
    fn interpolation_errors_account_for_earlier_segments() {
        // ...........................0123456789012345678
        assert_eq!(interpolation_failure("${1} and ${2 * * }"), (1, 16, 15));
    }

    /// The snippet shows the caller's line, not the slice being parsed.
    #[test]
    fn interpolation_errors_render_the_original_line() {
        let err = evaluate_interpolations("aaaaaaaaaa ${1 + + }", &MockResolver::new()).unwrap_err();
        assert_eq!(err.location().unwrap().snippet, "1 | aaaaaaaaaa ${1 + + }\n  |                  ^");
    }
}
