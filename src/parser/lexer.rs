//! Splits source text into tokens for the parser, and decodes literals.

use std::ops::Range;

use super::ExprMode;
use crate::types::error::{Error, ErrorKind, Result};
use crate::types::primitive::Primitive;

/// A parse error at bytes `span` of `source`.
pub(super) fn parse_error(source: &str, span: Range<usize>, message: String) -> Error {
    Error::from(ErrorKind::Parse(message)).located(source, span)
}

/// The kinds of token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tok {
    Int,
    Float,
    Str,
    Ident,
    True,
    False,
    Bang,
    Minus,
    Plus,
    Star,
    Slash,
    Percent,
    BlockEnd,
    Caret,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Dot,
    /// The end of the source.
    End,
}

impl Tok {
    /// Whether an operand can start with this token.
    pub(super) fn starts_operand(self) -> bool {
        matches!(self, Tok::Bang | Tok::Minus) || self.starts_primary()
    }

    /// Whether a literal, variable or bracketed expression can start with this token.
    pub(super) fn starts_primary(self) -> bool {
        matches!(self, Tok::Int | Tok::Float | Tok::Str | Tok::Ident | Tok::True | Tok::False | Tok::LParen | Tok::LBracket | Tok::LBrace)
    }
}

/// A token and where it is.
#[derive(Clone, Copy, Debug)]
pub(super) struct Token {
    pub(super) tok: Tok,
    /// Byte offsets into the whole source.
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Token {
    pub(super) fn span(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// Splits the source into tokens, one at a time, skipping whitespace and
/// comments. Lazy, so a template's text after an interpolation is never read
/// as tokens.
pub(super) struct Lexer<'a> {
    /// The whole source; positions are offsets into it.
    src: &'a str,
    pos: usize,
    pub(super) mode: ExprMode,
    peeked: Option<Token>,
}

impl<'a> Lexer<'a> {
    /// Reads `src` from byte `pos`.
    pub(super) fn new(src: &'a str, pos: usize, mode: ExprMode) -> Self {
        Lexer { src, pos, mode, peeked: None }
    }

    /// The whole source, which token positions are offsets into.
    pub(super) fn source(&self) -> &'a str {
        self.src
    }

    /// The next token, without consuming it.
    pub(super) fn peek(&mut self) -> Result<Token> {
        match self.peeked {
            Some(token) => Ok(token),
            None => {
                let token = self.lex()?;
                self.peeked = Some(token);
                Ok(token)
            }
        }
    }

    /// The next token, consumed.
    pub(super) fn next(&mut self) -> Result<Token> {
        let token = self.peek()?;
        self.peeked = None;
        Ok(token)
    }

    /// The token's text in the source.
    pub(super) fn text(&self, token: Token) -> &'a str {
        &self.src[token.span()]
    }

    /// The value of a literal token: a number, string or boolean.
    pub(super) fn literal(&self, token: Token) -> Result<Primitive> {
        let text = self.text(token);
        let error = |message| parse_error(self.src, token.span(), message);
        match token.tok {
            Tok::Int => text.parse().map(Primitive::Int).map_err(|_| error(format!("integer literal out of range for a 64-bit signed integer: {}", text))),
            Tok::Float => text.parse().map(Primitive::Float).map_err(|_| error(format!("invalid float literal: {}", text))),
            Tok::Str => unescape_string(self.src, token.span()).map(Primitive::Str),
            Tok::True => Ok(Primitive::Bool(true)),
            Tok::False => Ok(Primitive::Bool(false)),
            other => unreachable!("not a literal: {:?}", other),
        }
    }

