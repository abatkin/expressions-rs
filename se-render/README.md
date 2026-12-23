# se-render

Render a [Simple Expressions block template](../README.md#block-templates) from a file or stdin.
Install from the repository root with `cargo install --path se-render`, or use
`cargo run -p se-render --` in place of `se-render`.

```sh
printf '%s\n' '{% for port in ports %}' '${host}:${port}' '{% endfor %}' |
  se-render --var host=localhost --expr 'ports=[80, 443]'
# localhost:80
# localhost:443
```

Omit the template filename or pass `-` for stdin. Output goes to stdout with
no extra newline. Use `-o FILE` to write to a file. A parse or evaluation
error goes to stderr, exits with a nonzero status and leaves the output
file untouched. Inputs are UTF-8. The renderer does no application-specific
escaping. Use trusted templates and expression files, since loops and output
are unlimited by default.

## Mix data and expressions

Run this example from the repository root.

```sh
se-render --var-file se-render/examples/order.json \
  --expr-file se-render/examples/totals.properties \
  --var name=Ada --expr qty=3 se-render/examples/receipt.txt
# Ada owes 41 USD (new, sale)
```

[order.json](examples/order.json) supplies a default name of Guest and
an item priced at 12. [totals.properties](examples/totals.properties)
uses the quantity from the command line, then adds shipping.

```properties
subtotal = item["price"] * qty
total = subtotal + 5
```

[receipt.txt](examples/receipt.txt) uses the result and joins the tags
from the JSON list.

```text
${name} owes ${total} USD (${item["tags"].join(", ")})
```

## Variable rules

All four flags are repeatable. The order of evaluation is as follows.

1. `--var NAME=TEXT` sets a literal string. Only the first equals sign
   splits the assignment. For example, `--var code=007` keeps both zeros.
2. `--expr NAME=EXPR` evaluates a typed expression. Each expression sees
   all `--var` values and earlier `--expr` results. For example,
   `--expr 'config={"debug":true,"ports":[80,443]}'` creates a dictionary.
3. `--var-file FILE` and `--expr-file FILE` load in command-line order.
   Command-line assignments win, so file entries for those names are
   skipped. Otherwise a later assignment replaces the entire earlier value.
   Expressions see the values in effect at that point. Forward references
   fail and later changes do not recompute earlier results.

File extensions select the parser. Use a top-level mapping with unique
keys in JSON, YAML (`.yaml` or `.yml`) or TOML. Use `.properties`
for Java-style key/value pairs with comments, continuations and escapes.
Java Unicode escapes support UTF-16 surrogate pairs such as `\uD83D\uDE00`.
A leading UTF-8 byte order mark is ignored in properties and YAML files.

YAML keys keep their spelling at every level. For example, `3.1` and `3.10`
are distinct keys, and `1.0` is available as `vars["1.0"]`. Keys that
collide after conversion, such as `404` and `"404"`, cause an error.

Quote numeric IDs to keep every digit. The renderer accepts signed 64-bit
integers. When an unquoted decimal exceeds the 128-bit integer range,
`yaml_serde` may interpret it as a float and lose precision.
Zero-padded decimals such as `007` stay strings.

A YAML `<<` key with a mapping or list of mappings inserts inherited keys
at that position, even when the key is quoted. Explicit keys keep their
own positions and take precedence over inherited keys. Earlier mappings
in a list take precedence over later ones. Repeated numeric or boolean
keys in a merge are rejected because the loader cannot distinguish
quoted and unquoted spellings. The parser limits nesting to 128 levels,
including alias targets, and rejects excessive alias repetition.

Access a key such as `app.name` through `vars["app.name"]`. The special
name `vars` exposes all input bindings, including `vars["vars"]` if defined.

- `--var-file` keeps strings literal, including text such as `${x}`.
  Properties values are strings. Structured files also support booleans,
  signed 64-bit integers, floats, lists and dictionaries. TOML dates and
  times become strings. The expression language has no null value.
- `--expr-file` evaluates each top-level string as a bare expression.
  Write `label = 'hello'` in an expression properties file for a literal
  string. Native non-string values and data inside collections stay literal.
  Entries are evaluated in file order. Prefer properties for dependent
  expressions if other tools might reorder mapping keys.
