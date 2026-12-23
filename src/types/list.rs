use crate::types::coerce::Context;
use crate::types::deep;
use crate::types::error::{ErrorKind, Result};
use crate::types::function;
use crate::types::object::Object;
use crate::types::primitive::Primitive;
use crate::types::value::Value;
use std::any::Any;
use std::rc::Rc;

pub fn new(items: Vec<Value>) -> Value {
    Value::Object(Rc::new(ListObject::new(items)))
}

/// A list. Dropping, comparing and displaying one need only a small, fixed
/// amount of native stack, however deeply lists and dictionaries nest in it.
#[derive(Clone)]
pub struct ListObject {
    list: Vec<Value>,
}

impl ListObject {
    pub fn new(list: Vec<Value>) -> ListObject {
        ListObject { list }
    }

    /// The elements, in order. To read a [`Value`] that may be a list, use
    /// [`Value::as_list`].
    pub fn items(&self) -> &[Value] {
        &self.list
    }
}

impl Drop for ListObject {
    fn drop(&mut self) {
        deep::release(std::mem::take(&mut self.list));
    }
}

impl Object for ListObject {
    fn type_name(&self) -> &'static str {
        "list"
    }

    fn get_member(&self, name: &str) -> Result<Value> {
        match name {
            "length" => Ok(Value::from(self.list.len() as i64)),
            "contains" => {
                // a list, not a bare `Vec`, so dropping the closure does not recurse
                let base = self.clone();
                Ok(function::method1(move |arg: &Value, _cx: &Context| Ok(Value::from(base.list.iter().any(|v| v == arg)))))
            }
            "get" => {
                // a list, not a bare `Vec`, so dropping the closure does not recurse
                let base = self.clone();
                Ok(function::new(Rc::new(move |args: &[Value], _cx: &Context| {
                    if args.len() != 2 {
                        return Err(ErrorKind::Custom("expected 2 args".into()).into());
                    }
                    let idx = match &args[0] {
                        Value::Primitive(Primitive::Int(i)) => *i,
                        _ => return Err(ErrorKind::TypeMismatch("get expects int index".into()).into()),
                    };
                    let len = base.list.len() as i64;
                    let eff = if idx < 0 { len + idx } else { idx };
                    if eff < 0 || eff >= len {
                        return Ok(args[1].clone());
                    }
                    Ok(base.list[eff as usize].clone())
                })))
            }
            "join" => {
                // a list, not a bare `Vec`, so dropping the closure does not recurse
                let base = self.clone();
                Ok(function::method1(move |arg: &Value, _cx: &Context| {
                    let joiner = if let Value::Primitive(Primitive::Str(s)) = arg {
                        s.clone()
                    } else {
                        return Err(ErrorKind::TypeMismatch("join expects a string joiner".into()).into());
                    };
                    let parts: Vec<String> = base.list.iter().map(|v| v.as_str_lossy()).collect();
                    Ok(Value::from(parts.join(&joiner)))
                }))
            }
            _ => Err(ErrorKind::UnknownMember {
                type_name: "list".into(),
                member: name.to_string(),
            }
            .into()),
        }
    }

    fn get_index(&self, index: i64) -> Result<Value> {
        let len = self.list.len() as i64;
        let eff = if index < 0 { len + index } else { index };
        if eff < 0 || eff >= len {
            return Err(ErrorKind::IndexOutOfBounds { index, len: self.list.len() }.into());
        }
        Ok(self.list[eff as usize].clone())
    }

    fn as_string(&self) -> Option<String> {
        Some(deep::render_list(self))
    }

    fn as_bool(&self) -> Option<bool> {
        Some(!self.list.is_empty())
    }

    fn equals(&self, other: &Value) -> bool {
        if let Value::Object(other_obj) = other
            && let Some(other_list) = other_obj.as_any().downcast_ref::<ListObject>()
        {
            deep::lists_equal(self, other_list)
        } else {
            false
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
