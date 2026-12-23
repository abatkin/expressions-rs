use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn render(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_se-render")).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn success(result: Output, expected: &str) {
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(result.stdout, expected.as_bytes());
    assert!(result.stderr.is_empty());
}

#[test]
fn inline_types_and_stdin() {
    success(
        render(
            &["--expr", "data={'n': [name, true, 3]}", "--var", "name=a=b", "--var", "id=007", "--expr", "num=data['n'][2]"],
            "${id} ${data['n'].join(',')} ${num * 2} $${literal}",
        ),
        "007 a=b,true,3 6 ${literal}",
    );
}

#[test]
fn example_to_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("out");
    success(
        render(
            &[
                "examples/receipt.txt",
                "--var-file",
                "examples/order.json",
                "--expr-file",
                "examples/totals.properties",
                "--var",
                "name=Ada",
                "--expr",
                "qty=3",
                "-o",
                file.to_str().unwrap(),
            ],
            "",
        ),
        "",
    );
    assert_eq!(fs::read_to_string(file).unwrap(), "Ada owes 41 USD (new, sale)\n");
}

#[test]
fn file_order_overrides_and_native_types() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_se-render"));
    cmd.current_dir(dir.path());
    for (flag, path, data) in [
        ("--var-file", "a.properties", "app.name: café\nraw=${z}\n"),
        ("--var-file", "defaults.yaml", "n: 100\nrate: 1.5\nitems: [{ok: true}]\n"),
        ("--expr-file", "b.json", r#"{"z":"n * rate","a":"z + 2"}"#),
        ("--var-file", "later.toml", "rate = 3\ndate = 2026-01-10\n"),
        ("--expr-file", "c.yml", "y: a * rate\nb: y + 1\n"),
        ("--expr-file", "d.toml", "x = 'b * 2'\nc = 'x + 1'\n"),
        ("--expr-file", "e.properties", "z = c + 1\nd = z + 1\n"),
    ] {
        fs::write(dir.path().join(path), data).unwrap();
        cmd.args([flag, path]);
    }
    fs::write(dir.path().join("template"), r#"${vars["app.name"]} ${raw} ${items[0]["ok"] == true} ${n} ${d} ${date}"#).unwrap();
    success(cmd.args(["--expr", "n=2", "template"]).output().unwrap(), "café ${z} true 2 35 2026-01-10");
}

#[test]
fn bad_render_keeps_existing_output() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    fs::write(&out, "original").unwrap();
    let result = render(&["-o", out.to_str().unwrap()], "first\n${missing}");
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("line 2, column 3"));
    assert_eq!(fs::read_to_string(out).unwrap(), "original");
}

#[test]
fn file_diagnostic_for_forward_reference() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.properties");
    fs::write(&path, "# comment\nprice = later + 1\nlater = 3").unwrap();
    let result = render(&["--expr-file", path.to_str().unwrap()], "");
    assert!(!result.status.success());
    let message = String::from_utf8_lossy(&result.stderr);
    for part in ["bad.properties", "line 2", "price", "later"] {
        assert!(message.contains(part), "{message}");
    }
}

#[test]
fn block_template_with_typed_loop_and_explicit_streams() {
    let template = "{# hide inactive users #}\n{% for user in users %}\n{% if user['active'] %}\n${user['name']}\n{% endif %}\n{% endfor %}";
    let users = "users=[{'name':'Ada','active':true}, {'name':'Bob','active':false}]";
    success(render(&["--expr", users, "-", "-o", "-"], template), "Ada\n");
}

#[test]
fn overrides_apply_before_derived_values_even_when_flags_come_last() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("values.json");
    fs::write(&file, r#"{"name":"missing","result":"name.toUpper()","details":{"note":"literal"},"enabled":true}"#).unwrap();
    let template = r#"${result} ${details["note"]} ${enabled == true}"#;
    success(render(&["--expr-file", file.to_str().unwrap(), "--var", "name=Ada"], template), "ADA literal true");
}

#[test]
fn malformed_variables_fail_without_output() {
    for args in [["--var", "missing-equals"], ["--expr", "=1"], ["--expr", "x=missing"]] {
        let output = render(&args, "");
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(args[0]));
    }
}

#[test]
fn invalid_data_names_the_file_and_problem() {
    let dir = tempfile::tempdir().unwrap();
    for (name, text, expected) in [
        ("null.json", r#"{"x":null}"#, "null is unsupported"),
        ("null.yaml", "x: [null]", "null is unsupported"),
        ("list.json", "[1,2]", "mapping"),
        ("wrong.txt", "x = 1", ".properties"),
        ("large.json", r#"{"id":9223372036854775808}"#, "64-bit"),
    ] {
        let file = dir.path().join(name);
        fs::write(&file, text).unwrap();
        let result = render(&["--var-file", file.to_str().unwrap()], "");
        let message = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(message.contains(name) && message.contains(expected), "{message}");
    }
}
