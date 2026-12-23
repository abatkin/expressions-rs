//! Resolve inline assignments first, then apply variable files in argument order.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use serde_json::Value as Json;
use simple_expressions::evaluator::{self, VariableResolver};
use simple_expressions::types::{dict, list, primitive::Primitive, value::Value};

mod properties;
mod yaml;

#[derive(Default)]
pub struct Variables(BTreeMap<String, Value>);

impl VariableResolver for Variables {
    fn resolve(&self, name: &str) -> Option<Value> {
        match name {
            // Allow access to keys that aren't identifiers, e.g. vars["db.host"].
            "vars" => Some(dict::new(self.0.clone())),
            _ => self.0.get(name).cloned(),
        }
    }
}

pub fn load(args: &ArgMatches) -> Result<Variables> {
    let mut vars = Variables::default();
    for flag in ["var", "expr"] {
        for assignment in args.get_many::<String>(flag).into_iter().flatten() {
            let Some((name, source)) = assignment.split_once('=') else {
                bail!("--{flag} expects NAME=VALUE");
            };
            ensure!(!name.is_empty(), "--{flag} needs a name");
            let value = if flag == "var" {
                Value::from(source)
            } else {
                evaluator::evaluate(source, &vars).with_context(|| format!("--expr {name}"))?
            };
            vars.0.insert(name.into(), value);
        }
    }
    let overrides = vars.0.keys().cloned().collect();

    // Clap groups repeated arguments by flag. Restore their relative positions.
    let mut files = Vec::new();
    for (id, expressions) in [("data", false), ("formulas", true)] {
        if let (Some(indices), Some(paths)) = (args.indices_of(id), args.get_many::<String>(id)) {
            for (index, path) in indices.zip(paths) {
                files.push((index, path, expressions));
            }
        }
    }
    files.sort_by_key(|file| file.0);
    for (_, path, expressions) in files {
        load_file(Path::new(path), expressions, &mut vars, &overrides).with_context(|| path.clone())?;
    }
    Ok(vars)
}

// Keep native dates distinct from expression source until assignment.
enum Entry {
    Json(Json),
    Yaml(yaml::Node),
    Text(String),
    Toml(toml::Value),
}

fn load_file(path: &Path, expressions: bool, vars: &mut Variables, overrides: &HashSet<String>) -> Result<()> {
    let text = fs::read_to_string(path)?;
    let mut assign = |key: String, data: Entry| -> Result<()> {
        ensure!(!key.is_empty(), "empty variable name");
        if overrides.contains(&key) {
            return Ok(());
        }
        let value = match data {
            Entry::Text(s) | Entry::Json(Json::String(s)) | Entry::Toml(toml::Value::String(s)) if expressions => evaluator::evaluate(&s, vars).map_err(anyhow::Error::from),
            Entry::Text(s) => Ok(s.into()),
            Entry::Json(value) => json_literal(value),
            Entry::Yaml(value) => yaml::literal(&value).and_then(|value| match value {
                Value::Primitive(Primitive::Str(s)) if expressions => Ok(evaluator::evaluate(&s, vars)?),
                other => Ok(other),
            }),
            Entry::Toml(value) => Ok(toml_literal(value)),
        }
        .with_context(|| format!("variable {key:?}"))?;
        vars.0.insert(key, value);
        Ok(())
    };

    // Keep insertion order until each top-level expression has been evaluated.
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "properties" => properties::load(&text, |key, value| assign(key, Entry::Text(value)))?,
        "json" => {
            let Json::Object(entries) = serde_json::from_str(&text)? else {
                bail!("expected a mapping of variable names to values")
            };
            for (name, value) in entries {
                assign(name, Entry::Json(value))?;
            }
        }
        "yaml" | "yml" => {
            for (key, value) in yaml::load(&text)? {
                assign(key, Entry::Yaml(value))?;
            }
        }
        "toml" => {
            for (name, value) in toml::from_str::<toml::Table>(&text)? {
                assign(name, Entry::Toml(value))?;
            }
        }
        _ => bail!("expected .json, .yaml, .yml, .toml or .properties"),
    }
    Ok(())
}

fn toml_literal(data: toml::Value) -> Value {
    use toml::Value::*;
    match data {
        String(s) => s.into(),
        Boolean(b) => b.into(),
        Integer(i) => i.into(),
        Float(f) => f.into(),
        Datetime(d) => d.to_string().into(),
        Array(items) => list::new(items.into_iter().map(toml_literal).collect()),
        Table(entries) => dict::new(entries.into_iter().map(|(key, value)| (key, toml_literal(value))).collect()),
    }
}

fn json_literal(data: Json) -> Result<Value> {
    Ok(match data {
        Json::Null => bail!("null is unsupported, use a quoted string or omit the key"),
        Json::Bool(b) => b.into(),
        Json::String(s) => s.into(),
        // With arbitrary_precision we can distinguish integer syntax even past u64::MAX.
        Json::Number(n) if n.as_str().contains(['.', 'e', 'E']) => n.as_f64().context("float outside finite 64-bit range")?.into(),
        Json::Number(n) => n.as_i64().context("integer outside signed 64-bit range")?.into(),
        Json::Array(a) => list::new(a.into_iter().map(json_literal).collect::<Result<_>>()?),
        Json::Object(m) => dict::new(m.into_iter().map(|(key, value)| Ok((key, json_literal(value)?))).collect::<Result<_>>()?),
    })
}
