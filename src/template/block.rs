//! Flat control flow keeps parsing, execution, cloning and drop independent of block depth.
mod compile;

use super::*;
use crate::types::{
    dict::DictObject,
    error::{Error, ErrorKind},
    list::ListObject,
};
use std::any::Any;
use std::ops::Bound::{Excluded, Unbounded};
use std::rc::Rc;

/// Per-render budgets shared by all blocks. Both default to unlimited.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct EvalLimits {
    /// Total number of loop body executions, including empty bodies.
    pub max_iterations: Option<usize>,
    /// Total UTF-8 bytes appended, including literals.
    pub max_output_bytes: Option<usize>,
}

impl EvalLimits {
    /// Limit the number of loop body executions.
    pub fn with_max_iterations(mut self, n: usize) -> Self {
        self.max_iterations = Some(n);
        self
    }
    /// Limit output size. Each interpolation is rendered in full before checking its size.
    pub fn with_max_output_bytes(mut self, n: usize) -> Self {
        self.max_output_bytes = Some(n);
        self
    }
}

/// A compiled text template with conditionals and scoped iteration.
///
/// ```
/// use simple_expressions::{evaluator::VariableResolver,template::BlockTemplate,types::{list,value::Value}};
/// struct Vars;
/// impl VariableResolver for Vars {
///     fn resolve(&self,name:&str)->Option<Value> {
///         (name=="models").then(|| list::new(vec!["alpha".into(),"beta".into()]))
///     }
/// }
/// let t = BlockTemplate::parse("{% for m in models %}\nmodel = ${m}\n{% endfor %}\n")?;
/// assert_eq!(t.references().map(|r|r.root()).collect::<Vec<_>>(), ["models"]);
/// assert_eq!(t.evaluate(&Vars)?, "model = alpha\nmodel = beta\n");
/// # Ok::<(),simple_expressions::types::error::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct BlockTemplate {
    source: Arc<str>,
    code: Arc<[Op]>,
    limits: EvalLimits,
}

#[derive(Debug)]
enum Op {
    Text(Range<usize>),
    Escape(Range<usize>),
    Print(Expression, Range<usize>),
    Test(Expression, usize),
    Jump(usize),
    For { names: Vec<String>, expr: Expression, end: usize },
    Next(usize),
}

impl Op {
    fn expression(&self) -> Option<&Expression> {
        match self {
            Self::Print(expr, _) | Self::Test(expr, _) | Self::For { expr, .. } => Some(expr),
            _ => None,
        }
    }
}

// Both inspection and execution see the innermost binding first.
struct Scopes<'a, T>(Vec<(&'a [String], Vec<T>)>);
impl<T> Scopes<'_, T> {
    fn get(&self, name: &str) -> Option<&T> {
        self.0.iter().rev().find_map(|(names, values)| names.iter().position(|n| n == name).map(|i| &values[i]))
    }
}

struct Scoped<'a, R> {
    host: &'a R,
    scopes: Scopes<'a, Value>,
    loops: Vec<Cursor>,
}

impl<'a, R> Scoped<'a, R> {
    fn begin_loop(&mut self, names: &'a [String], source: Value) -> Result<()> {
        self.loops.push(Cursor::new(source, names.len())?);
        self.scopes.0.push((names, Vec::new()));
        Ok(())
    }

    fn advance(&mut self) -> bool {
        let (names, values) = self.scopes.0.last_mut().unwrap();
        self.loops.last_mut().unwrap().advance(values, names.len())
    }

    fn end_loop(&mut self) {
        // Release the bindings before the collection that owns the items.
        self.scopes.0.pop();
        self.loops.pop();
    }
}

impl<R> Drop for Scoped<'_, R> {
    fn drop(&mut self) {
        // On early return, unwind just as if we had reached each endfor.
        // A host object's destructor can observe whether outer items live on.
        while !self.loops.is_empty() {
            self.end_loop();
        }
    }
}

impl<R: VariableResolver> VariableResolver for Scoped<'_, R> {
    fn resolve(&self, name: &str) -> Option<Value> {
        self.scopes.get(name).cloned().or_else(|| self.host.resolve(name))
    }
}

// Keep the collection alive without copying its contents, even if the
// iteration budget stops execution after just one item.
enum Cursor {
    List(Rc<ListObject>, usize),
    Dict(Rc<DictObject>, Option<String>),
}
impl Cursor {
    fn new(value: Value, count: usize) -> Result<Self> {
        let kind = value.type_name();
        if let Value::Object(obj) = value {
            let obj: Rc<dyn Any> = obj;
            match obj.downcast::<ListObject>() {
                Ok(list) => return Ok(Self::List(list, 0)),
                Err(obj) => {
                    if let Ok(dict) = obj.downcast::<DictObject>() {
                        if count != 2 {
                            return Err(ErrorKind::NotIterable("a dictionary with one name; use two names, keys() or values()".into()).into());
                        }
                        return Ok(Self::Dict(dict, None));
                    }
                }
            }
        }
        Err(ErrorKind::NotIterable(format!("a {kind}")).into())
    }

