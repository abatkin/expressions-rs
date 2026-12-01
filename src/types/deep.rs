//! Dropping, comparing and displaying built-in lists and dictionaries without
//! recursing, so values nested however deeply need only a small, fixed amount
//! of native stack.
//!
//! Each walk recognises [`ListObject`] and [`DictObject`] by downcasting and
//! keeps its own work on the heap. Any other object is handed its own `Drop`,
//! `equals` or `as_string`, which use whatever stack they use: the guarantee
//! covers built-in lists and dictionaries only.
//!
//! What a host object can observe is kept exactly as it was when each type
//! did its own work recursively: which operand receives `equals`, the order of
//! the calls, where a comparison stops, and whether `as_string` or `display`
//! renders an object.

use std::cell::RefCell;
use std::fmt::Write;

use crate::types::dict::DictObject;
use crate::types::list::ListObject;
use crate::types::primitive::Primitive;
use crate::types::value::Value;

// Dropping

thread_local! {
    /// Children of lists and dictionaries freed on this thread, waiting to be
    /// dropped. `None` when no drop loop is running.
    static PENDING: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
}

/// Drop `children`, the contents of a list or dictionary being dropped.
///
/// If a drop loop is already running on this thread, further up the stack,
/// they join its queue and this returns at once. Otherwise this call becomes
/// the loop, dropping values off the queue until it is empty. A list or
/// dictionary freed along the way queues its own children rather than dropping
/// them, so however deeply values nest, the native stack does not grow.
pub(crate) fn release(children: impl IntoIterator<Item = Value>) {
    let mut children = children.into_iter().peekable();
    if children.peek().is_none() {
        return;
    }
    // `Some(true)`: this call starts the loop. If the queue is unavailable,
    // as during thread shutdown, the children are dropped with the closure,
    // recursively.
    let starts_loop = PENDING.try_with(move |pending| {
        let Ok(mut pending) = pending.try_borrow_mut() else {
            return false;
        };
        match pending.as_mut() {
            Some(queue) => {
                queue.extend(children);
                false
            }
            None => {
                *pending = Some(children.collect());
                true
            }
        }
    });
    if starts_loop != Ok(true) {
        return;
    }

    // Ends the loop however it is left, so a panic in a host object's `Drop`
    // does not leave the queue claimed by a loop that has gone.
    struct Loop;
    impl Drop for Loop {
        fn drop(&mut self) {
            let rest = PENDING.try_with(|pending| pending.borrow_mut().take()).ok().flatten();
            // Dropped once the queue is free, each list in it starting a loop
            // of its own.
            drop(rest);
        }
    }
    let _loop = Loop;
    // The queue's borrow ends before the value is dropped, since dropping it
    // may add to the queue.
    while let Some(value) = PENDING.try_with(|pending| pending.borrow_mut().as_mut().and_then(Vec::pop)).ok().flatten() {
        drop(value);
    }
}

// Equality

enum Compare<'a> {
    Values(&'a Value, &'a Value),
    Keys(&'a str, &'a str),
}

/// Pending comparisons, the next on top.
#[derive(Default)]
struct Comparisons<'a> {
    stack: Vec<Compare<'a>>,
}

impl<'a> Comparisons<'a> {
    /// Queue the elements of two lists, if they are the same length. Pushed in
    /// reverse, so they are compared in order.
    fn lists(&mut self, a: &'a ListObject, b: &'a ListObject) -> bool {
        let (a, b) = (a.items(), b.items());
        if a.len() != b.len() {
            return false;
        }
        self.stack.extend(a.iter().zip(b).rev().map(|(a, b)| Compare::Values(a, b)));
        true
    }

    /// Queue the entries of two dictionaries, if they are the same size: each
    /// key, then its value, in key order.
    fn dicts(&mut self, a: &'a DictObject, b: &'a DictObject) -> bool {
        let (a, b) = (a.entries(), b.entries());
        if a.len() != b.len() {
            return false;
        }
        for ((ka, va), (kb, vb)) in a.iter().zip(b).rev() {
            self.stack.push(Compare::Values(va, vb));
            self.stack.push(Compare::Keys(ka, kb));
        }
        true
    }

