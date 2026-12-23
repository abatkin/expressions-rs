use super::*;
use crate::parser::tag::{self, Tag};
use crate::types::error::line_col;

struct Open {
    span: Range<usize>,
    index: usize,
    // The last predicate still needs a false target. Each completed
    // branch also needs a jump to the end of the entire conditional.
    predicate: Option<usize>,
    exits: Vec<usize>,
}

fn syntax(source: &str, span: Range<usize>, message: impl Into<String>) -> Error {
    Error::from(ErrorKind::Parse(message.into())).located(source, span)
}

fn directive(source: &str, code: &mut Vec<Op>, stack: &mut Vec<Open>, tag: Tag, span: Range<usize>, limit: usize) -> Result<()> {
    let index = code.len();
    if matches!(tag, Tag::If(_) | Tag::For(..)) {
        if stack.len() >= limit {
            return Err(syntax(source, span, format!("block nesting exceeds {limit} levels")));
        }
        let predicate = matches!(tag, Tag::If(_)).then_some(index);
        stack.push(Open { span, index, predicate, exits: Vec::new() });
        code.push(match tag {
            Tag::If(expr) => Op::Test(expr, 0),
            Tag::For(names, expr) => Op::For { names, expr, end: 0 },
            _ => unreachable!(),
        });
        return Ok(());
    }
    let unexpected = || format!("unexpected {}", &source[span.clone()]);
    let Some(open) = stack.last_mut() else {
        return Err(syntax(source, span.clone(), unexpected()));
    };
    match (&mut code[open.index], tag) {
        (Op::For { end, .. }, Tag::EndFor) => {
            *end = index + 1;
            code.push(Op::Next(open.index));
        }
        (Op::Test(..), Tag::EndIf) => {
            if let Some(test) = open.predicate {
                code[test].set_target(index);
            }
            for &exit in &open.exits {
                code[exit].set_target(index);
            }
        }
        (Op::Test(..), branch @ (Tag::Else | Tag::Elif(_))) if open.predicate.is_some() => {
            code[open.predicate.take().unwrap()].set_target(index + 1);
            open.exits.push(index);
            code.push(Op::Jump(0));
            if let Tag::Elif(expr) = branch {
                open.predicate = Some(index + 1);
                code.push(Op::Test(expr, 0));
            }
            return Ok(());
        }
        _ => {
            let line = line_col(source, open.span.start).0;
            return Err(syntax(source, span.clone(), format!("{} for block opened on line {line}", unexpected())));
        }
    }
    stack.pop();
    Ok(())
}

impl Op {
    fn set_target(&mut self, target: usize) {
        match self {
            Self::Test(_, dest) | Self::Jump(dest) => *dest = target,
            _ => unreachable!(),
        }
    }
}

// Look only at adjacent horizontal whitespace. Another tag on either
// side prevents trimming, even when that tag itself emits nothing.
fn standalone(source: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let before = source[..start].trim_end_matches([' ', '\t']);
    if !before.is_empty() && !before.ends_with('\n') {
        return None;
    }
    let after = source[end..].trim_start_matches([' ', '\t']);
    let rest = if after.is_empty() { after } else { after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n'))? };
    Some(before.len()..source.len() - rest.len())
}

pub(super) fn compile(source: &Arc<str>, options: &parser::ParseOptions) -> Result<Vec<Op>> {
    let mut code = Vec::new();
    let mut stack = Vec::new();
    let mut pos = 0;
    while pos < source.len() {
        let next = source[pos..].match_indices(['$', '{']).map(|(i, _)| pos + i).find(|&i| {
            let tail = &source[i..];
            tail.starts_with("${") || tail.starts_with("$${") || tail.starts_with("{%") || tail.starts_with("{#")
        });
        let Some(start) = next else {
            code.push(Op::Text(pos..source.len()));
            break;
        };
        let tail = &source[start..];
        let mut literal_end = start;
        let (end, op, tag) = if tail.starts_with("$${") || tail.starts_with("{%%") || tail.starts_with("{##") {
            (start + 3, Some(Op::Escape(start..start + 3)), None)
        } else if tail.starts_with("${") {
            let (expr, n) = parser::parse_internal(source, start + 2, parser::ExprMode::Interpolation, options)?;
            let end = start + 2 + n;
            (end, Some(Op::Print(expr, start..end)), None)
        } else if let Some(comment) = tail.strip_prefix("{#") {
            let n = comment.find("#}").ok_or_else(|| syntax(source, start..start + 2, "unclosed comment"))?;
            (start + 4 + n, None, None)
        } else {
            let (tag, end) = tag::parse(source, start + 2, options)?;
            (end, None, Some(tag))
        };
        let mut resume = end;
        if op.is_none()
            && let Some(line) = standalone(source, start, end)
        {
            literal_end = line.start;
            resume = line.end;
        }
        if pos < literal_end {
            code.push(Op::Text(pos..literal_end));
        }
        if let Some(op) = op {
            code.push(op);
        }
        if let Some(tag) = tag {
            directive(source, &mut code, &mut stack, tag, start..end, options.max_block_depth)?;
        }
        pos = resume;
    }
    if let Some(open) = stack.pop() {
        return Err(syntax(source, open.span, "unclosed block"));
    }
    Ok(code)
}
