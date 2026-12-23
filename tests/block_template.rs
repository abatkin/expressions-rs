use simple_expressions::{
    evaluator::VariableResolver,
    parser::ParseOptions,
    template::{BlockTemplate, EvalLimits, Template},
    types::{
        coerce::{Coercions, Number, STANDARD},
        error::{ErrorKind, Result},
        list,
        value::Value,
    },
};
use std::cell::RefCell;
struct Empty;
impl VariableResolver for Empty {
    fn resolve(&self, _: &str) -> Option<Value> {
        None
    }
}
fn render(s: &str) -> String {
    BlockTemplate::parse(s).unwrap().evaluate(&Empty).unwrap()
}

#[test]
fn delimiters_and_laziness() {
    for s in [
        "{% if 10 % 3 == 1%}ok{% endif %}",
        r#"{% if "%}" == "%}" %}ok{% endif %}"#,
        "{% if true // } still a comment %}ok{% endif %}",
        "{% if true // comment\n && true %}ok{% endif %}",
        "{# ${oops} {# #}ok",
        "{% if false %}${missing}{% elif true %}ok{% elif missing %}x{% else %}${bad}{% endif %}",
        "{% if 0 %}x{% elif false %}y{% else %}ok{% endif %}",
    ] {
        assert_eq!(render(s), "ok");
    }
    assert_eq!(render("$${#arr[@]}{%%{##"), "${#arr[@]}{%{#");
    assert_eq!(Template::parse("{% if x %}{#foo#}").unwrap().as_literal(), Some("{% if x %}{#foo#}"));
    assert!(BlockTemplate::parse("{% if false %}${1 + }{% endif %}").is_err());
}

#[test]
fn whitespace() {
    for nl in ["\n", "\r\n"] {
        for end in [nl, ""] {
            for inside in ["", nl] {
                let comment = format!("{{# a{inside} b #}}");
                let open = format!("{{% if {inside}true %}}");
                let close = format!("{{% endif{inside} %}}");
                assert_eq!(render(&format!("a{nl} \t{open} \t{nl} ${{1}} {nl}\t{close} {end}")), format!("a{nl} 1 {nl}"));
                assert_eq!(render(&format!("a{nl} \t{comment}\t{end}")), format!("a{nl}"));
                assert_eq!(render(&format!("x {comment} \t{nl} {comment} y")), format!("x  \t{nl}  y"));
                assert_eq!(render(&format!("x {open} \t{nl} {close} y")), format!("x  \t{nl}  y"));
                assert_eq!(render(&format!("{open}{nl}x{nl}{close} {comment}{end}")), format!("x{nl} {end}"));
            }
        }
    }
}