    fn advance(&mut self, values: &mut Vec<Value>, count: usize) -> bool {
        values.clear();
        match self {
            Self::List(list, i) => {
                let Some(item) = list.items().get(*i) else { return false };
                if count == 2 {
                    values.push(Value::from(*i as i64));
                }
                values.push(item.clone());
                *i += 1;
            }
            Self::Dict(dict, last) => {
                let start = last.as_ref().map_or(Unbounded, Excluded);
                let Some((key, value)) = dict.entries().range::<String, _>((start, Unbounded)).next() else { return false };
                *last = Some(key.clone());
                values.push(Value::from(key.clone()));
                values.push(value.clone());
            }
        }
        true
    }
}

impl BlockTemplate {
    /// Compile every branch with default nesting limits.
    pub fn parse(input: &str) -> Result<Self> {
        Self::parse_with(input, &parser::ParseOptions::default())
    }
    /// Compile with separate expression and block nesting limits.
    pub fn parse_with(input: &str, options: &parser::ParseOptions) -> Result<Self> {
        let source = Arc::from(input);
        let code = compile::compile(&source, options)?.into();
        Ok(Self { source, code, limits: EvalLimits::default() })
    }
    /// Replace the evaluation budgets without recompiling.
    pub fn with_limits(mut self, limits: EvalLimits) -> Self {
        self.limits = limits;
        self
    }
    /// The original template, including comments and escapes.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// Free reads in source order across all branches, before any lookups.
    pub fn references(&self) -> impl Iterator<Item = Reference<'_>> {
        let mut scopes = Scopes(Vec::new());
        let mut refs = Vec::new();
        for op in self.code.iter() {
            if let Some(expr) = op.expression() {
                refs.extend(expr.references().filter(|r| scopes.get(r.root()).is_none()));
            }
            match op {
                Op::For { names, .. } => scopes.0.push((names, vec![(); names.len()])),
                Op::Next(_) => {
                    scopes.0.pop();
                }
                _ => {}
            }
        }
        refs.into_iter()
    }
    /// Whole-source byte ranges of all calls, including calls on local values.
    pub fn calls(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.code.iter().filter_map(Op::expression).flat_map(Expression::calls)
    }
    /// Render using standard coercions and Display.
    pub fn evaluate<R: VariableResolver>(&self, resolver: &R) -> Result<String> {
        self.evaluate_with(resolver, &STANDARD)
    }
    /// Use host coercions for expressions and predicates.
    pub fn evaluate_with<R: VariableResolver>(&self, resolver: &R, coercions: &dyn Coercions) -> Result<String> {
        self.evaluate_rendered(resolver, coercions, |v| Ok(v.to_string()))
    }
    /// Render each executed interpolation once per visit. Errors identify the
    /// source span, without an iteration number. On failure, active loops
    /// release their bindings and then their collections, innermost first.
    pub fn evaluate_rendered<R: VariableResolver>(&self, resolver: &R, coercions: &dyn Coercions, mut render: impl FnMut(&Value) -> Result<String>) -> Result<String> {
        let mut vars = Scoped {
            host: resolver,
            scopes: Scopes(Vec::new()),
            loops: Vec::new(),
        };
        let mut iterations = 0;
        let mut out = String::new();
        let mut append = |text: &str, span: &Range<usize>| -> Result<()> {
            if self.limits.max_output_bytes.is_some_and(|max| text.len() > max - out.len()) {
                return Err(Error::from(ErrorKind::LimitExceeded("output bytes")).located(&self.source, span.clone()));
            }
            out.push_str(text);
            Ok(())
        };
        let mut pc = 0;
        while let Some(op) = self.code.get(pc) {
            let mut next = pc + 1;
            match op {
                Op::Text(span) => append(&self.source[span.clone()], span)?,
                Op::Escape(span) => {
                    let text = &self.source[span.clone()];
                    append(text.strip_prefix('$').unwrap_or(&text[..2]), span)?;
                }
                Op::Print(expr, span) => {
                    let value = expr.evaluate_with(&vars, coercions)?;
                    let text = render(&value).map_err(|e| e.located(&self.source, span.clone()))?;
                    append(&text, span)?;
                }
                Op::Test(expr, target) => {
                    let value = expr.evaluate_with(&vars, coercions)?;
                    if !coercions.to_bool(&value).map_err(|e| e.located(&self.source, expr.span()))? {
                        next = *target;
                    }
                }
                Op::Jump(target) => next = *target,
                Op::For { .. } | Op::Next(_) => {
                    let start = if let Op::Next(start) = op { *start } else { pc };
                    let Op::For { names, expr, end } = &self.code[start] else { unreachable!() };
                    if pc == start {
                        let source = expr.evaluate_with(&vars, coercions)?;
                        vars.begin_loop(names, source).map_err(|e| e.located(&self.source, expr.span()))?;
                    }
                    if vars.advance() {
                        if self.limits.max_iterations == Some(iterations) {
                            return Err(Error::from(ErrorKind::LimitExceeded("iteration")).located(&self.source, expr.span()));
                        }
                        iterations += 1;
                        next = start + 1;
                    } else {
                        vars.end_loop();
                        next = *end;
                    }
                }
            }
            pc = next;
        }
        Ok(out)
    }
}
