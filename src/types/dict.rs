use crate::types::coerce::Context;
use crate::types::deep;
use crate::types::error::{ErrorKind, Result};
use crate::types::list::ListObject;
use crate::types::object::Object;
use crate::types::primitive::Primitive;
use crate::types::value::Value;
use crate::types::{function, list};

use crate::types::function::method0;
use std::any::Any;
use std::collections::BTreeMap;
use std::rc::Rc;

pub fn new(map: BTreeMap<String, Value>) -> Value {
    Value::Object(Rc::new(DictObject::new(map)))
}
pub fn new_string_dict(map: BTreeMap<String, String>) -> DictObject {
    DictObject {
        map: map.into_iter().map(|(k, v)| (k, Value::Primitive(Primitive::Str(v)))).collect(),
    }
}
/// A dictionary. Dropping, comparing and displaying one need only a small,
/// fixed amount of native stack, however deeply lists and dictionaries nest in
/// it.
#[derive(Clone)]
pub struct DictObject {
    map: BTreeMap<String, Value>,
}

impl DictObject {
    pub fn new(map: BTreeMap<String, Value>) -> DictObject {
        DictObject { map }
    }

    /// The entries, sorted by key. To read a [`Value`] that may be a
    /// dictionary, use [`Value::as_dict`].
    pub fn entries(&self) -> &BTreeMap<String, Value> {
        &self.map
    }
}

impl Drop for DictObject {
    fn drop(&mut self) {
        deep::release(std::mem::take(&mut self.map).into_values());
    }
}

impl Object for DictObject {
    fn type_name(&self) -> &'static str {
        "dict"
    }
    fn get_member(&self, name: &str) -> Result<Value> {
        match name {
            "length" => Ok(Value::from(self.map.len() as i64)),
            "keys" => {
                let keys: Vec<Value> = self.map.keys().cloned().map(Value::from).collect();
                Ok(function::method0(move |_cx| Ok(list::new(keys.clone()))))
            }
            "values" => {
                // a list, not a bare `Vec`, so dropping the closure does not recurse
                let vals = ListObject::new(self.map.values().cloned().collect());
                Ok(method0(move |_cx| Ok(Value::Object(Rc::new(vals.clone())))))
            }
            "contains" => {
                // a dictionary, not a bare map, so dropping the closure does not recurse
                let base = self.clone();
                Ok(function::method1(move |arg: &Value, _cx: &Context| {
                    if let Value::Primitive(Primitive::Str(s)) = arg {
                        Ok(Value::from(base.map.contains_key(s)))
                    } else {
                        Err(ErrorKind::TypeMismatch("contains expects a string".into()).into())
                    }
                }))
            }
            "get" => {
                // a dictionary, not a bare map, so dropping the closure does not recurse
                let base = self.clone();
                Ok(function::new(std::rc::Rc::new(move |args: &[Value], _cx: &Context| {
                    if args.len() != 2 {
                        return Err(ErrorKind::Custom("expected 2 args".into()).into());
                    }
                    let key = match &args[0] {
                        Value::Primitive(Primitive::Str(s)) => s.clone(),
                        _ => return Err(ErrorKind::TypeMismatch("get expects string key".into()).into()),
                    };
                    if let Some(v) = base.map.get(&key) { Ok(v.clone()) } else { Ok(args[1].clone()) }
                })))
            }
            _ => Err(ErrorKind::UnknownMember {
                type_name: "dict".into(),
                member: name.to_string(),
            }
            .into()),
        }
    }

    fn get_key_value(&self, key: &str) -> Result<Value> {
        self.map.get(key).cloned().ok_or_else(|| ErrorKind::NoSuchKey(key.to_string()).into())
    }

    fn as_string(&self) -> Option<String> {
        Some(deep::render_dict(self))
    }

    fn as_bool(&self) -> Option<bool> {
        Some(!self.map.is_empty())
    }

    fn equals(&self, other: &Value) -> bool {
        if let Value::Object(other_obj) = other
            && let Some(other_dict) = other_obj.as_any().downcast_ref::<DictObject>()
        {
            deep::dicts_equal(self, other_dict)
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
