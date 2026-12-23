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

fn render_file(name: &str, data: &str, template: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(name);
    fs::write(&file, data).unwrap();
    render(&["--var-file", file.to_str().unwrap()], template)
}

#[test]
fn json_integer_limits_and_explicit_floats() {
    for number in ["18446744073709551616", "-9223372036854775809"] {
        for data in [format!(r#"{{"id":{number}}}"#), format!(r#"{{"id":[{{"n":{number}}}]}}"#)] {
            let output = render_file("big.json", &data, "");
            assert!(!output.status.success(), "{data}");
            assert!(String::from_utf8_lossy(&output.stderr).contains("64-bit"));
        }
    }
    let data = r#"{"bounds":[-9223372036854775808,9223372036854775807],"f":2.5e1}"#;
    success(render_file("ok.json", data, r#"${bounds.join(",")} ${f}"#), "-9223372036854775808,9223372036854775807 25");
}

#[test]
fn yaml_merge_inherits_missing_keys_and_preserves_explicit_values() {
    let data = "base: &b\n  host: h\n  port: 1\nprod:\n  <<: *b\n  port: 2\n";
    success(render_file("env.yml", data, r#"${prod["host"]}:${prod["port"]} ${prod.length}"#), "h:2 2");
}

#[test]
fn yaml_non_finite_floats_are_numbers() {
    success(render_file("numbers.yaml", "x: .inf\nitems: [-.Inf, .NaN]", "${x} ${items[0]} ${items[1]}"), "inf -inf NaN");
}

#[test]
fn properties_decode_surrogate_pairs_and_preserve_escaped_backslashes() {
    let data = r#"\uD83D\uDE00 = \uD83D\uDE03
literal = \\uD83D\\uDE00
mixed = \\\uD83D\uDE00"#;
    success(render_file("emoji.properties", data, r#"${vars["😀"]} ${literal} ${mixed}"#), r"😃 \uD83D\uDE00 \😀");
}

#[test]
fn properties_skip_comments_but_keep_continuation_text() {
    let data = "  # path C:\\users\\new\\\r\nx = abc\\\r\n  #def\\\r\n  !ghi\r\n\t! \\uBAD\n";
    success(render_file("comments.properties", data, "${x}"), "abc#def!ghi");
}

#[test]
fn properties_final_continuation_keeps_the_value() {
    for end in ["", "\n", "\r\n"] {
        let data = format!("x=1\nz=old\nz=new\\{end}");
        success(render_file("end.properties", &data, "${z}"), "new");
    }
    success(render_file("end.properties", r"z=new\\", "${z}"), r"new\");
}

#[test]
fn yaml_merges_preserve_expression_order_and_resolve_chains() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("defaults.yml");
    let data = r#"
<<: [{base: 3, result: 0}, {base: 5}]
foo: base + 2
result: foo * 5
defaults: &defaults {host: localhost}
dev: &dev {<<: *defaults, port: 80}
prod: {<<: *dev, port: 443}
"#;
    fs::write(&file, data).unwrap();
    success(render(&["--expr-file", file.to_str().unwrap()], r#"${result} ${prod["host"]}:${prod["port"]}"#), "25 localhost:443");
}

#[test]
fn properties_split_unescaped_separators_before_decoding() {
    let data = r#"\#a\ b\:c\=d : \ leading\tvalue\!
key\ with\ spaces   =\uD83D\
     \uDE00
bare"#;
    let template = r##"${vars["#a b:c=d"]} ${vars["key with spaces"]} ${bare.length}"##;
    success(render_file("keys.properties", data, template), " leading\tvalue! 😀 0");
}

#[test]
fn malformed_properties_escapes_report_the_starting_line() {
    for escape in [r"\uZZZZ", r"\u123", r"\uD83D", r"\uDE00"] {
        let text = format!("# comment\n! comment\nentry=continued\\\n {escape}");
        let result = render_file("bad.properties", &text, "");
        assert!(!result.status.success(), "{escape}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("bad.properties: line 3"));
    }
}

#[test]
fn properties_bom_does_not_hide_the_first_override_or_comment() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("defaults.json");
    let file = dir.path().join("override.properties");
    fs::write(&base, r#"{"name":"Guest"}"#).unwrap();
    for prefix in ["\u{feff}", "\u{feff}# comment\r\n"] {
        fs::write(&file, format!("{prefix}name = Ada\r\nsuffix = \u{feff}!\r\n")).unwrap();
        let args = ["--var-file", base.to_str().unwrap(), "--var-file", file.to_str().unwrap()];
        success(render(&args, "${name}${suffix} ${vars.length}"), "Ada\u{feff}! 2");
    }
}

#[test]
fn yaml_scalar_keys_are_accessible_as_text() {
    let data = "404: missing\ntrue: enabled\ncodes: {404: Not Found, false: disabled, 1.5: fraction}\n";
    let template = r#"${vars["404"]} ${vars["true"]} ${codes["404"]} ${codes["false"]} ${codes["1.5"]}"#;
    success(render_file("keys.yml", data, template), "missing enabled Not Found disabled fraction");
}

#[test]
fn yaml_merges_use_text_keys_for_overrides_and_source_precedence() {
    let data = r#"
base: &base {404: Not Found, 500: Oops}
prod: {<<: *base, 404: Nope}
dev: &dev {<<: *base, "404": Missing, true: enabled}
test: &test {<<: *base, "true": disabled}
combined: {<<: [*dev, *test]}
"#;
    let template = r#"${prod["404"]} ${prod["500"]} ${combined["404"]} ${combined["500"]} ${combined["true"]}"#;
    success(render_file("merge.yml", data, template), "Nope Oops Missing Oops enabled");
}

#[test]
fn yaml_duplicate_text_keys_in_one_mapping_are_errors() {
    for (data, key) in [
        (r#"{404: missing, "404": hidden}"#, "404"),
        (r#"nested: [{"true": enabled, true: hidden}]"#, "true"),
        (r#"codes: {<<: {500: oops}, 404: missing, "404": hidden}"#, "404"),
    ] {
        let output = render_file("duplicate.yml", data, "");
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(message.contains("duplicate") && message.contains(key), "{message}");
    }
}

#[test]
fn yaml_integer_limits_do_not_affect_quoted_ids_or_floats() {
    let id = "340282366920938463463374607431768211456";
    for n in ["340282366920938463463374607431768211455", "-170141183460469231731687303715884105728", "9223372036854775808", "-9223372036854775809"] {
        for data in [format!("id: {n}"), format!("list: [{{id: {n}}}]")] {
            let output = render_file("large.yml", &data, "");
            assert!(!output.status.success(), "{data}");
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(message.contains("64-bit"), "{message}");
        }
    }
    let data = format!("id: '{id}'\nf: 1e40\nbounds: [-9223372036854775808, 9223372036854775807]");
    success(render_file("ok.yml", &data, r#"${id} ${f == 1e40} ${bounds.join(",")}"#), &format!("{id} true -9223372036854775808,9223372036854775807"));
}

#[test]
fn yaml_plain_numbers_keep_their_types() {
    let data = "\u{feff}id: 007\nvalues: [0b11, +0o10, -0x10, 1.5, 2e3]\n";
    success(render_file("numbers.yaml", data, r#"${id == '007'} ${values.join(',')}"#), "true 3,8,-16,1.5,2000");
    for (value, problem) in [("0x8000000000000000", "64-bit"), ("!!int 340282366920938463463374607431768211456", "expected an integer")] {
        let result = render_file("big.yml", &format!("value: {value}"), "");
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(problem));
    }
}

#[test]
fn yaml_rejects_multiple_documents_and_excessive_nesting() {
    let nested = format!("x: {}1{}", "[".repeat(128), "]".repeat(128));
    for (text, problem) in [("x: 1\n---\ny: 2\n", "more than one document"), (nested.as_str(), "recursion limit")] {
        let output = render_file("bad.yml", text, "");
        assert!(!output.status.success());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains(problem), "{message}");
    }
}

#[test]
fn yaml_multiline_flow_collections_and_strings() {
    let data = r#"ports: [
  "80",
  "443"
]
jobs: [
  {name: test}
]
quoted: "first
second"
plain: [first
second]
"#;
    let template = r#"${ports.join(",")} ${jobs[0]["name"]} ${quoted} ${plain[0]}"#;
    success(render_file("layout.yml", data, template), "80,443 test first second first second");
}

#[test]
fn yaml_alias_expansion_respects_the_depth_limit() {
    let mut data = format!("a0: &a0 {}1{}\n", "[".repeat(120), "]".repeat(120));
    for i in 1..38 {
        data.push_str(&format!("a{i}: &a{i} {}*a{}{}\n", "[".repeat(120), i - 1, "]".repeat(120)));
    }
    let output = render_file("deep.yml", &data, "");
    assert_eq!(output.status.code(), Some(1), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stderr).contains("recursion limit"));
}

#[test]
fn yaml_rejects_excessive_alias_repetition() {
    let mut data = String::from("a0: &a0 1\n");
    for i in 1..20 {
        let prev = i - 1;
        data.push_str(&format!("a{i}: &a{i} [*a{prev}, *a{prev}]\n"));
    }
    let output = render_file("aliases.yml", &data, "");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("repetition limit"));
}

#[test]
fn yaml_overrides_skip_unsupported_values_before_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("overrides.yaml");
    fs::write(&path, "n: [null]\nid: 9223372036854775808\nlabel: id + n\n").unwrap();
    success(render(&["--expr-file", path.to_str().unwrap(), "--var", "id=A", "--var", "n=42"], "${label}"), "A42");
}

#[test]
fn yaml_keys_keep_their_scalar_spelling() {
    let data = "1.0: old\n2.0: new\nversions: {3.1: a, 3.10: b}\n";
    let template = r#"${vars["1.0"]} ${vars["2.0"]} ${versions["3.1"]} ${versions["3.10"]}"#;
    success(render_file("versions.yml", data, template), "old new a b");
}

#[test]
fn yaml_accepts_aliases_at_the_depth_limit_and_rejects_recursive_aliases() {
    let data = format!("a: &a {}1{}\nb: {}*a{}", "[".repeat(120), "]".repeat(120), "[".repeat(7), "]".repeat(7));
    success(render_file("boundary.yml", &data, "${b.length}"), "1");
    let output = render_file("cycle.yml", "x: &x [*x]", "");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("recursion limit"));
}

#[test]
fn yaml_quoted_and_tagged_scalars_keep_their_types() {
    let data = "text: !!str 42\ncount: !!int '42'\nport: !!float 42\noptions: {'<<': literal}\n";
    let template = r#"${text == "42"} ${count == 42} ${port == 42.0} ${options["<<"]}"#;
    success(render_file("typed.yaml", data, template), "true true true literal");
    let output = render_file("bad.yml", "n: !!int 1.5", "");
    assert_eq!(output.status.code(), Some(1));
}
