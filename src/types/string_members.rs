use crate::types::coerce::Context;
use crate::types::error::{ErrorKind, Result};
use crate::types::function;
use crate::types::primitive::Primitive;
use crate::types::value::Value;
use std::rc::Rc;

pub fn get_string_member(value: &str, name: &str) -> Result<Value> {
    match name {
        "length" => Ok(Value::from(value.len() as i64)),
        "toUpper" => {
            let base = value.to_string();
            Ok(function::method0(move |_cx| Ok(Value::from(base.to_uppercase()))))
        }
        "toLower" => {
            let base = value.to_string();
            Ok(function::method0(move |_cx| Ok(Value::from(base.to_lowercase()))))
        }
        "trim" => {
            let base = value.to_string();
            Ok(function::method0(move |_cx| Ok(Value::from(base.trim().to_string()))))
        }
        "contains" => {
            let base = value.to_string();
            Ok(function::method1(move |arg: &Value, _cx: &Context| {
                if let Value::Primitive(Primitive::Str(s)) = arg {
                    Ok(Value::from(base.contains(s)))
                } else {
                    Err(ErrorKind::TypeMismatch("contains expects a string".into()).into())
                }
            }))
        }
        "substring" => {
            let base = value.to_string();
            Ok(function::new(Rc::new(move |args: &[Value], _cx: &Context| {
                if args.is_empty() || args.len() > 2 {
                    return Err(ErrorKind::Custom("expected 1 or 2 args".into()).into());
                }
                // Collect chars for safe slicing
                let chars: Vec<char> = base.chars().collect();
                let len = chars.len() as i64;
                // start index
                let start_i = match &args[0] {
                    Value::Primitive(Primitive::Int(i)) => *i,
                    _ => return Err(ErrorKind::TypeMismatch("substring expects int start".into()).into()),
                };
                let mut start = if start_i < 0 { len + start_i } else { start_i };
                if start < 0 {
                    start = 0;
                }
                if start > len {
                    start = len;
                }
                // end index (exclusive)
                let mut end = len;
                if args.len() == 2 {
                    match &args[1] {
                        Value::Primitive(Primitive::Int(i)) => {
                            let e = if *i < 0 { len + *i } else { *i };
                            end = e.max(0).min(len);
                        }
                        _ => return Err(ErrorKind::TypeMismatch("substring expects int end".into()).into()),
                    }
                }
                if start > end {
                    // empty
                    return Ok(Value::from(String::new()));
                }
                let sidx = start as usize;
                let eidx = end as usize;
                let sub: String = chars[sidx..eidx].iter().collect();
                Ok(Value::from(sub))
            })))
        }
        _ => Err(ErrorKind::UnknownMember {
            type_name: "string".into(),
            member: name.to_string(),
        }
        .into()),
    }
}
