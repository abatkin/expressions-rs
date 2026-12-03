//! Dropping, comparing and displaying deeply nested list and dictionary values
//! need only a small, fixed amount of native stack. Each deep value is built by
//! evaluating a small expression over and over, its resolver giving back the
//! previous result as `prev`, and is then used on a 64 KiB thread, which in a
//! debug build is far less than recursing per level would need.

use std::any::Any;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use simple_expressions::evaluator::VariableResolver;
use simple_expressions::template::Template;
use simple_expressions::types::coerce::Context;
use simple_expressions::types::expression::Expression;
use simple_expressions::types::object::Object;
use simple_expressions::types::value::Value;
use simple_expressions::types::{dict, function, list};

const SMALL: usize = 64 * 1024;
const DEPTH: usize = 100_000;

fn on_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(SMALL).spawn(f).unwrap().join().expect("the thread failed")
}

/// Holds a value, and does nothing else with it.
struct Holder(#[allow(dead_code)] Value);

impl Object for Holder {
    fn type_name(&self) -> &'static str {
        "holder"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// `prev`, the previous result, plus a few fixed values.
struct Vars {
    prev: Value,
    other: Value,
}

impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            "prev" => Some(self.prev.clone()),
            "other" => Some(self.other.clone()),
            "nan" => Some(Value::from(f64::NAN)),
            "f" => Some(function::new(Rc::new(|_: &[Value], _: &Context| Ok(Value::from(1i64))))),
            "hold" => Some(function::method1(|v: &Value, _: &Context| Ok(Value::Object(Rc::new(Holder(v.clone())))))),
            _ => None,
        }
    }
}

fn vars(prev: Value) -> Vars {
    Vars { prev, other: Value::from(0i64) }
}

/// `src` evaluated `depth` times, starting from `prev` as `seed`, calling
/// `each` with every result.
fn build_with(seed: Value, src: &str, depth: usize, mut each: impl FnMut(usize, &Value)) -> Value {
    let expr = Expression::parse(src).unwrap();
    let mut prev = seed;
    for level in 1..=depth {
        prev = expr.evaluate(&vars(prev)).unwrap();
        each(level, &prev);
    }
    prev
}

fn build(seed: Value, src: &str, depth: usize) -> Value {
    build_with(seed, src, depth, |_, _| {})
}

/// `[[...[1]...]]`, `depth` levels deep.
fn deep_list(depth: usize) -> Value {
    build(Value::from(1i64), "[prev]", depth)
}

/// `{a: {a: ...{a: 1}...}}`, `depth` levels deep.
fn deep_dict(depth: usize) -> Value {
    build(Value::from(1i64), "{'a': prev}", depth)
}

fn list_text(depth: usize) -> String {
    format!("{}1{}", "[".repeat(depth), "]".repeat(depth))
}

fn dict_text(depth: usize) -> String {
    format!("{}1{}", "{a: ".repeat(depth), "}".repeat(depth))
}

