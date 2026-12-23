//! YAML variable files retain mapping order and scalar types through merge expansion.
use std::borrow::Cow;
use std::collections::HashSet;

use anyhow::{Context, Result, bail, ensure};
use saphyr::{LoadableYamlNode, MappingOwned as Mapping, ScalarOwned as Scalar, YamlLoader, YamlOwned as Yaml};
use saphyr_parser::{Event, Parser, ScalarStyle, SpannedEventReceiver};
use simple_expressions::types::{dict, list, value::Value};

pub(super) fn load(text: &str) -> Result<Vec<(String, Yaml)>> {
    let mut loader = YamlLoader::<Yaml>::default();
    let mut depth = 0;
    for event in Parser::new_from_str(text.strip_prefix('\u{feff}').unwrap_or(text)) {
        let (mut event, span) = event?;
        match &mut event {
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                depth += 1;
                ensure!(depth <= 128, "YAML nesting exceeds 128 levels at line {}", span.start.line());
            }
            Event::MappingEnd | Event::SequenceEnd => depth -= 1,
            Event::Scalar(text, style, _, tag) if *style == ScalarStyle::Plain => {
                let explicit_int = tag.as_ref().is_some_and(|tag| tag.is_yaml_core_schema() && tag.suffix == "int");
                if tag.is_none() || explicit_int {
                    check_integer(text, style, explicit_int).with_context(|| format!("line {}", span.start.line()))?;
                }
            }
            _ => {}
        }
        loader.on_event(event, span);
        if let Some(error) = loader.error() {
            bail!("{error}");
        }
    }
    let mut docs = loader.into_documents();
    ensure!(docs.len() == 1, "expected one YAML document");
    let Some(Yaml::Mapping(mapping)) = docs.pop() else { bail!("expected a mapping of variable names to values") };
    entries(mapping)
}

// Inspect plain scalars before the loader can round an overflowing integer
// to f64. Keep zero-padded IDs as text and normalize the signed radix forms
// supported by the previous YAML reader.
fn check_integer(text: &mut Cow<'_, str>, style: &mut ScalarStyle, explicit: bool) -> Result<()> {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit()) {
        if !explicit && unsigned.len() > 1 && unsigned.starts_with('0') {
            *style = ScalarStyle::SingleQuoted;
        } else {
            text.parse::<i64>().context("integer outside signed 64-bit range")?;
        }
    } else {
        for (prefix, radix) in [("0b", 2), ("0o", 8), ("0x", 16)] {
            if let Some(digits) = unsigned.strip_prefix(prefix)
                && !digits.is_empty()
                && digits.chars().all(|ch| ch.is_digit(radix))
            {
                let signed = if text.starts_with('-') { Cow::Owned(format!("-{digits}")) } else { Cow::Borrowed(digits) };
                let n = i64::from_str_radix(&signed, radix).context("integer outside signed 64-bit range")?;
                *text = Cow::Owned(n.to_string());
                break;
            }
        }
    }
    Ok(())
}

// Expand in place so each expression follows its inputs. Compare native
// keys during merges, then reject collisions when converting keys to text.
fn expand_merges(mut entries: Mapping) -> Result<Mapping> {
    let merge_key = Yaml::Value(Scalar::String("<<".into()));
    let Some(merge) = entries.get_mut(&merge_key) else { return Ok(entries) };
    let sources = match merge.take() {
        Yaml::Sequence(sources) => sources,
        source => vec![source],
    };
    let mut inherited = Mapping::new();
    for source in sources {
        let Yaml::Mapping(source) = source else { bail!("expected a mapping in YAML merge") };
        for (key, value) in expand_merges(source)? {
            // Explicit entries keep their own position. Earlier sources win.
            if !entries.contains_key(&key) {
                inherited.entry(key).or_insert(value);
            }
        }
    }
    let mut expanded = Mapping::new();
    for (key, value) in entries {
        if key == merge_key {
            expanded.extend(std::mem::take(&mut inherited));
        } else {
            expanded.insert(key, value);
        }
    }
    Ok(expanded)
}

fn entries(mapping: Mapping) -> Result<Vec<(String, Yaml)>> {
    let mut names = HashSet::new();
    let mut result = Vec::new();
    for (key, value) in expand_merges(mapping)? {
        let name = match key {
            Yaml::Value(Scalar::String(s)) => s,
            Yaml::Value(Scalar::Boolean(b)) => b.to_string(),
            Yaml::Value(Scalar::Integer(i)) => i.to_string(),
            Yaml::Value(Scalar::FloatingPoint(f)) => f.to_string(),
            _ => bail!("expected a string, number or boolean YAML key, got {key:?}"),
        };
        ensure!(names.insert(name.clone()), "duplicate YAML key {name:?} after conversion to text");
        result.push((name, value));
    }
    Ok(result)
}

pub(super) fn literal(data: Yaml) -> Result<Value> {
    Ok(match data {
        Yaml::Value(Scalar::Null) => bail!("null is unsupported, use a quoted string or omit the key"),
        Yaml::Value(Scalar::Boolean(b)) => b.into(),
        Yaml::Value(Scalar::String(s)) => s.into(),
        Yaml::Value(Scalar::Integer(i)) => i.into(),
        Yaml::Value(Scalar::FloatingPoint(f)) => f.into_inner().into(),
        Yaml::Sequence(items) => list::new(items.into_iter().map(literal).collect::<Result<_>>()?),
        Yaml::Mapping(mapping) => dict::new(entries(mapping)?.into_iter().map(|(key, value)| Ok((key, literal(value)?))).collect::<Result<_>>()?),
        _ => bail!("unsupported YAML value {data:?}"),
    })
}