#[test]
fn loops() {
    assert_eq!(render(r#"{% for i,m in [{"id":"a"},{"id":"b"}] %}${i}${m["id"]}{% endfor %}"#), "0a1b");
    assert_eq!(render(r#"{% for k,v in {"z":2,"a":1} %}${k}${v}{% endfor %}"#), "a1z2");
    assert_eq!(render("{% for x in [1,2] %}${x}{% for x in [x+2] %}${x}{% endfor %}${x}{% endfor %}"), "131242");
    for source in ["x in []", "i,x in []", "k,v in {}"] {
        assert_eq!(render(&format!("{{% for {source} %}}${{bad}}{{% endfor %}}")), "");
    }
    for source in ["{}", r#"{"x":1}"#, r#""abc""#, "1", "false"] {
        let s = format!("a\n{{% for x in {source} %}}{{% endfor %}}");
        let e = BlockTemplate::parse(&s).unwrap().evaluate(&Empty).unwrap_err();
        assert!(matches!(e.kind(), ErrorKind::NotIterable(_)));
        assert_eq!(&s[e.location().unwrap().span()], source);
    }
}

#[test]
fn inspect_before_render() {
    struct Vars(RefCell<Vec<String>>, usize);
    impl VariableResolver for Vars {
        fn resolve(&self, name: &str) -> Option<Value> {
            self.0.borrow_mut().push(name.into());
            match name {
                "x" => Some(list::new(vec![Value::from("a"); self.1])),
                "env" => Some("abc".into()),
                _ => panic!("unexpected lookup {name}"),
            }
        }
    }
    let t = BlockTemplate::parse("{% for x in x %}${x}:${env.HOME}{% endfor %}").unwrap();
    assert_eq!(t.references().map(|r| &t.source()[r.span()]).collect::<Vec<_>>(), ["x", "env.HOME"]);
    let t = BlockTemplate::parse("{% for x in x %}${x}:${env.length}{% if false %}${x.toUpper()}${other}{% endif %}{% endfor %}").unwrap();
    let names = t.references().map(|r| r.root()).collect::<Vec<_>>();
    assert_eq!(names, ["x", "env", "other"]);
    assert_eq!(t.calls().count(), 1);
    for n in [0, 1, 5] {
        let vars = Vars(Default::default(), n);
        assert_eq!(t.evaluate(&vars).unwrap(), "a:3".repeat(n));
        let reads = vars.0.borrow();
        assert!(reads.iter().all(|s| names.contains(&s.as_str())));
        assert_eq!(reads.iter().filter(|s| *s == "x").count(), 1);
    }
}

#[test]
fn locations() {
    for s in [
        "{#",
        "{% unknown %}",
        "{% if true %}",
        "{% else %}",
        "{% endif %}",
        "{% for x,x in [] %}",
        "{% for true in [] %}",
        "{% for x,false in [] %}",
        "{% if true %}{% else %}{% elif true %}",
    ] {
        let e = BlockTemplate::parse(&format!("first\n  {s}")).unwrap_err();
        assert!(matches!(e.kind(), ErrorKind::Parse(_)));
        assert_eq!(e.location().unwrap().line, 2);
    }
    let e = BlockTemplate::parse("first\n{% if true %}\n  {% endfor %}").unwrap_err();
    let loc = e.location().unwrap();
    assert_eq!((loc.line, loc.column), (3, 3));
    assert!(e.to_string().contains("line 2"));
    for expr in ["missing", r#""abc""#] {
        let s = format!("α\n  {{% if {expr} %}}{{% endif %}}");
        let e = BlockTemplate::parse(&s).unwrap().evaluate(&Empty).unwrap_err();
        let loc = e.location().unwrap();
        assert_eq!((loc.line, loc.column), (2, 9));
        assert_eq!(&s[loc.span()], expr);
    }
}

#[test]
fn host_policy_and_render() {
    struct Policy;
    impl Coercions for Policy {
        fn to_bool(&self, _: &Value) -> Result<bool> {
            Ok(true)
        }
        fn to_number(&self, v: &Value) -> Result<Number> {
            STANDARD.to_number(v)
        }
    }
    let t = BlockTemplate::parse("{% if false %}{% for x in [1,2] %}${x}{% endfor %}{% endif %}").unwrap();
    let mut calls = 0;
    assert_eq!(
        t.evaluate_rendered(&Empty, &Policy, |v| {
            calls += 1;
            Ok(format!("[{v}]"))
        })
        .unwrap(),
        "[1][2]"
    );
    assert_eq!(calls, 2);
    let host = Template::parse("${").unwrap_err();
    let e = t.evaluate_rendered(&Empty, &Policy, |_| Err(host.clone())).unwrap_err();
    assert_eq!(e.cause(), Some(&host));
    assert_eq!(&t.source()[e.location().unwrap().span()], "${x}");
}

#[test]
fn shared_budgets() {
    let t = BlockTemplate::parse("{% for x in [1,2] %}é{% for y in [3,4] %}${y}{% endfor %}{% endfor %}").unwrap();
    let exact = EvalLimits::default().with_max_iterations(6).with_max_output_bytes(8);
    let run = |limits| t.clone().with_limits(limits).evaluate(&Empty);
    assert_eq!(run(exact).unwrap(), "é34é34");
    for (limits, span) in [(exact.with_max_iterations(5), "[3,4]"), (exact.with_max_output_bytes(7), "${y}"), (exact.with_max_output_bytes(5), "é")] {
        let e = run(limits).unwrap_err();
        assert!(matches!(e.kind(), ErrorKind::LimitExceeded(_)));
        assert_eq!(&t.source()[e.location().unwrap().span()], span);
    }
    assert!(BlockTemplate::parse("{% for x in [1] %}{% endfor %}").unwrap().with_limits(exact.with_max_iterations(0)).evaluate(&Empty).is_err());
}

#[test]
fn depth() {
    for options in [ParseOptions::default(), ParseOptions::default().with_max_block_depth(2)] {
        let n = options.max_block_depth;
        let prefix = "{% for x in [1] %}".repeat(n - 1) + "{% if false %}{% elif true %}";
        let suffix = "{% else %}{% endif %}".to_owned() + &"{% endfor %}".repeat(n - 1);
        let t = BlockTemplate::parse_with(&format!("{prefix}ok{suffix}"), &options).unwrap();
        assert_eq!(t.evaluate(&Empty).unwrap(), "ok");
        let e = BlockTemplate::parse_with(&format!("{prefix}{{% if true %}}{suffix}"), &options).unwrap_err();
        assert_eq!(e.location().unwrap().offset, prefix.len());
    }
    assert_eq!(ParseOptions::default().max_block_depth, 256);
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let n = 10000;
            let s = "{% if true %}{% for x in [1] %}".repeat(n) + "ok" + &"{% endfor %}{% endif %}".repeat(n);
            let t = BlockTemplate::parse_with(&s, &ParseOptions::default().with_max_block_depth(2 * n)).unwrap();
            assert_eq!(t.clone().evaluate(&Empty).unwrap(), "ok");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn host_objects_cannot_opt_into_iteration_by_reporting_a_list() {
    use simple_expressions::types::{list::ListObject, object::Object};
    use std::{any::Any, rc::Rc};

    struct Host(ListObject);
    impl Object for Host {
        fn type_name(&self) -> &'static str {
            "list"
        }
        fn as_any(&self) -> &dyn Any {
            &self.0
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            &mut self.0
        }
    }
    struct Vars;
    impl VariableResolver for Vars {
        fn resolve(&self, _: &str) -> Option<Value> {
            Some(Value::Object(Rc::new(Host(ListObject::new(vec![])))))
        }
    }
    let t = BlockTemplate::parse("{% for x in host %}bad{% endfor %}").unwrap();
    let e = t.evaluate(&Vars).unwrap_err();
    assert!(matches!(e.kind(), ErrorKind::NotIterable(_)));
    assert_eq!(&t.source()[e.location().unwrap().span()], "host");
}

#[test]
fn loop_bindings_end_at_endfor() {
    struct Vars;
    impl VariableResolver for Vars {
        fn resolve(&self, name: &str) -> Option<Value> {
            match name {
                "x" => Some("outer".into()),
                "loop" => Some("${literal}".into()),
                _ => None,
            }
        }
    }
    let t = BlockTemplate::parse("{% for i,x in [1] %}${i}${x}${loop}{% endfor %}${x}").unwrap();
    assert_eq!(t.references().map(|r| r.root()).collect::<Vec<_>>(), ["loop", "x"]);
    assert_eq!(t.evaluate(&Vars).unwrap(), "01${literal}outer");
}

#[test]
fn failed_render_drops_inner_loop_before_outer_loop() {
    use simple_expressions::types::object::Object;
    use std::{any::Any, rc::Rc};

    type Log = Rc<RefCell<Vec<&'static str>>>;
    struct Item(&'static str, Log);
    impl Object for Item {
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }
    impl Drop for Item {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    struct Vars(Log);
    impl VariableResolver for Vars {
        fn resolve(&self, name: &str) -> Option<Value> {
            let item = |label| Value::Object(Rc::new(Item(label, self.0.clone())));
            match name {
                "outer" => Some(list::new(vec![item("outer")])),
                // Only the cursor holds the second item when rendering fails.
                "inner" => Some(list::new(vec![item("inner"), item("unvisited")])),
                _ => None,
            }
        }
    }

    let vars = Vars(Log::default());
    let t = BlockTemplate::parse("{% for a in outer %}{% for b in inner %}${missing}{% endfor %}{% endfor %}").unwrap();
    let err = t.evaluate(&vars).unwrap_err();
    assert!(matches!(err.kind(), ErrorKind::ResolveFailed(name) if name == "missing"));
    assert_eq!(*vars.0.borrow(), ["inner", "unvisited", "outer"]);
}