/// The expression that adds a level, a deep value built with it, and how that
/// value displays.
type Shape = (&'static str, fn(usize) -> Value, fn(usize) -> String);

fn shapes() -> [Shape; 2] {
    [("[prev]", deep_list, list_text), ("{'a': prev}", deep_dict, dict_text)]
}

fn rc(value: &Value) -> &Rc<dyn Object> {
    match value {
        Value::Object(obj) => obj,
        Value::Primitive(_) => panic!("not an object: {:?}", value),
    }
}

#[test]
fn deep_values_drop_on_a_small_stack() {
    on_stack(|| {
        for (_, build, _) in shapes() {
            drop(build(DEPTH));
        }
    });
}

#[test]
fn deep_values_drop_with_weak_references_at_many_levels() {
    on_stack(|| {
        for src in ["[prev]", "{'a': prev}"] {
            let mut weaks: Vec<Weak<dyn Object>> = Vec::new();
            let value = build_with(Value::from(1i64), src, DEPTH, |level, v| {
                if level % 1_000 == 0 {
                    weaks.push(Rc::downgrade(rc(v)));
                }
            });
            assert!(weaks.iter().all(|w| w.upgrade().is_some()), "{}", src);
            drop(value);
            assert!(weaks.iter().all(|w| w.upgrade().is_none()), "{}", src);
        }
    });
}

#[test]
fn deep_values_drop_while_a_child_is_shared() {
    on_stack(|| {
        for (name, build, text) in shapes() {
            let half = DEPTH / 2;
            let mut shared = None;
            let value = build_with(Value::from(1i64), name, DEPTH, |level, v| {
                if level == half {
                    shared = Some(v.clone());
                }
            });
            let shared = shared.unwrap();
            drop(value);
            // whole, and only it holds itself now
            assert_eq!(Rc::strong_count(rc(&shared)), 1, "{}", name);
            assert_eq!(shared.to_string(), text(half), "{}", name);
            assert!(shared == build(half), "{}", name);
            drop(shared);
        }
    });
}

#[test]
fn values_nested_through_closures_drop_on_a_small_stack() {
    on_stack(|| {
        // list -> `get` -> list -> `get` ...
        drop(build(list::new(vec![]), "[prev.get]", DEPTH));
        drop(build(list::new(vec![]), "[prev.contains]", DEPTH));
        drop(build(list::new(vec![]), "[prev.join]", DEPTH));
        // dict -> `get` -> dict -> `get` ...
        drop(build(dict::new(BTreeMap::new()), "{'a': prev.get}", DEPTH));
        drop(build(dict::new(BTreeMap::new()), "{'a': prev.contains}", DEPTH));
        drop(build(dict::new(BTreeMap::new()), "{'a': prev.values}", DEPTH));
    });
}

#[test]
fn values_nested_through_host_objects_drop_on_a_small_stack() {
    on_stack(|| {
        drop(build(Value::from(1i64), "hold([prev])", DEPTH));
        drop(build(Value::from(1i64), "[hold(prev)]", DEPTH));
        drop(build(Value::from(1i64), "hold({'a': prev})", DEPTH));
    });
}

#[test]
fn members_keep_working_after_their_list_or_dictionary_is_dropped() {
    let cx = Context::default();
    let items = list::new(vec![list::new(vec![Value::from(1i64)]), list::new(vec![Value::from(2i64)])]);
    let (get, contains, join) = (items.get_member("get").unwrap(), items.get_member("contains").unwrap(), items.get_member("join").unwrap());
    drop(items);
    assert_eq!(rc(&get).call(&[Value::from(1i64), Value::from(0i64)], &cx).unwrap().to_string(), "[2]");
    assert_eq!(rc(&contains).call(&[list::new(vec![Value::from(1i64)])], &cx).unwrap(), Value::from(true));
    assert_eq!(rc(&join).call(&[Value::from("|")], &cx).unwrap().to_string(), "[1]|[2]");

    let map = dict::new(BTreeMap::from([("a".to_string(), list::new(vec![Value::from(1i64)]))]));
    let (get, contains, values) = (map.get_member("get").unwrap(), map.get_member("contains").unwrap(), map.get_member("values").unwrap());
    drop(map);
    assert_eq!(rc(&get).call(&[Value::from("a"), Value::from(0i64)], &cx).unwrap().to_string(), "[1]");
    assert_eq!(rc(&contains).call(&[Value::from("a")], &cx).unwrap(), Value::from(true));
    assert_eq!(rc(&values).call(&[], &cx).unwrap().to_string(), "[[1]]");
}

#[test]
fn deep_values_compare_on_a_small_stack() {
    on_stack(|| {
        for (name, build, _) in shapes() {
            let (a, b) = (build(DEPTH), build(DEPTH));
            assert!(a == b, "{}", name);
            assert!(!(a != b), "{}", name);
            assert!(a != build(DEPTH - 1), "{}", name);

            let eq = Expression::parse("prev == other").unwrap();
            let ne = Expression::parse("prev != other").unwrap();
            let both = Vars { prev: a.clone(), other: b.clone() };
            assert_eq!(eq.evaluate(&both).unwrap(), Value::from(true), "{}", name);
            assert_eq!(ne.evaluate(&both).unwrap(), Value::from(false), "{}", name);
            let same = vars(a.clone());
            assert_eq!(Expression::parse("prev == prev").unwrap().evaluate(&same).unwrap(), Value::from(true), "{}", name);
        }

        // differing only at the bottom
        let a = build(Value::from(1i64), "[prev]", DEPTH);
        let b = build(Value::from(2i64), "[prev]", DEPTH);
        assert!(a != b);
        let a = build(Value::from(1i64), "{'a': prev}", DEPTH);
        let b = build(Value::from(1i64), "{'b': prev}", DEPTH);
        assert!(a != b);
    });
}

#[test]
fn the_object_methods_compare_and_display_on_a_small_stack() {
    on_stack(|| {
        for (name, build, text) in shapes() {
            let (a, b) = (build(DEPTH), build(DEPTH));
            assert!(rc(&a).equals(&b), "{}", name);
            assert_eq!(rc(&a).as_string(), Some(text(DEPTH)), "{}", name);
            assert_eq!(rc(&a).display(), text(DEPTH), "{}", name);
        }
    });
}

#[test]
fn nan_and_functions_are_still_unequal_to_themselves() {
    on_stack(|| {
        let v = vars(Value::from(0i64));
        for src in ["[nan] == [nan]", "[f] == [f]", "{'a': nan} == {'a': nan}", "[[f]] == [[f]]"] {
            assert_eq!(Expression::parse(src).unwrap().evaluate(&v).unwrap(), Value::from(false), "{}", src);
        }
        let with_nan = build(Value::from(f64::NAN), "[prev]", DEPTH);
        assert!(with_nan != with_nan);
        let with_f = build(build(list::new(vec![]), "f", 1), "[prev]", DEPTH);
        assert!(with_f != with_f);
        let same = vars(with_nan);
        assert_eq!(Expression::parse("prev == prev").unwrap().evaluate(&same).unwrap(), Value::from(false));
    });
}

#[test]
fn deep_values_display_on_a_small_stack() {
    on_stack(|| {
        for (name, build, text) in shapes() {
            let value = build(DEPTH);
            let expected = text(DEPTH);
            assert_eq!(value.to_string(), expected, "{}", name);
            assert_eq!(format!("{:?}", value), expected, "{}", name);
            assert_eq!(value.as_str_lossy(), expected, "{}", name);

            let template = Template::parse("<${prev}>").unwrap();
            assert_eq!(template.evaluate(&vars(value.clone())).unwrap(), format!("<{}>", expected), "{}", name);
        }

        let value = deep_list(DEPTH);
        let v = vars(list::new(vec![value.clone(), Value::from(2i64)]));
        let joined = Expression::parse("prev.join('; ')").unwrap().evaluate(&v).unwrap();
        assert_eq!(joined.to_string(), format!("{}; 2", list_text(DEPTH)));

        let v = Vars {
            prev: list::new(vec![Value::from(2i64), value]),
            other: deep_list(DEPTH),
        };
        let found = Expression::parse("prev.contains(other)").unwrap().evaluate(&v).unwrap();
        assert_eq!(found, Value::from(true));
        let v = Vars {
            prev: list::new(vec![deep_list(DEPTH - 1)]),
            other: deep_list(DEPTH),
        };
        assert_eq!(Expression::parse("prev.contains(other)").unwrap().evaluate(&v).unwrap(), Value::from(false));
    });
}

/// Renders differently through `as_string` and `display`, or only through
/// `display`, or through neither.
struct Shown {
    as_string: Option<&'static str>,
    display: Option<&'static str>,
}

impl Object for Shown {
    fn type_name(&self) -> &'static str {
        "shown"
    }
    fn as_string(&self) -> Option<String> {
        self.as_string.map(String::from)
    }
    fn display(&self) -> String {
        self.display.map(String::from).unwrap_or_else(|| self.as_string().unwrap_or_else(|| self.type_name().into()))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn shown(as_string: Option<&'static str>, display: Option<&'static str>) -> Value {
    Value::Object(Rc::new(Shown { as_string, display }))
}

#[test]
fn host_objects_render_as_before() {
    let both = shown(Some("str"), Some("disp"));
    let display_only = shown(None, Some("disp"));
    let neither = shown(None, None);

    // `Display` prefers `as_string`; `Debug` uses `display`
    assert_eq!(both.to_string(), "str");
    assert_eq!(format!("{:?}", both), "disp");
    assert_eq!(display_only.to_string(), "disp");
    assert_eq!(format!("{:?}", display_only), "disp");
    assert_eq!(neither.to_string(), "shown");
    assert_eq!(format!("{:?}", neither), "shown");

    // inside a list or dictionary, both prefer `as_string`
    let items = list::new(vec![both.clone(), display_only.clone(), neither.clone(), list::new(vec![both.clone()])]);
    assert_eq!(items.to_string(), "[str, disp, shown, [str]]");
    assert_eq!(format!("{:?}", items), "[str, disp, shown, [str]]");

    let map = BTreeMap::from([("a".to_string(), both), ("b".to_string(), display_only), ("c".to_string(), list::new(vec![neither, Value::from("x")]))]);
    let map = dict::new(map);
    assert_eq!(map.to_string(), "{a: str, b: disp, c: [shown, x]}");
    assert_eq!(format!("{:?}", map), "{a: str, b: disp, c: [shown, x]}");

    assert_eq!(list::new(vec![]).to_string(), "[]");
    assert_eq!(dict::new(BTreeMap::new()).to_string(), "{}");
    assert_eq!(list::new(vec![Value::from(1.5), Value::from(true), Value::from(-3i64)]).to_string(), "[1.5, true, -3]");
}

/// Records each call to its `equals`, answering with `answer`.
struct Recorder {
    id: u32,
    answer: bool,
    log: Rc<RefCell<Vec<(u32, String)>>>,
}

impl Object for Recorder {
    fn type_name(&self) -> &'static str {
        "recorder"
    }
    fn equals(&self, other: &Value) -> bool {
        self.log.borrow_mut().push((self.id, other.to_string()));
        self.answer
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[test]
fn equality_asks_the_same_objects_in_the_same_order_as_before() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let r = |id, answer| Value::Object(Rc::new(Recorder { id, answer, log: log.clone() }));
    let take = || std::mem::take(&mut *log.borrow_mut());

    // the left operand decides, if it is an object
    let yes = r(1, true);
    assert!(yes == list::new(vec![]));
    assert_eq!(take(), vec![(1, "[]".to_string())]);
    assert!(list::new(vec![]) != yes);
    assert_eq!(take(), vec![]);
    assert!(Value::from(1i64) == yes);
    assert_eq!(take(), vec![(1, "1".to_string())]);
    assert!(list::new(vec![]) != Value::from(1i64));
    assert!(Value::from("[]") != list::new(vec![]));
    assert!(dict::new(BTreeMap::new()) != list::new(vec![]));

    // in order, stopping at the first mismatch
    let a = list::new(vec![r(1, true), r(2, false), r(3, true)]);
    let b = list::new(vec![Value::from(10i64), Value::from(20i64), Value::from(30i64)]);
    assert!(a != b);
    assert_eq!(take(), vec![(1, "10".to_string()), (2, "20".to_string())]);
    // lengths are checked first
    let shorter = list::new(vec![Value::from(10i64)]);
    assert!(a != shorter);
    assert_eq!(take(), vec![]);

    // depth first: the whole of the first element before the second
    let a = list::new(vec![list::new(vec![r(1, true), r(2, true)]), r(3, true)]);
    let b = list::new(vec![list::new(vec![Value::from(10i64), Value::from(20i64)]), Value::from(30i64)]);
    assert!(a == b);
    assert_eq!(take(), vec![(1, "10".to_string()), (2, "20".to_string()), (3, "30".to_string())]);

    // dictionaries: each key, then its value, in key order
    let a = dict::new(BTreeMap::from([("a".to_string(), r(1, true)), ("b".to_string(), r(2, true))]));
    let b = dict::new(BTreeMap::from([("a".to_string(), Value::from(10i64)), ("c".to_string(), Value::from(20i64))]));
    assert!(a != b);
    assert_eq!(take(), vec![(1, "10".to_string())]);
    let b = dict::new(BTreeMap::from([("0".to_string(), Value::from(10i64)), ("b".to_string(), Value::from(20i64))]));
    assert!(a != b);
    assert_eq!(take(), vec![]);
    let b = dict::new(BTreeMap::from([("a".to_string(), Value::from(10i64)), ("b".to_string(), Value::from(20i64))]));
    assert!(a == b);
    assert_eq!(take(), vec![(1, "10".to_string()), (2, "20".to_string())]);
}

thread_local! {
    static KEPT: RefCell<Option<Value>> = const { RefCell::new(None) };
}

/// A deep value the host keeps in a thread-local is dropped at thread exit,
/// possibly after the library's own thread-locals are gone.
#[test]
fn a_deep_value_in_a_host_thread_local_drops_at_thread_exit() {
    for (_, build, _) in shapes() {
        on_stack(move || {
            // Thread-local destructors run in reverse order of first use, so
            // touching `KEPT` before any list is dropped makes its destructor
            // run last.
            KEPT.with(|_| {});
            drop(list::new(vec![list::new(vec![])]));
            let value = build(DEPTH);
            KEPT.with(|kept| *kept.borrow_mut() = Some(value));
        });
    }
}

/// Wraps a list, which its `as_any` returns, but compares and renders as
/// itself.
struct Wrapped {
    inner: list::ListObject,
}

impl Object for Wrapped {
    fn type_name(&self) -> &'static str {
        "wrapped"
    }
    fn equals(&self, _: &Value) -> bool {
        false
    }
    fn as_string(&self) -> Option<String> {
        Some("wrapped".into())
    }
    fn as_any(&self) -> &dyn Any {
        &self.inner
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        &mut self.inner
    }
}

#[test]
fn a_host_object_whose_as_any_returns_a_list_keeps_its_own_equals_and_as_string() {
    let wrapped = Value::Object(Rc::new(Wrapped { inner: list::ListObject::new(vec![]) }));
    let empty = list::new(vec![]);

    // on the left, its own `equals` decides
    assert!(wrapped != empty);
    assert!(list::new(vec![wrapped.clone()]) != list::new(vec![empty.clone()]));
    // on the right, a built-in list on the left recognises it through
    // `as_any`, as it always has
    assert!(empty == wrapped);
    assert!(list::new(vec![empty.clone()]) == list::new(vec![wrapped.clone()]));

    assert_eq!(wrapped.to_string(), "wrapped");
    assert_eq!(list::new(vec![wrapped.clone()]).to_string(), "[wrapped]");
    assert_eq!(format!("{:?}", list::new(vec![wrapped])), "[wrapped]");
}

/// Logs its id when dropped, then drops what it holds.
struct Logged {
    id: u32,
    log: Rc<RefCell<Vec<u32>>>,
    _held: Vec<Value>,
}

impl Drop for Logged {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.id);
    }
}

impl Object for Logged {
    fn type_name(&self) -> &'static str {
        "logged"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[test]
fn values_drop_in_the_same_order_as_before() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let logged = |id, held| Value::Object(Rc::new(Logged { id, log: log.clone(), _held: held }));

    // each list's elements first to last, and all of an element before the next
    let value = list::new(vec![
        logged(1, vec![]),
        list::new(vec![logged(2, vec![]), logged(3, vec![])]),
        dict::new(BTreeMap::from([("a".to_string(), logged(4, vec![])), ("b".to_string(), list::new(vec![logged(5, vec![])]))])),
        // a host object, then what it holds, in order
        logged(6, vec![list::new(vec![logged(7, vec![]), logged(8, vec![])]), list::new(vec![logged(9, vec![])])]),
        logged(10, vec![]),
    ]);
    drop(value);
    assert_eq!(*log.borrow(), (1..=10).collect::<Vec<_>>());
}
