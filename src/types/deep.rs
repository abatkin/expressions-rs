//! Dropping, comparing and displaying built-in lists and dictionaries without
//! recursing, so values nested however deeply need only a small, fixed amount
//! of native stack.
//!
//! Each walk recognises [`ListObject`] and [`DictObject`] by their concrete
//! type, not by what a host's `as_any` returns, and keeps its own work on the
//! heap. Any other object is handed its own `Drop`,
//! `equals` or `as_string`, which use whatever stack they use: the guarantee
//! covers built-in lists and dictionaries only.
//!
//! What a host object can observe is kept as it was when each type did its
//! own work recursively: which operand receives `equals`, the order of the
//! calls, where a comparison stops, whether `as_string` or `display` renders
//! an object, and the order the elements of built-in lists and dictionaries
//! are dropped in. That order has one limit, described at [`release`].

use std::any::Any;
use std::cell::RefCell;
use std::collections::btree_map;
use std::fmt::Write;
use std::iter::Zip;
use std::mem::ManuallyDrop;
use std::slice;

use crate::types::dict::DictObject;
use crate::types::list::ListObject;
use crate::types::object::Object;
use crate::types::primitive::Primitive;
use crate::types::value::Value;

// Dropping

thread_local! {
    /// Children of lists and dictionaries freed on this thread, waiting to be
    /// dropped. `None` when no drop loop is running.
    ///
    /// It needs no destructor, so it is still there while other thread-locals
    /// are destroyed at thread exit, including any of the host's holding deep
    /// values. Nothing is left in it to leak: the loop always leaves it `None`.
    static PENDING: ManuallyDrop<RefCell<Option<Vec<Value>>>> = const { ManuallyDrop::new(RefCell::new(None)) };
}

/// Drop `children`, the contents of a list or dictionary being dropped.
///
/// If a drop loop is already running on this thread, further up the stack,
/// they join its queue and this returns at once. Otherwise this call becomes
/// the loop, dropping values off the queue until it is empty. A list or
/// dictionary freed along the way queues its own children rather than dropping
/// them, so however deeply values nest, the native stack does not grow.
///
/// Values are dropped in the order recursive drops would use, which host
/// objects' destructors can observe: each list's elements first to last, and
/// everything inside an element before the next element. The queue is a stack
/// whose top is dropped next. Children join it in order, and once the value
/// that released them is gone, they are reversed so the first is on top.
///
/// The limit is a built-in list or dictionary owned by a host object that is
/// itself dropped while a loop is running, as an element of another built-in
/// list or dictionary. The inner list's elements wait in the queue until the
/// host object is gone, so they are dropped after the host's own `Drop` and
/// its other fields, even those that come after the list. Dropping them at
/// once would bring back recursion through host objects. A host object
/// dropped outside any loop starts one for each list it releases, which
/// finishes before its next field is dropped.
pub(crate) fn release(children: impl IntoIterator<Item = Value>) {
    let mut children = children.into_iter().peekable();
    if children.peek().is_none() {
        return;
    }
    // `Some(true)`: this call starts the loop. On targets whose thread-locals
    // can be unavailable even without a destructor, the children are then
    // dropped with the closure, recursively.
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
                let mut queue: Vec<Value> = children.collect();
                queue.reverse();
                *pending = Some(queue);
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
    while let Some((value, len)) = PENDING.try_with(|pending| pending.borrow_mut().as_mut().and_then(|queue| queue.pop().map(|value| (value, queue.len())))).ok().flatten() {
        drop(value);
        // what dropping it released, put first on top
        let _ = PENDING.try_with(|pending| {
            if let Some(queue) = pending.borrow_mut().as_mut() {
                queue[len..].reverse();
            }
        });
    }
}

// Equality

/// Concrete type `T`, if `obj` is one. Asks the object itself rather than its
/// `as_any`, which a host may implement to return something else.
fn concrete<T: 'static>(obj: &dyn Object) -> Option<&T> {
    (obj as &dyn Any).downcast_ref::<T>()
}

/// Two lists or dictionaries being compared, one pair of children at a time.
enum Frame<'a> {
    Lists(Zip<slice::Iter<'a, Value>, slice::Iter<'a, Value>>),
    Dicts(Zip<btree_map::Iter<'a, String, Value>, btree_map::Iter<'a, String, Value>>),
}

/// The lists and dictionaries being compared, innermost on top. It holds one
/// frame per level of nesting, however long the lists are.
#[derive(Default)]
struct Comparisons<'a> {
    stack: Vec<Frame<'a>>,
}

impl<'a> Comparisons<'a> {
    /// Start comparing the elements of two lists, in order, if they are the
    /// same length.
    fn lists(&mut self, a: &'a ListObject, b: &'a ListObject) -> bool {
        let (a, b) = (a.items(), b.items());
        if a.len() != b.len() {
            return false;
        }
        self.stack.push(Frame::Lists(a.iter().zip(b)));
        true
    }

    /// Start comparing the entries of two dictionaries, if they are the same
    /// size: each key, then its value, in key order.
    fn dicts(&mut self, a: &'a DictObject, b: &'a DictObject) -> bool {
        let (a, b) = (a.entries(), b.entries());
        if a.len() != b.len() {
            return false;
        }
        self.stack.push(Frame::Dicts(a.iter().zip(b)));
        true
    }

    /// Compare `a` with `b` as `Value::eq` does: an object on the left decides,
    /// otherwise one on the right. If that object is a built-in list or
    /// dictionary, its children are compared next, as its `equals` would;
    /// any other object is asked with `equals`.
    fn step(&mut self, a: &'a Value, b: &'a Value) -> bool {
        let (obj, other) = match (a, b) {
            (Value::Primitive(p1), Value::Primitive(p2)) => return p1 == p2,
            (Value::Object(obj), other) => (obj, other),
            (other, Value::Object(obj)) => (obj, other),
        };
        if let Some(list) = concrete::<ListObject>(&**obj) {
            match as_object::<ListObject>(other) {
                Some(other) => self.lists(list, other),
                None => false,
            }
        } else if let Some(dict) = concrete::<DictObject>(&**obj) {
            match as_object::<DictObject>(other) {
                Some(other) => self.dicts(dict, other),
                None => false,
            }
        } else {
            obj.equals(other)
        }
    }

    /// Compare the remaining children, depth first, stopping at the first
    /// mismatch.
    fn run(mut self) -> bool {
        while let Some(frame) = self.stack.last_mut() {
            let next = match frame {
                Frame::Lists(pairs) => pairs.next(),
                Frame::Dicts(pairs) => match pairs.next() {
                    Some(((ka, _), (kb, _))) if ka != kb => return false,
                    Some(((_, va), (_, vb))) => Some((va, vb)),
                    None => None,
                },
            };
            match next {
                Some((a, b)) => {
                    if !self.step(a, b) {
                        return false;
                    }
                }
                None => {
                    self.stack.pop();
                }
            }
        }
        true
    }
}

/// `value` as `T`, if its `as_any` returns one. This is how the built-in types'
/// `equals` has always recognised the other operand, and how
/// [`Value::as_list`] and [`Value::as_dict`] recognise theirs.
pub(crate) fn as_object<T: 'static>(value: &Value) -> Option<&T> {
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
                if let Some(list) = concrete::<ListObject>(&**obj) {
                    self.list(list);
                } else if let Some(dict) = concrete::<DictObject>(&**obj) {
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