    /// Skips spaces, tabs, line breaks and comments.
    ///
    /// A line break is `"\n"` or `"\r\n"`. A lone `"\r"` is not one, and so is
    /// not whitespace either: lines are counted by `"\n"`, so accepting it would
    /// put the line an error reports out of step with what the user sees.
    ///
    /// A comment runs from `//` to the next line break, or inside `${...}` to
    /// the next `}` if that comes first; the line break or `}` is not part of it.
    fn skip_trivia(&mut self) {
        let b = self.src.as_bytes();
        loop {
            match b.get(self.pos) {
                Some(b' ' | b'\t' | b'\n') => self.pos += 1,
                Some(b'\r') if b.get(self.pos + 1) == Some(&b'\n') => self.pos += 2,
                Some(b'/') if b.get(self.pos + 1) == Some(&b'/') => {
                    self.pos += 2;
                    // Stops only at ASCII bytes or the end, so always on a character boundary.
                    while !self.mode.ends_comment(b, self.pos) {
                        self.pos += 1;
                    }
                }
                _ => return,
            }
        }
    }

    fn lex(&mut self) -> Result<Token> {
        self.skip_trivia();
        let b = self.src.as_bytes();
        let start = self.pos;
        let at = |i: usize| b.get(start + i).copied();
        let Some(c) = at(0) else {
            return Ok(Token { tok: Tok::End, start, end: start });
        };
        let (tok, len) = match c {
            b'0'..=b'9' => return Ok(self.number()),
            b'.' if at(1).is_some_and(|c| c.is_ascii_digit()) => return Ok(self.number()),
            b'\'' | b'"' => return self.string(),
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let len = b[start..].iter().position(|c| !(c.is_ascii_alphanumeric() || *c == b'_')).unwrap_or(b.len() - start);
                let tok = match &self.src[start..start + len] {
                    "true" => Tok::True,
                    "false" => Tok::False,
                    _ => Tok::Ident,
                };
                (tok, len)
            }
            b'(' => (Tok::LParen, 1),
            b')' => (Tok::RParen, 1),
            b'[' => (Tok::LBracket, 1),
            b']' => (Tok::RBracket, 1),
            b'{' => (Tok::LBrace, 1),
            b'}' => (Tok::RBrace, 1),
            b',' => (Tok::Comma, 1),
            b':' => (Tok::Colon, 1),
            b'.' => (Tok::Dot, 1),
            b'+' => (Tok::Plus, 1),
            b'-' => (Tok::Minus, 1),
            b'*' => (Tok::Star, 1),
            b'/' => (Tok::Slash, 1),
            b'%' if matches!(self.mode, ExprMode::BlockTag) && at(1) == Some(b'}') => (Tok::BlockEnd, 2),
            b'%' => (Tok::Percent, 1),
            b'^' => (Tok::Caret, 1),
            b'!' if at(1) == Some(b'=') => (Tok::NotEq, 2),
            b'!' => (Tok::Bang, 1),
            b'=' if at(1) == Some(b'=') => (Tok::EqEq, 2),
            b'<' if at(1) == Some(b'=') => (Tok::Le, 2),
            b'<' => (Tok::Lt, 1),
            b'>' if at(1) == Some(b'=') => (Tok::Ge, 2),
            b'>' => (Tok::Gt, 1),
            b'&' if at(1) == Some(b'&') => (Tok::AndAnd, 2),
            b'|' if at(1) == Some(b'|') => (Tok::OrOr, 2),
            _ => {
                let c = self.src[start..].chars().next().expect("not at the end");
                return Err(parse_error(self.src, start..start + c.len_utf8(), format!("unexpected character {:?}", c)));
            }
        };
        self.pos = start + len;
        Ok(Token { tok, start, end: self.pos })
    }

    /// An integer (`12`) or a float (`1.5`, `.5`, `1e10`, `1.5e-3`). A point
    /// must have digits after it, and an exponent at least one digit, or they
    /// are not part of the number.
    fn number(&mut self) -> Token {
        let b = self.src.as_bytes();
        let digit = |i: usize| b.get(i).is_some_and(|c| c.is_ascii_digit());
        let digits = |mut i: usize| {
            while digit(i) {
                i += 1;
            }
            i
        };
        let start = self.pos;
        let mut end = digits(start);
        let mut float = false;
        if b.get(end) == Some(&b'.') && digit(end + 1) {
            end = digits(end + 1);
            float = true;
        }
        if matches!(b.get(end), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(b.get(end + 1), Some(b'+' | b'-')));
            if digit(end + 1 + sign) {
                end = digits(end + 1 + sign);
                float = true;
            }
        }
        self.pos = end;
        Token {
            tok: if float { Tok::Float } else { Tok::Int },
            start,
            end,
        }
    }

    /// A string literal, quotes included. Escapes are only skipped over here, so
    /// that an escaped quote does not end the literal; [`unescape_string`]
    /// interprets them.
    fn string(&mut self) -> Result<Token> {
        let b = self.src.as_bytes();
        let start = self.pos;
        let quote = b[start];
        // Only ASCII bytes are compared, so `end` stays on a character boundary.
        let mut end = start + 1;
        loop {
            match b.get(end) {
                None => return Err(parse_error(self.src, start..start + 1, "unterminated string literal".to_string())),
                Some(&c) if c == quote => break,
                Some(b'\\') if b.get(end + 1).is_some_and(|&c| c == b'n' || c == b'\\' || c == quote) => end += 2,
                Some(_) => end += 1,
            }
        }
        self.pos = end + 1;
        Ok(Token { tok: Tok::Str, start, end: self.pos })
    }
}

