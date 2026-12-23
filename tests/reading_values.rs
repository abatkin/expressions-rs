//! Reading lists and dictionaries back out of values, by reference.

use std::any::Any;
use std::collections::BTreeMap;
use std::rc::Rc;

use simple_expressions::evaluator::{VariableResolver, evaluate};
use simple_expressions::types::dict::{self, DictObject};
use simple_expressions::types::function;
use simple_expressions::types::list::{self, ListObject};
use simple_expressions::types::object::Object;
use simple_expressions::types::value::Value;

struct NoVars;

impl VariableResolver for NoVars {
    fn resolve(&self, _: &str) -> Option<Value> {
        None
    }
}

fn eval(input: &str) -> Value {
    evaluate(input, &NoVars).unwrap()
}

/// Hands out what it wraps through `as_any`.
struct Wrapper<T>(T);

impl<T: 'static> Object for Wrapper<T> {
    fn as_any(&self) -> &dyn Any {
        &self.0
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        &mut self.0
    }
}

#[test]
fn nested_results_are_read_without_going_through_members() {
    let value = eval("{'b': [1, 'two', [true]], 'a': {}}");
    let dict = value.as_dict().unwrap();
    assert_eq!(dict.keys().collect::<Vec<_>>(), ["a", "b"]);
    assert!(dict["a"].as_dict().unwrap().is_empty());

    let items = dict["b"].as_list().unwrap();
    assert_eq!(items[..2], [Value::from(1i64), Value::from("two")]);
    assert_eq!(items[2].as_list().unwrap(), [Value::from(true)]);
}

#[test]
fn an_empty_list_is_a_list_and_not_a_dictionary() {
    assert_eq!(eval("[]").as_list(), Some(&[][..]));
    assert!(eval("[]").as_dict().is_none());
    assert!(eval("{}").as_list().is_none());
}

#[test]
fn other_values_are_neither() {
    let function = function::method0(|_| Ok(Value::from(1i64)));
    let host = Value::Object(Rc::new(Wrapper(1i64)));
    for value in [eval("1"), eval("1.5"), eval("true"), eval("'[]'"), function, host] {
        assert!(value.as_list().is_none(), "{value}");
        assert!(value.as_dict().is_none(), "{value}");
    }
}

#[test]
fn a_host_object_is_read_as_what_its_as_any_returns() {
    let list = Value::Object(Rc::new(Wrapper(ListObject::new(vec![Value::from(1i64)]))));
    assert_eq!(list.as_list().unwrap(), [Value::from(1i64)]);
    assert!(list.as_dict().is_none());

    let map = BTreeMap::from([("k".to_string(), Value::from(1i64))]);
    let dict = Value::Object(Rc::new(Wrapper(DictObject::new(map.clone()))));
    assert_eq!(dict.as_dict(), Some(&map));
    assert!(dict.as_list().is_none());
}

#[test]
fn contents_are_borrowed_from_the_object() {
    let items = Rc::new(ListObject::new(vec![list::new(vec![])]));
    assert!(std::ptr::eq(Value::Object(items.clone()).as_list().unwrap(), items.items()));

    let entries = Rc::new(DictObject::new(BTreeMap::from([("k".to_string(), dict::new(BTreeMap::new()))])));
    assert!(std::ptr::eq(Value::Object(entries.clone()).as_dict().unwrap(), entries.entries()));
}
