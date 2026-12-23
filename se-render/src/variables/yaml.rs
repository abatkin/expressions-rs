//! Keep scalar spelling until we know whether a node is a key or a value.
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use anyhow::{Context, Result, bail, ensure};
use libyaml_safer::{self as yaml, EventData, Parser, ScalarStyle};
use simple_expressions::types::{dict, list, value::Value};

const MAX_DEPTH: usize = 128;
const MAX_ALIAS_NODES: usize = 100_000;

#[derive(Clone)]
pub(super) struct Node {
    data: Rc<Data>,
    depth: usize,
    size: usize,
}

enum Data {
    Scalar { text: String, style: ScalarStyle, tag: Option<String> },
    Sequence(Vec<Node>),
    Mapping(Vec<Node>),
}

// LibYAML reports aliases by name. Share completed nodes and check their
// expanded depth and size before attaching them to the current collection.
pub(super) fn load(text: &str) -> Result<Vec<(String, Node)>> {
    let mut parser = Parser::new();
    parser.set_input(text.as_bytes());
    let mut anchors = HashMap::<String, Node>::new();
    let mut remaining = MAX_ALIAS_NODES;
    let mut stack = Vec::new();
    let mut children: Vec<Node> = Vec::new();
    loop {
        let event = parser.parse()?;
        let mark = event.start_mark;
        let (node, anchor) = match event.data {
            EventData::StreamEnd => break,
            EventData::StreamStart { .. } | EventData::DocumentEnd { .. } => continue,
            EventData::DocumentStart { .. } => {
                ensure!(children.is_empty(), "expected one YAML document");
                continue;
            }
            EventData::SequenceStart { anchor, tag, .. } | EventData::MappingStart { anchor, tag, .. } => {
                if let Some(tag) = tag {
                    ensure!(matches!(tag.as_str(), "!" | yaml::SEQ_TAG | yaml::MAP_TAG), "unsupported YAML tag {tag} at {mark}");
                }
                ensure!(stack.len() < MAX_DEPTH, "YAML nesting exceeds {MAX_DEPTH} levels at {mark}");
                if let Some(name) = &anchor {
                    // A new anchor shadows an older definition even inside its own body.
                    anchors.remove(name);
                }
                stack.push((anchor, std::mem::take(&mut children)));
                continue;
            }
            EventData::SequenceEnd | EventData::MappingEnd => {
                let (anchor, parent) = stack.pop().context("unexpected YAML collection end")?;
                let items = std::mem::replace(&mut children, parent);
                let depth = 1 + items.iter().map(|n| n.depth).max().unwrap_or(0);
                let size = 1 + items.iter().map(|n| n.size).sum::<usize>();
                let data = if matches!(event.data, EventData::MappingEnd) { Data::Mapping(items) } else { Data::Sequence(items) };
                (Node { data: Rc::new(data), depth, size }, anchor)
            }
            EventData::Scalar { anchor, value, style, tag, .. } => {
                let data = Data::Scalar { text: value, style, tag };
                (Node { data: Rc::new(data), depth: 0, size: 1 }, anchor)
            }
            EventData::Alias { anchor } => {
                let node = anchors.get(&anchor).with_context(|| format!("unknown or recursive YAML alias *{anchor} at {mark}"))?;
                ensure!(stack.len() + node.depth <= MAX_DEPTH, "YAML nesting exceeds {MAX_DEPTH} levels at alias *{anchor} at {mark}");
                remaining = remaining.checked_sub(node.size).context("YAML alias expansion limit exceeded")?;
                (node.clone(), None)
            }
        };
        if let Some(name) = anchor {
            anchors.insert(name, node.clone());
        }
        children.push(node);
    }
    let root = children.pop().context("expected one YAML document")?;
    Ok(entries(&root)?.into_iter().map(|(key, value)| (key.to_owned(), value.clone())).collect())
}

// Keep plain numeric and boolean keys distinct from quoted strings while
// merging. A collision in the final text keys must not overwrite a value.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Key<'a> {
    text: &'a str,
    typed: bool,
}

fn entries(node: &Node) -> Result<Vec<(&str, &Node)>> {
    let mut names = HashSet::new();
    let mut result = Vec::new();
    for (key, value) in expand_merges(node)? {
        ensure!(names.insert(key.text), "duplicate YAML key {:?} after conversion to text", key.text);
        result.push((key.text, value));
    }
    Ok(result)
}