/// The value of the string literal at bytes `span` of `source`, quotes included.
fn unescape_string(source: &str, span: Range<usize>) -> Result<String> {
    // The lexer guarantees matching single-byte quotes around the contents.
    let src = &source[span.clone()];
    let escape_char = src.chars().next().unwrap();
    let inner = &src[1..src.len() - 1];
    // Offsets from `char_indices` are into `inner`, so shift past the open quote to
    // point at the backslash in the source.
    let inner_start = span.start + 1;

    // Escape errors are located at the backslash, `i` bytes into `inner`.
    let fail = |i: usize, message: String| {
        let at = inner_start + i;
        parse_error(source, at..at, message)
    };

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, next)) if next == escape_char => out.push(escape_char),
                Some((_, 'u')) => {
                    // Exactly four hexadecimal digits, checked one at a time: a sign
                    // or a non-ASCII digit is not one.
                    let mut code = 0;
                    for _ in 0..4 {
                        match chars.next().and_then(|(_, digit)| digit.to_digit(16)) {
                            Some(digit) => code = code * 16 + digit,
                            None => return Err(fail(i, "invalid Unicode escape: expected four hexadecimal digits after \\u".to_string())),
                        }
                    }
                    match char::from_u32(code) {
                        Some(c) => out.push(c),
                        None => return Err(fail(i, format!("invalid Unicode escape: \\u{:04X} is a surrogate", code))),
                    }
                }
                Some((_, next)) => return Err(fail(i, format!("unknown escape sequence: \\{}", next))),
                None => return Err(fail(i, "string literal ends in a trailing backslash".to_string())),
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Tok::*;

    /// Every token of `src`, with its text, up to the end.
    fn lex(src: &str, mode: ExprMode) -> Vec<(Tok, &str)> {
        let mut lexer = Lexer::new(src, 0, mode);
        let mut tokens = Vec::new();
        loop {
            let token = lexer.next().unwrap_or_else(|e| panic!("{:?}: {}", src, e));
            if token.tok == End {
                return tokens;
            }
            tokens.push((token.tok, lexer.text(token)));
        }
    }

    fn tokens(src: &str) -> Vec<(Tok, &str)> {
        lex(src, ExprMode::Standalone)
    }

    /// The message and span of the first error in `src`.
    fn lex_error(src: &str) -> (String, Range<usize>) {
        let mut lexer = Lexer::new(src, 0, ExprMode::Standalone);
        loop {
            match lexer.next() {
                Ok(token) if token.tok == End => panic!("no error in {:?}", src),
                Ok(_) => {}
                Err(err) => return failure(err),
            }
        }
    }

    fn failure(err: Error) -> (String, Range<usize>) {
        let span = err.location().expect("located").span();
        match err.into_kind() {
            ErrorKind::Parse(message) => (message, span),
            other => panic!("expected a parse error, got: {:?}", other),
        }
    }

    /// The value of `src`, a single literal.
    fn literal(src: &str) -> Result<Primitive> {
        let mut lexer = Lexer::new(src, 0, ExprMode::Standalone);
        let token = lexer.next().unwrap();
        assert_eq!(lexer.next().unwrap().tok, End, "{:?} is one token", src);
        lexer.literal(token)
    }

    #[test]
    fn operators_take_the_longest_match() {
        assert_eq!(
            tokens("a<=b!=c==d>=e<f>g&&h||i"),
            [
                (Ident, "a"),
                (Le, "<="),
                (Ident, "b"),
                (NotEq, "!="),
                (Ident, "c"),
                (EqEq, "=="),
                (Ident, "d"),
                (Ge, ">="),
                (Ident, "e"),
                (Lt, "<"),
                (Ident, "f"),
                (Gt, ">"),
                (Ident, "g"),
                (AndAnd, "&&"),
                (Ident, "h"),
                (OrOr, "||"),
                (Ident, "i")
            ]
        );
        assert_eq!(tokens("--!!x"), [(Minus, "-"), (Minus, "-"), (Bang, "!"), (Bang, "!"), (Ident, "x")]);
        assert_eq!(
            tokens("+*/%^(){}[],:."),
            [
                (Plus, "+"),
                (Star, "*"),
                (Slash, "/"),
                (Percent, "%"),
                (Caret, "^"),
                (LParen, "("),
                (RParen, ")"),
                (LBrace, "{"),
                (RBrace, "}"),
                (LBracket, "["),
                (RBracket, "]"),
                (Comma, ","),
                (Colon, ":"),
                (Dot, ".")
            ]
        );
    }

    #[test]
    fn characters_that_start_no_token_are_errors() {
        for (src, message, span) in [
            ("=", "unexpected character '='", 0..1),
            ("a & b", "unexpected character '&'", 2..3),
            ("a | b", "unexpected character '|'", 2..3),
            ("@", "unexpected character '@'", 0..1),
            // the whole character, so the span stays on character boundaries
            ("1 + é", "unexpected character 'é'", 4..6),
        ] {
            assert_eq!(lex_error(src), (message.to_string(), span), "input: {:?}", src);
        }
    }

    /// A point needs digits after it, and an exponent at least one digit, or they
    /// are not part of the number.
    #[test]
    fn numbers() {
        for (src, expected) in [
            ("12", vec![(Int, "12")]),
            ("1.5", vec![(Float, "1.5")]),
            (".5", vec![(Float, ".5")]),
            ("1e3", vec![(Float, "1e3")]),
            ("1.5E-3", vec![(Float, "1.5E-3")]),
            (".5e+1", vec![(Float, ".5e+1")]),
            ("1.e5", vec![(Int, "1"), (Dot, "."), (Ident, "e5")]),
            ("1.", vec![(Int, "1"), (Dot, ".")]),
            ("1e", vec![(Int, "1"), (Ident, "e")]),
            ("1e+", vec![(Int, "1"), (Ident, "e"), (Plus, "+")]),
            ("1.5.length", vec![(Float, "1.5"), (Dot, "."), (Ident, "length")]),
            ("x.5", vec![(Ident, "x"), (Float, ".5")]),
        ] {
            assert_eq!(tokens(src), expected, "input: {:?}", src);
        }
        assert_eq!(literal("9223372036854775807"), Ok(Primitive::Int(i64::MAX)));
        assert_eq!(literal(".5"), Ok(Primitive::Float(0.5)));
        assert_eq!(literal("1e3"), Ok(Primitive::Float(1000.0)));
    }

    /// A literal too large for an `i64` is a user error, located at the literal.
    #[test]
    fn integer_overflow_points_at_the_literal() {
        let (message, span) = failure(literal("99999999999999999999").unwrap_err());
        assert_eq!(message, "integer literal out of range for a 64-bit signed integer: 99999999999999999999");
        assert_eq!(span, 0..20);
    }

    /// Only a whole word `true` or `false` is a boolean.
    #[test]
    fn keywords_are_whole_words() {
        let kinds: Vec<Tok> = tokens("true false trueish true_ true1 falsey false_value").into_iter().map(|(tok, _)| tok).collect();
        assert_eq!(kinds, [True, False, Ident, Ident, Ident, Ident, Ident]);
        assert_eq!(tokens("true.length"), [(True, "true"), (Dot, "."), (Ident, "length")]);
        assert_eq!(literal("true"), Ok(Primitive::Bool(true)));
        assert_eq!(literal("false"), Ok(Primitive::Bool(false)));
    }

    #[test]
    fn strings_and_their_escapes() {
        // an escaped quote does not end the literal; the other quote is just a character
        assert_eq!(tokens(r#"'a\'b' "c\"d" 'x"y'"#), [(Str, r"'a\'b'"), (Str, r#""c\"d""#), (Str, r#"'x"y'"#)]);
        for (src, expected) in [(r"'a\'b'", "a'b"), (r#""a\nb""#, "a\nb"), (r"'a\\b'", r"a\b"), (r#"'x"y'"#, "x\"y")] {
            assert_eq!(literal(src), Ok(Primitive::Str(expected.into())), "input: {:?}", src);
        }
        // nothing inside a string is a comment
        assert_eq!(literal("'a // not a comment'"), Ok(Primitive::Str("a // not a comment".into())));
    }

    /// Raw line breaks inside a string, including a lone `\r`, are kept.
    #[test]
    fn raw_line_breaks_in_string_literals_are_preserved() {
        for (src, expected) in [("'a\rb'", "a\rb"), ("'a\nb'", "a\nb"), ("'a\r\nb'", "a\r\nb")] {
            assert_eq!(literal(src), Ok(Primitive::Str(expected.into())), "input: {:?}", src);
        }
    }

    #[test]
    fn unknown_escape_points_at_the_backslash() {
        let (message, span) = failure(literal(r"'a\tb'").unwrap_err());
        assert_eq!(message, r"unknown escape sequence: \t");
        assert_eq!(span, 2..2);
    }

    #[test]
    fn unicode_escapes() {
        for (src, expected) in [
            (r"'a\u000Db'", "a\rb"),
            (r#""a\u000Db""#, "a\rb"),
            (r"'\u001b'", "\x1b"),
            (r"'\u001B'", "\x1b"),
            (r"'\u0000'", "\0"),
            (r"'\u00e9\uFFFF'", "é\u{FFFF}"),
            // only the first four digits belong to the escape
            (r"'\u00411'", "A1"),
            // the escape gives the character and nothing else: not a closing quote,
            // and not the start of another escape
            (r"'\u0027'", "'"),
            (r#""\u0022""#, "\""),
            (r"'\u005Cn'", r"\n"),
            (r"'\u005C\u0027'", r"\'"),
            // an escaped backslash is not the start of one
            (r"'\\u000D'", r"\u000D"),
        ] {
            assert_eq!(literal(src), Ok(Primitive::Str(expected.into())), "input: {:?}", src);
        }
        assert_eq!(tokens(r"'\u0027' + 1"), [(Str, r"'\u0027'"), (Plus, "+"), (Int, "1")]);
    }

    #[test]
    fn malformed_unicode_escapes_point_at_the_backslash() {
        let digits = r"invalid Unicode escape: expected four hexadecimal digits after \u";
        for (src, message, at) in [
            (r"'\u'", digits, 1),
            (r"'\u00D'", digits, 1),
            (r"'\u00G0'", digits, 1),
            (r"'\u+00D'", digits, 1),
            (r"'\u 00D'", digits, 1),
            (r"'\U000D'", r"unknown escape sequence: \U", 1),
            // a multibyte character among the digits
            (r"'\u00é0'", digits, 1),
            // digits in other scripts are not hexadecimal digits
            (r"'\u００００'", digits, 1),
            (r"'é\uD800'", r"invalid Unicode escape: \uD800 is a surrogate", 3),
            (r"'\udfff'", r"invalid Unicode escape: \uDFFF is a surrogate", 1),
            // surrogates do not pair up
            (r"'\uD83D\uDE00'", r"invalid Unicode escape: \uD83D is a surrogate", 1),
        ] {
            assert_eq!(failure(literal(src).unwrap_err()), (message.to_string(), at..at), "input: {:?}", src);
        }
        // an escaped quote after a short escape still does not close the literal
        assert_eq!(lex_error(r"'\u00\'"), ("unterminated string literal".to_string(), 0..1));
    }

    #[test]
    fn unterminated_strings_point_at_the_opening_quote() {
        assert_eq!(lex_error("1 + 'abc"), ("unterminated string literal".to_string(), 4..5));
        // the escaped quote does not close it
        assert_eq!(lex_error(r"'a\'"), ("unterminated string literal".to_string(), 0..1));
    }

    /// A line break is `\n` or `\r\n`, never a lone `\r`, which error positions
    /// do not count as one. Accepting it would put the reported line out of step
    /// with the line the parser is actually on.
    #[test]
    fn a_lone_carriage_return_is_not_whitespace() {
        assert_eq!(tokens("1 +\r\n\t2"), [(Int, "1"), (Plus, "+"), (Int, "2")]);
        assert_eq!(lex_error("1 +\r2"), ("unexpected character '\\r'".to_string(), 3..4));
        // and does not end a comment, which runs on to the next real line break
        assert_eq!(tokens("1 + // c\r2"), [(Int, "1"), (Plus, "+")]);
        assert_eq!(tokens("1 + // c\r\n2"), [(Int, "1"), (Plus, "+"), (Int, "2")]);
        assert_eq!(tokens("1 + // c\n2"), [(Int, "1"), (Plus, "+"), (Int, "2")]);
    }

    /// Outside an interpolation a comment runs to the end of the line; inside
    /// one it also ends at a `}`, which is then a token.
    #[test]
    fn comments_end_at_a_brace_only_inside_an_interpolation() {
        assert_eq!(lex("1 // a } b", ExprMode::Standalone), [(Int, "1")]);
        assert_eq!(lex("1 // a } b\n}", ExprMode::Standalone), [(Int, "1"), (RBrace, "}")]);
        assert_eq!(lex("1 // a } b", ExprMode::Interpolation), [(Int, "1"), (RBrace, "}"), (Ident, "b")]);
        assert_eq!(lex("// a\nx}", ExprMode::Interpolation), [(Ident, "x"), (RBrace, "}")]);
        // a `}` in a string is not one
        assert_eq!(lex("'//}' // c}", ExprMode::Interpolation), [(Str, "'//}'"), (RBrace, "}")]);
    }

    /// Tokens are read on demand from where the lexer starts, with positions in
    /// the whole source, so the text after an interpolation is never read.
    #[test]
    fn tokens_are_read_lazily_with_positions_in_the_whole_source() {
        let src = "ab ${ 12 } @ é";
        let mut lexer = Lexer::new(src, 5, ExprMode::Interpolation);
        let int = lexer.next().unwrap();
        assert_eq!((int.tok, int.span()), (Int, 6..8));
        let close = lexer.peek().unwrap();
        assert_eq!((close.tok, close.span()), (RBrace, 9..10));
        assert_eq!(lexer.next().unwrap().span(), close.span());
        // only reading on would reach the `@`
        assert_eq!(failure(lexer.next().unwrap_err()), ("unexpected character '@'".to_string(), 11..12));
    }
}
