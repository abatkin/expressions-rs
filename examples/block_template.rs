use simple_expressions::{
    evaluator::{Evaluator, VariableResolver},
    parser::parse_expression,
    template::{BlockTemplate, EvalLimits},
    types::{error::Result, list, value::Value},
};

struct Vars(Value);
impl VariableResolver for Vars {
    fn resolve(&self, name: &str) -> Option<Value> {
        (name == "models").then(|| self.0.clone())
    }
}

fn main() -> Result<()> {
    let template = BlockTemplate::parse("{% for model in models %}\nmodel = ${model}\n{% endfor %}\n")?.with_limits(EvalLimits::default().with_max_iterations(100).with_max_output_bytes(4096));
    assert_eq!(template.references().map(|r| r.root()).collect::<Vec<_>>(), ["models"]);
    assert_eq!(template.calls().count(), 0);

    let vars = Vars(list::new(vec!["alpha".into(), "beta".into()]));
    let models = Evaluator::new(&vars).evaluate(&parse_expression("models")?)?;
    assert_eq!(models.type_name(), "list");
    let text = template.evaluate(&vars)?;
    assert_eq!(text, "model = alpha\nmodel = beta\n");
    print!("{text}");
    Ok(())
}
