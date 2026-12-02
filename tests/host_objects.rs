//! What a host object can observe of evaluation: how long the evaluator keeps
//! the values it is given, and in what order it lets them go.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use simple_expressions::evaluator::{VariableResolver, evaluate};
use simple_expressions::types::object::Object;
use simple_expressions::types::value::Value;

/// A truthy or falsy object that logs its name when dropped.
struct Guard {
    name: &'static str,
    truthy: bool,
    log: Rc<RefCell<Vec<&'static str>>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.name);
    }
}

impl Object for Guard {
    fn type_name(&self) -> &'static str {
        "guard"
    }
    fn as_bool(&self) -> Option<bool> {
        Some(self.truthy)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// `on` and `off` are guards, truthy and falsy. `active` is whether no guard
/// has been dropped yet; `right` and `wrong` are more guards.
struct Vars {
    log: Rc<RefCell<Vec<&'static str>>>,
}

impl Vars {
    fn guard(&self, name: &'static str, truthy: bool) -> Value {
        Value::Object(Rc::new(Guard { name, truthy, log: self.log.clone() }))
    }
}

impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            "on" => Some(self.guard("on", true)),
            "off" => Some(self.guard("off", false)),
            "right" => Some(self.guard("right", true)),
            "wrong" => Some(self.guard("wrong", false)),
            "active" => Some(Value::from(self.log.borrow().is_empty())),
            _ => None,
        }
    }
}

/// The result of `src`, and the guards dropped while evaluating it.
fn run(src: &str) -> (Value, Vec<&'static str>) {
    let vars = Vars { log: Rc::new(RefCell::new(Vec::new())) };
    let value = evaluate(src, &vars).unwrap();
    let dropped = vars.log.borrow().clone();
    (value, dropped)
}

#[test]
fn the_left_side_of_a_logical_operator_lives_while_the_right_is_evaluated() {
    assert_eq!(run("on && active"), (Value::from(true), vec!["on"]));
    assert_eq!(run("off || active"), (Value::from(true), vec!["off"]));
    // however much the right side does
    assert_eq!(run("on && (true && [active][0])"), (Value::from(true), vec!["on"]));
    assert_eq!(run("off || (false || [active][0])"), (Value::from(true), vec!["off"]));
}

#[test]
fn the_right_side_of_a_logical_operator_is_dropped_before_the_left() {
    assert_eq!(run("on && right"), (Value::from(true), vec!["right", "on"]));
    assert_eq!(run("off || wrong"), (Value::from(false), vec!["wrong", "off"]));
    // a settled operator drops its left side alone
    assert_eq!(run("off && right"), (Value::from(false), vec!["off"]));
    assert_eq!(run("on || wrong"), (Value::from(true), vec!["on"]));
}

/// The guards dropped while `src` evaluates, which must fail.
fn dropped_on_error(src: &str) -> Vec<&'static str> {
    let vars = Vars { log: Rc::new(RefCell::new(Vec::new())) };
    evaluate(src, &vars).unwrap_err();
    vars.log.borrow().clone()
}

#[test]
fn a_failed_evaluation_drops_what_it_held_innermost_first() {
    assert_eq!(dropped_on_error("on && (right && missing)"), vec!["right", "on"]);
    assert_eq!(dropped_on_error("off || (wrong || missing)"), vec!["wrong", "off"]);
    // a dictionary being built is dropped in its place among the operands
    assert_eq!(dropped_on_error(r#"on && {"k": right, "j": missing}"#), vec!["right", "on"]);
    assert_eq!(dropped_on_error(r#"on && {"k": right, "j": off || missing}"#), vec!["off", "right", "on"]);
}
