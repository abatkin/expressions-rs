mod variables;

use std::fs;
use std::io::{self, Write};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Command, arg};
use simple_expressions::template::BlockTemplate;

fn run() -> Result<()> {
    let args = Command::new("se-render")
        .about("Render a Simple Expressions block template, reading stdin by default")
        .arg(arg!([TEMPLATE] "Input template (use - for stdin)"))
        .arg(arg!(-o --output <FILE> "Write to FILE instead of stdout"))
        .arg(arg!(--var <"NAME=TEXT"> ... "Set a literal string"))
        .arg(arg!(--expr <"NAME=EXPR"> ... "Set a typed value using an expression"))
        .arg(arg!(data: --"var-file" <FILE> ... "Load literal data"))
        .arg(arg!(formulas: --"expr-file" <FILE> ... "Evaluate top-level string values as expressions"))
        .after_help("Files: JSON, YAML, TOML or .properties. All --var values load first, then --expr, then files in order. Command-line values override file entries.")
        .get_matches();
    let vars = variables::load(&args)?;
    let input = args.get_one::<String>("TEMPLATE").map_or("-", String::as_str);
    let source = match input {
        "-" => io::read_to_string(io::stdin().lock()).context("stdin")?,
        path => fs::read_to_string(path).with_context(|| path.to_owned())?,
    };
    let result = BlockTemplate::parse(&source)
        .and_then(|template| template.evaluate(&vars))
        .with_context(|| if input == "-" { "stdin" } else { input }.to_owned())?;
    match args.get_one::<String>("output").map(String::as_str) {
        None | Some("-") => {
            let mut out = io::stdout().lock();
            out.write_all(result.as_bytes()).context("stdout")?;
            out.flush().context("stdout")?;
        }
        Some(path) => fs::write(path, result).with_context(|| path.to_owned())?,
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("se-render: {e:#}");
            ExitCode::FAILURE
        }
    }
}
