//! Resolve inline assignments first, then apply variable files in argument order.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use clap::ArgMatches;
use java_properties::{LineContent, PropertiesIter};
use serde_json::Value as Data;
use simple_expressions::evaluator::{self, VariableResolver};
use simple_expressions::types::{dict, list, value::Value};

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
    Data(Data),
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
            Entry::Data(Data::String(s)) | Entry::Toml(toml::Value::String(s)) if expressions => evaluator::evaluate(&s, vars).map_err(anyhow::Error::from),
            Entry::Data(value) => literal(value),
            Entry::Toml(value) => Ok(toml_literal(value)),
        }
        .with_context(|| format!("variable {key:?}"))?;
        vars.0.insert(key, value);
        Ok(())
    };

    // Keep insertion order until each top-level expression has been evaluated.
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    let data: Data = match ext.as_str() {
        "properties" => {
            for line in PropertiesIter::new_with_encoding(text.as_bytes(), encoding_rs::UTF_8) {
                let line = line?;
                let number = line.line_number();
                if let LineContent::KVPair(key, value) = line.consume_content() {
                    assign(key, Entry::Data(Data::String(value))).with_context(|| format!("line {number}"))?;
                }
            }
            return Ok(());
        }
        "json" => serde_json::from_str(&text)?,
        "yaml" | "yml" => serde_yaml_ng::from_str(&text)?,
        "toml" => {
            for (name, value) in toml::from_str::<toml::Table>(&text)? {
                assign(name, Entry::Toml(value))?;
            }
            return Ok(());
        }
        _ => bail!("expected .json, .yaml, .yml, .toml or .properties"),
    };
    let Data::Object(entries) = data else { bail!("expected a mapping of variable names to values") };
    for (name, value) in entries {
        assign(name, Entry::Data(value))?;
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

fn literal(data: Data) -> Result<Value> {
    Ok(match data {
        Data::Null => bail!("null is unsupported, use a quoted string or omit the key"),
        Data::Bool(b) => b.into(),
        Data::String(s) => s.into(),
        Data::Number(n) if n.is_f64() => n.as_f64().unwrap().into(),
        Data::Number(n) => n.as_i64().context("integer outside signed 64-bit range")?.into(),
        Data::Array(a) => list::new(a.into_iter().map(literal).collect::<Result<_>>()?),
        Data::Object(m) => dict::new(m.into_iter().map(|(key, value)| Ok((key, literal(value)?))).collect::<Result<_>>()?),
    })
}
