//! Ask Serde for string keys at every depth so 3.1 and 3.10 stay distinct.
//! Values use YAML's native scalar types.
use std::fmt;

use anyhow::{Result, bail};
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use simple_expressions::types::{dict, list, value::Value};

type Mapping = IndexMap<String, Node>;

pub(super) enum Node {
    Text(String),
    Scalar(Value),
    Sequence(Vec<Node>),
    Mapping(Mapping),
    Invalid(&'static str),
}

pub(super) fn load(text: &str) -> Result<Mapping> {
    let Node::Mapping(entries) = yaml_serde::from_str(text.trim_start_matches('\u{feff}'))? else {
        bail!("expected a mapping of variable names to values")
    };
    Ok(entries)
}

// Defer conversion errors until assignment so command-line overrides still win.
pub(super) fn literal(node: Node) -> Result<Value> {
    Ok(match node {
        Node::Invalid(message) => bail!(message),
        Node::Text(s) => s.into(),
        Node::Scalar(value) => value,
        Node::Sequence(items) => list::new(items.into_iter().map(literal).collect::<Result<_>>()?),
        Node::Mapping(entries) => dict::new(entries.into_iter().map(|(key, value)| Ok((key, literal(value)?))).collect::<Result<_>>()?),
    })
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a YAML scalar, sequence or mapping")
    }

    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Invalid("null is unsupported, use a quoted string or omit the key"))
    }

    fn visit_str<E>(self, s: &str) -> Result<Node, E> {
        Ok(Node::Text(s.to_owned()))
    }

    fn visit_bool<E>(self, b: bool) -> Result<Node, E> {
        Ok(Node::Scalar(b.into()))
    }

    fn visit_f64<E>(self, n: f64) -> Result<Node, E> {
        Ok(Node::Scalar(n.into()))
    }

    fn visit_i64<E>(self, n: i64) -> Result<Node, E> {
        Ok(Node::Scalar(n.into()))
    }

    fn visit_u64<E>(self, n: u64) -> Result<Node, E> {
        Ok(integer(n))
    }

    fn visit_u128<E>(self, n: u128) -> Result<Node, E> {
        Ok(integer(n))
    }

    fn visit_i128<E>(self, n: i128) -> Result<Node, E> {
        Ok(integer(n))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Node::Sequence(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut entries = Mapping::new();
        while let Some((key, value)) = map.next_entry::<String, Node>()? {
            if entries.contains_key(&key) {
                return Err(A::Error::custom(format!("duplicate YAML key {key:?}")));
            }
            entries.insert(key, value);
        }
        expand_merge(&mut entries)?;
        Ok(Node::Mapping(entries))
    }
}

fn integer(n: impl TryInto<i64>) -> Node {
    match n.try_into() {
        Ok(n) => Node::Scalar(n.into()),
        Err(_) => Node::Invalid("integer outside signed 64-bit range"),
    }
}

// Children are already merged. Insert inherited names at << so expressions see
// earlier assignments, keeping explicit keys in their original positions.
fn expand_merge<E: Error>(entries: &mut Mapping) -> Result<(), E> {
    if !matches!(entries.get("<<"), Some(Node::Mapping(_) | Node::Sequence(_))) {
        return Ok(());
    }
    let (position, _, source) = entries.shift_remove_full("<<").unwrap();
    let sources = match source {
        Node::Sequence(items) => items,
        single => vec![single],
    };
    let mut inherited = Mapping::new();
    for source in sources {
        let Node::Mapping(items) = source else { return Err(E::custom("expected a mapping in YAML merge")) };
        for (key, value) in items {
            if entries.contains_key(&key) || inherited.contains_key(&key) {
                // String keys no longer carry quoting information. Don't silently
                // discard a numeric or boolean key that may have been quoted.
                if key.parse::<yaml_serde::Number>().is_ok() || key.eq_ignore_ascii_case("true") || key.eq_ignore_ascii_case("false") {
                    return Err(E::custom(format!("duplicate ambiguous YAML key {key:?} in merge")));
                }
            } else {
                inherited.insert(key, value);
            }
        }
    }
    entries.splice(position..position, inherited);
    Ok(())
}