    /// Compare `a` with `b` as `Value::eq` does: an object on the left decides,
    /// otherwise one on the right. A built-in list or dictionary on either side
    /// queues its children instead of comparing them; any other object is
    /// asked with `equals`.
    fn step(&mut self, a: &'a Value, b: &'a Value) -> bool {
        let (obj, other) = match (a, b) {
            (Value::Primitive(p1), Value::Primitive(p2)) => return p1 == p2,
            (Value::Object(obj), other) => (obj, other),
            (other, Value::Object(obj)) => (obj, other),
        };
        if let Some(list) = obj.as_any().downcast_ref::<ListObject>() {
            match as_object::<ListObject>(other) {
                Some(other) => self.lists(list, other),
                None => false,
            }
        } else if let Some(dict) = obj.as_any().downcast_ref::<DictObject>() {
            match as_object::<DictObject>(other) {
                Some(other) => self.dicts(dict, other),
                None => false,
            }
        } else {
            obj.equals(other)
        }
    }

    /// Run the queued comparisons, stopping at the first that fails.
    fn run(mut self) -> bool {
        while let Some(next) = self.stack.pop() {
            let equal = match next {
                Compare::Values(a, b) => self.step(a, b),
                Compare::Keys(a, b) => a == b,
            };
            if !equal {
                return false;
            }
        }
        true
    }
}

fn as_object<T: 'static>(value: &Value) -> Option<&T> {
    match value {
        Value::Object(obj) => obj.as_any().downcast_ref::<T>(),
        Value::Primitive(_) => None,
    }
}

/// `a == b`, through any depth of lists and dictionaries.
pub(crate) fn equal(a: &Value, b: &Value) -> bool {
    let mut comparisons = Comparisons::default();
    comparisons.step(a, b) && comparisons.run()
}

pub(crate) fn lists_equal(a: &ListObject, b: &ListObject) -> bool {
    let mut comparisons = Comparisons::default();
    comparisons.lists(a, b) && comparisons.run()
}

pub(crate) fn dicts_equal(a: &DictObject, b: &DictObject) -> bool {
    let mut comparisons = Comparisons::default();
    comparisons.dicts(a, b) && comparisons.run()
}

// Display

enum Piece<'a> {
    Value(&'a Value),
    Text(&'a str),
}

/// Pending output, the next on top, all written to one buffer.
struct Renderer<'a> {
    out: String,
    stack: Vec<Piece<'a>>,
}

impl<'a> Renderer<'a> {
    fn new() -> Self {
        Renderer { out: String::new(), stack: Vec::new() }
    }

    /// `[a, b]`: the bracket now, the rest queued in reverse.
    fn list(&mut self, list: &'a ListObject) {
        self.out.push('[');
        self.stack.push(Piece::Text("]"));
        for (i, item) in list.items().iter().enumerate().rev() {
            self.stack.push(Piece::Value(item));
            if i > 0 {
                self.stack.push(Piece::Text(", "));
            }
        }
    }

    /// `{k: v, k2: v2}`, in key order.
    fn dict(&mut self, dict: &'a DictObject) {
        self.out.push('{');
        self.stack.push(Piece::Text("}"));
        for (i, (key, value)) in dict.entries().iter().enumerate().rev() {
            self.stack.push(Piece::Value(value));
            self.stack.push(Piece::Text(": "));
            self.stack.push(Piece::Text(key));
            if i > 0 {
                self.stack.push(Piece::Text(", "));
            }
        }
    }

    /// Render `value` as `Value::as_str_lossy` does: an object by its
    /// `as_string`, falling back to its `display`.
    fn value(&mut self, value: &'a Value) {
        match value {
            Value::Primitive(Primitive::Str(s)) => self.out.push_str(s),
            Value::Primitive(Primitive::Int(i)) => write!(self.out, "{}", i).expect("writing to a String"),
            Value::Primitive(Primitive::Float(f)) => write!(self.out, "{}", f).expect("writing to a String"),
            Value::Primitive(Primitive::Bool(b)) => write!(self.out, "{}", b).expect("writing to a String"),
            Value::Object(obj) => {
                if let Some(list) = obj.as_any().downcast_ref::<ListObject>() {
                    self.list(list);
                } else if let Some(dict) = obj.as_any().downcast_ref::<DictObject>() {
                    self.dict(dict);
                } else {
                    let text = obj.as_string().unwrap_or_else(|| obj.display());
                    self.out.push_str(&text);
                }
            }
        }
    }

    fn finish(mut self) -> String {
        while let Some(next) = self.stack.pop() {
            match next {
                Piece::Value(value) => self.value(value),
                Piece::Text(text) => self.out.push_str(text),
            }
        }
        self.out
    }
}

pub(crate) fn render_list(list: &ListObject) -> String {
    let mut renderer = Renderer::new();
    renderer.list(list);
    renderer.finish()
}

pub(crate) fn render_dict(dict: &DictObject) -> String {
    let mut renderer = Renderer::new();
    renderer.dict(dict);
    renderer.finish()
}
