//! Java properties with UTF-8 input. Join physical lines before splitting keys
//! and values, then decode escape sequences in each field independently.
use anyhow::{Context, Result};

const SPACE: [char; 3] = [' ', '\t', '\x0c'];

pub(super) fn load(text: &str, mut assign: impl FnMut(String, String) -> Result<()>) -> Result<()> {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let mut lines = normalized.split(['\r', '\n']).enumerate();
    while let Some((index, first)) = lines.next() {
        let first = first.trim_start_matches(SPACE);
        if first.is_empty() || first.starts_with(['#', '!']) {
            continue;
        }

        let mut line = first.to_owned();
        while line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1 {
            line.pop();
            let Some((_, next)) = lines.next() else { break };
            line.push_str(next.trim_start_matches(SPACE));
        }
        if !line.is_empty() {
            let (key, value) = split_entry(&line);
            let mut parse = || assign(unescape(key)?, unescape(value)?);
            parse().with_context(|| format!("line {}", index + 1))?;
        }
    }
    Ok(())
}

fn split_entry(line: &str) -> (&str, &str) {
    let mut chars = line.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if SPACE.contains(&c) || matches!(c, '=' | ':') {
            let rest = line[i..].trim_start_matches(SPACE);
            let value = rest.strip_prefix(['=', ':']).unwrap_or(rest).trim_start_matches(SPACE);
            return (&line[..i], value);
        }
    }
    (line, "")
}

fn unescape(field: &str) -> Result<String> {
    if !field.contains('\\') {
        return Ok(field.to_owned());
    }
    // Each Java Unicode escape denotes one UTF-16 code unit. Decode the
    // complete sequence so adjacent high and low surrogates form one scalar.
    let mut units = Vec::new();
    let mut chars = field.chars();
    while let Some(mut c) = chars.next() {
        if c == '\\' {
            c = match chars.next().context("incomplete properties escape")? {
                'u' => {
                    let mut unit = 0u16;
                    for _ in 0..4 {
                        let digit = chars.next().and_then(|ch| ch.to_digit(16)).context("expected four hex digits after \\u")?;
                        unit = (unit << 4) | digit as u16;
                    }
                    units.push(unit);
                    continue;
                }
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                'f' => '\x0c',
                other => other,
            };
        }
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    String::from_utf16(&units).context("unpaired surrogate in properties escape")
}
