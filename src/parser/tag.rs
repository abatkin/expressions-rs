//! Directive headers share the expression parser's token stream.
use super::*;

pub(crate) enum Tag {
    If(Expression),
    Elif(Expression),
    Else,
    EndIf,
    For(Vec<String>, Expression),
    EndFor,
}

pub(crate) fn parse(source: &Arc<str>, offset: usize, options: &ParseOptions) -> Result<(Tag, usize)> {
    let mut parser = Parser::new(source, offset, ExprMode::BlockTag, options);
    let keyword = parser.expect(Tok::Ident, "a directive")?;
    let word = parser.lexer.text(keyword);
    let names = match word {
        "if" | "elif" => Vec::new(),
        "for" => {
            let first = parser.expect(Tok::Ident, "a loop variable")?;
            let mut names = vec![parser.lexer.text(first).to_owned()];
            if parser.eat(Tok::Comma)?.is_some() {
                let second = parser.expect(Tok::Ident, "a loop variable")?;
                let name = parser.lexer.text(second);
                if name == names[0] {
                    return Err(parse_error(source, second.span(), "duplicate loop variable".into()));
                }
                names.push(name.to_owned());
            }
            let token = parser.expect(Tok::Ident, "'in'")?;
            if parser.lexer.text(token) != "in" {
                return Err(parser.expected("'in'", token));
            }
            names
        }
        _ => {
            let tag = match word {
                "else" => Tag::Else,
                "endif" => Tag::EndIf,
                "endfor" => Tag::EndFor,
                _ => return Err(parse_error(source, keyword.span(), format!("unknown directive '{word}'"))),
            };
            return Ok((tag, parser.expect(Tok::BlockEnd, "'%}'")?.end));
        }
    };
    let end = parser.run()?;
    let expr = Expression::from_nodes(source.clone(), parser.nodes);
    let tag = match word {
        "if" => Tag::If(expr),
        "elif" => Tag::Elif(expr),
        _ => Tag::For(names, expr),
    };
    Ok((tag, end))
}
