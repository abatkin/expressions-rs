use crate::types::coerce::Context;
use crate::types::error::{ErrorKind, Result};
use crate::types::value::Value;
use std::any::Any;
use std::fmt::{Debug, Display, Formatter};

/// A value supplied by the host, or a built-in list, dictionary or function.
///
/// # Native stack
///
/// The built-in lists and dictionaries are dropped, compared and displayed
/// without recursing, so values nested in them however deeply need only a
/// small, fixed amount of native stack.
///
/// - **Dropping** is covered wherever a built-in list or dictionary appears,
///   including inside your own objects and inside functions returned by
///   built-in members. Only a chain with no built-in list or dictionary in it,
///   such as objects of yours holding objects of yours, recurses.
/// - **Equality and display** are covered through built-in lists and
///   dictionaries only. An object that holds values and overrides
///   [`equals`](Object::equals), [`as_string`](Object::as_string) or
///   [`display`](Object::display) to recurse into them is responsible for the
///   stack that takes.
pub trait Object: Any {
    fn type_name(&self) -> &'static str {
        "object"
    }
    fn get_member(&self, name: &str) -> Result<Value> {
        Err(ErrorKind::ResolveFailed(name.into()).into())
    }
    fn get_index(&self, index: i64) -> Result<Value> {
        Err(ErrorKind::NotIndexable(index.to_string()).into())
    }
    fn get_key_value(&self, key: &str) -> Result<Value> {
        Err(ErrorKind::NotIndexable(key.into()).into())
    }
    fn as_string(&self) -> Option<String> {
        None
    }
    fn as_float(&self) -> Option<f64> {
        None
    }
    fn as_int(&self) -> Option<i64> {
        None
    }
    fn as_bool(&self) -> Option<bool> {
        None
    }
    fn call(&self, _args: &[Value], _cx: &Context) -> Result<Value> {
        Err(ErrorKind::NotCallable.into())
    }
    fn equals(&self, _other: &Value) -> bool {
        false
    }
    fn display(&self) -> String {
        self.as_string().unwrap_or_else(|| self.type_name().into())
    }
    fn debug(&self) -> String {
        format!("<{}>", self.type_name())
    }

    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl Display for dyn Object {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.display())
    }
}

impl Debug for dyn Object {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.debug())
    }
}