fn expand_merges(node: &Node) -> Result<Vec<(Key<'_>, &Node)>> {
    let Data::Mapping(items) = node.data.as_ref() else { bail!("expected a mapping of variable names to values") };
    let mut explicit = HashSet::new();
    let mut result = Vec::new();
    let mut merge = None;
    for [key_node, value] in items.as_chunks::<2>().0 {
        let Data::Scalar { text, style, tag } = key_node.data.as_ref() else { bail!("expected a scalar YAML key") };
        if text == "<<" && ((*style == ScalarStyle::Plain && tag.is_none()) || tag.as_deref() == Some("tag:yaml.org,2002:merge")) {
            ensure!(merge.is_none(), "duplicate YAML merge key");
            merge = Some((result.len(), value));
            continue;
        }
        let typed = scalar(text, *style, tag.as_deref())?.is_some();
        let key = Key { text, typed };
        ensure!(explicit.insert(key), "duplicate YAML key {text:?}");
        result.push((key, value));
    }
    if let Some((position, source)) = merge {
        let sources = match source.data.as_ref() {
            Data::Sequence(items) => items.as_slice(),
            _ => std::slice::from_ref(source),
        };
        let mut inherited = Vec::new();
        for mapping in sources {
            for (key, value) in expand_merges(mapping)? {
                if explicit.insert(key) {
                    inherited.push((key, value));
                }
            }
        }
        result.splice(position..position, inherited);
    }
    Ok(result)
}

// None denotes text. Only plain, untagged scalars have implicit types.
fn scalar(text: &str, style: ScalarStyle, tag: Option<&str>) -> Result<Option<Value>> {
    if tag == Some(yaml::STR_TAG) || tag == Some("!") || (tag.is_none() && style != ScalarStyle::Plain) {
        return Ok(None);
    }
    if tag == Some(yaml::NULL_TAG) || (tag.is_none() && matches!(text, "" | "~" | "null" | "Null" | "NULL")) {
        bail!("null is unsupported, use a quoted string or omit the key");
    }
    if tag.is_none() || tag == Some(yaml::BOOL_TAG) {
        match text {
            "true" | "True" | "TRUE" => return Ok(Some(true.into())),
            "false" | "False" | "FALSE" => return Ok(Some(false.into())),
            _ => {}
        }
    }
    if (tag.is_none() || tag == Some(yaml::INT_TAG))
        && let Some(n) = integer(text, tag.is_some())?
    {
        return Ok(Some(n.into()));
    }
    if tag.is_none() || tag == Some(yaml::FLOAT_TAG) {
        let number = match text {
            ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => Some(f64::INFINITY),
            "-.inf" | "-.Inf" | "-.INF" => Some(f64::NEG_INFINITY),
            ".nan" | ".NaN" | ".NAN" => Some(f64::NAN),
            _ if text.contains(['.', 'e', 'E']) || tag.is_some() => text.parse::<f64>().ok(),
            _ => None,
        };
        if let Some(n) = number {
            return Ok(Some(n.into()));
        }
    }
    if let Some(tag) = tag {
        bail!("invalid or unsupported YAML tag {tag} for {text:?}");
    }
    Ok(None)
}

// Range-check the original token before any conversion to floating point.
fn integer(text: &str, explicit: bool) -> Result<Option<i64>> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit()) {
        if !explicit && unsigned.len() > 1 && unsigned.starts_with('0') {
            return Ok(None);
        }
        return Ok(Some(text.parse::<i64>().context("integer outside signed 64-bit range")?));
    }
    for (prefix, radix) in [("0b", 2), ("0o", 8), ("0x", 16)] {
        if let Some(digits) = unsigned.strip_prefix(prefix)
            && !digits.is_empty()
            && digits.chars().all(|ch| ch.is_digit(radix))
        {
            let signed = if text.starts_with('-') { format!("-{digits}") } else { digits.to_owned() };
            return Ok(Some(i64::from_str_radix(&signed, radix).context("integer outside signed 64-bit range")?));
        }
    }
    Ok(None)
}

pub(super) fn literal(node: &Node) -> Result<Value> {
    Ok(match node.data.as_ref() {
        Data::Scalar { text, style, tag } => scalar(text, *style, tag.as_deref())?.unwrap_or_else(|| text.clone().into()),
        Data::Sequence(items) => list::new(items.iter().map(literal).collect::<Result<_>>()?),
        Data::Mapping(_) => dict::new(entries(node)?.into_iter().map(|(key, value)| Ok((key.to_owned(), literal(value)?))).collect::<Result<_>>()?),
    })
}
