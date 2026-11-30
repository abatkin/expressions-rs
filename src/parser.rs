//! Turns source text into an [`Expression`].
//!
//! The parser does not recurse. A lexer produces tokens on demand, and the
//! parser keeps the constructs it has opened but not yet closed (brackets,
//! operands with pending operators, runs of binary operators) on a stack of its
//! own, on the heap. So the native stack it needs does not grow with how deeply
//! the input nests; [`ParseOptions::max_depth`] bounds the work and memory a
//! deep input costs, not the native stack.

use crate::types::error::{Error, ErrorKind, Result};
use crate::types::expression::{BinaryOp, Expression, Node, NodeId, NodeKind, UnaryOp};
use crate::types::primitive::Primitive;
use std::ops::Range;
use std::sync::Arc;

/// How deeply an expression may nest, unless [`ParseOptions`] says otherwise.
pub const DEFAULT_MAX_DEPTH: usize = 256;

/// Limits applied while parsing an expression or a template.
///
/// ```
/// use simple_expressions::parser::{parse_expression_with, ParseOptions};
///
/// let shallow = ParseOptions::default().with_max_depth(3);
/// assert!(parse_expression_with("1 + 2", &shallow).is_ok());
/// assert!(parse_expression_with("(((1)))", &shallow).is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParseOptions {
    /// The deepest an expression may nest; [`DEFAULT_MAX_DEPTH`] unless changed.
    ///
    /// Literals and variables have depth one. A run of binary operators at
    /// one precedence level adds one to its deepest operand. For example,
    /// `a + b - c` has depth two and `a + b * c` has depth three.
    /// Each unary or postfix operation, list, dictionary, and pair of
    /// parentheses adds one level. Parsing fails with [`ErrorKind::Parse`]
    /// at the first point past the limit.
    ///
    /// Parsing, evaluating and dropping an [`Expression`] do not recurse, so the
    /// native stack they need does not depend on this limit. What it bounds is
    /// the memory and time a deeply nested input costs to parse.
    pub max_depth: usize,
}

impl ParseOptions {
    /// These options with [`ParseOptions::max_depth`] set to `max_depth`.
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self { max_depth: DEFAULT_MAX_DEPTH }
    }
}

/// Parse `input` as a single expression. [`Expression::parse`] does the same.
pub fn parse_expression(input: &str) -> Result<Expression> {
    parse_expression_with(input, &ParseOptions::default())
}

/// As [`parse_expression`], with the given limits.
pub fn parse_expression_with(input: &str, options: &ParseOptions) -> Result<Expression> {
    parse_internal(&Arc::from(input), 0, Rule::Program, options).map(|r| r.0)
}

/// What [`parse_internal`] parses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    /// One expression, then the end of the source.
    Program,
    /// The inside of a `${...}`: one expression, then the `}` that closes it. A
    /// comment in it also ends at a `}`, so it cannot swallow the delimiter.
    DelimitedExpr,
}

/// Parses the expression starting at byte `offset` of `source`. Returns it with
/// how far past `offset` the parse consumed (for [`Rule::DelimitedExpr`],
/// through the closing `}`). Its spans, and the positions of any error, are
/// offsets into the whole of `source`, which it shares.
pub(crate) fn parse_internal(source: &Arc<str>, offset: usize, rule: Rule, options: &ParseOptions) -> Result<(Expression, usize)> {
    let delimited = rule == Rule::DelimitedExpr;
    let mut parser = Parser {
        lexer: Lexer {
            src: source,
            pos: offset,
            delimited,
            peeked: None,
        },
        max_depth: options.max_depth,
        nodes: Vec::new(),
        frames: Vec::new(),
    };
    let end = parser.run()?;
    debug_assert!(parser.frames.is_empty());
    Ok((Expression::from_nodes(source.clone(), parser.nodes), end - offset))
}

/// A parse error at bytes `span` of `source`.
fn parse_error(source: &str, span: Range<usize>, message: String) -> Error {
    Error::from(ErrorKind::Parse(message)).located(source, span)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tok {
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
    fn starts_operand(self) -> bool {
        matches!(self, Tok::Bang | Tok::Minus) || self.starts_primary()
    }

    /// Whether a literal, variable or bracketed expression can start with this token.
    fn starts_primary(self) -> bool {
        matches!(self, Tok::Int | Tok::Float | Tok::Str | Tok::Ident | Tok::True | Tok::False | Tok::LParen | Tok::LBracket | Tok::LBrace)
    }

    /// As a binary operator: the operation (`None` for `^`) and its precedence,
    /// higher binding tighter.
    fn infix(self) -> Option<(Option<BinaryOp>, u8)> {
        Some(match self {
            Tok::OrOr => (Some(BinaryOp::Or), 1),
            Tok::AndAnd => (Some(BinaryOp::And), 2),
            Tok::EqEq => (Some(BinaryOp::Eq), 3),
            Tok::NotEq => (Some(BinaryOp::Ne), 3),
            Tok::Lt => (Some(BinaryOp::Lt), 4),
            Tok::Le => (Some(BinaryOp::Le), 4),
            Tok::Gt => (Some(BinaryOp::Gt), 4),
            Tok::Ge => (Some(BinaryOp::Ge), 4),
            Tok::Plus => (Some(BinaryOp::Add), 5),
            Tok::Minus => (Some(BinaryOp::Sub), 5),
            Tok::Star => (Some(BinaryOp::Mul), 6),
            Tok::Slash => (Some(BinaryOp::Div), 6),
            Tok::Percent => (Some(BinaryOp::Mod), 6),
            Tok::Caret => (None, POWER),
            _ => return None,
        })
    }
}

/// The precedence of `^`, the tightest-binding binary operator.
const POWER: u8 = 7;

#[derive(Clone, Copy, Debug)]
struct Token {
    tok: Tok,
    /// Byte offsets into the whole source.
    start: usize,
    end: usize,
}

impl Token {
    fn span(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// Splits the source into tokens, one at a time, skipping whitespace and
/// comments. Lazy, so a template's text after an interpolation is never read
/// as tokens.
struct Lexer<'a> {
    /// The whole source; positions are offsets into it.
    src: &'a str,
    pos: usize,
    /// Inside `${...}`, where a comment also ends at `}`.
    delimited: bool,
    peeked: Option<Token>,
}

impl Lexer<'_> {
    fn peek(&mut self) -> Result<Token> {
        match self.peeked {
            Some(token) => Ok(token),
            None => {
                let token = self.lex()?;
                self.peeked = Some(token);
                Ok(token)
            }
        }
    }

    fn next(&mut self) -> Result<Token> {
        let token = self.peek()?;
        self.peeked = None;
        Ok(token)
    }

    fn text(&self, token: Token) -> &str {
        &self.src[token.span()]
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
                    while let Some(&c) = b.get(self.pos) {
                        let line_break = c == b'\n' || (c == b'\r' && b.get(self.pos + 1) == Some(&b'\n'));
                        if line_break || (self.delimited && c == b'}') {
                            break;
                        }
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

/// A node and its depth, counted as [`ParseOptions::max_depth`] counts it.
type Built = (NodeId, usize);

/// A run of binary operators at one precedence, still being parsed: it is
/// waiting for the operand after `pending`.
struct Run {
    level: u8,
    /// How many levels are known to enclose the run; see [`Parser`].
    outer: usize,
    /// Where `first` starts.
    start: usize,
    first: NodeId,
    rest: Vec<(Option<BinaryOp>, Range<usize>, NodeId)>,
    /// The run's depth so far.
    depth: usize,
    pending: (Option<BinaryOp>, Range<usize>),
}

/// Something opened but not yet closed.
enum Frame {
    /// An expression, with its open runs of operators, loosest first. Each run
    /// after the first is part of the operand the one before it is waiting for.
    Expr { outer: usize, runs: Vec<Run> },
    /// An operand: unary operators, then a primary (a literal, variable or
    /// bracketed expression) and any postfix operations on it. The primary is
    /// `unary.len()` levels deeper than `outer`. `start` is where the primary
    /// starts.
    Operand { outer: usize, unary: Vec<(UnaryOp, usize)>, start: usize },
    /// `(`, waiting for its expression.
    Group { start: usize },
    /// `[`, with the elements so far and the deepest of them. `inner` is how
    /// many levels enclose each element.
    List { start: usize, inner: usize, items: Vec<NodeId>, depth: usize },
    /// `{`, as for [`Frame::List`]. `key` is set once an entry's key is parsed
    /// and its value is awaited.
    Dict {
        start: usize,
        inner: usize,
        items: Vec<(NodeId, NodeId)>,
        key: Option<NodeId>,
        depth: usize,
    },
    /// A call's arguments. `inner` is how many levels enclose each argument;
    /// `depth` is the larger of the callee's and the arguments' so far.
    Call { callee: NodeId, start: usize, inner: usize, depth: usize, args: Vec<NodeId> },
    /// An index expression; `depth` is the indexed object's.
    Index { object: NodeId, start: usize, depth: usize },
}

/// What the parser does next.
enum Step {
    /// Start an expression this many levels deep.
    Expr(usize),
    /// Start an operand this many levels deep.
    Operand(usize),
    /// Hand a finished node to the frame on top of the stack.
    Value(Built),
}

/// Builds an [`Expression`]'s nodes from the tokens, enforcing the depth limit.
/// Each node is pushed after its children, so the last one is the root.
///
/// Each construct is parsed knowing `outer`, how many levels are known to
/// enclose it, and finishes knowing its own depth. `outer` is a lower bound --
/// an operand cannot know how many operators will end up above it -- so
/// `outer + depth` never overstates the true depth, which makes checking it at
/// every node safe; at the root `outer` is 0 and the check is exact. Checking on
/// the way down as well is what bounds the parser's memory: a nested bracket is
/// refused as soon as it is entered, not after reading to the bottom of it.
struct Parser<'a> {
    lexer: Lexer<'a>,
    max_depth: usize,
    nodes: Vec<Node>,
    frames: Vec<Frame>,
}

impl Parser<'_> {
    /// Parses the whole expression, returning the offset just past its end.
    fn run(&mut self) -> Result<usize> {
        let mut step = Step::Expr(0);
        loop {
            step = match step {
                Step::Expr(outer) => self.begin_expr(outer)?,
                Step::Operand(outer) => self.begin_operand(outer)?,
                Step::Value(value) => match self.frames.pop() {
                    Some(frame) => self.resume(frame, value)?,
                    None => return self.finish(),
                },
            };
        }
    }

    /// After the root expression: the end of the source, or the `}` closing an
    /// interpolation.
    fn finish(&mut self) -> Result<usize> {
        let token = self.lexer.next()?;
        match (self.lexer.delimited, token.tok) {
            (false, Tok::End) | (true, Tok::RBrace) => Ok(token.end),
            (false, _) => Err(self.expected("an operator or the end of the expression", token)),
            (true, _) => Err(self.expected("an operator or '}'", token)),
        }
    }

    /// Fails, at `at`, if something `depth` levels deep would exceed the limit.
    fn check(&self, depth: usize, at: usize) -> Result<()> {
        if depth > self.max_depth {
            let message = format!("expression is nested too deeply (the limit is {} levels)", self.max_depth);
            return Err(parse_error(self.lexer.src, at..at, message));
        }
        Ok(())
    }

    /// A syntax error at `found`, which is not one of `what`.
    fn expected(&self, what: &str, found: Token) -> Error {
        let found_text = match found.tok {
            Tok::End => "the end of the input".to_string(),
            Tok::Int | Tok::Float => "a number".to_string(),
            Tok::Str => "a string".to_string(),
            _ => format!("'{}'", self.lexer.text(found)),
        };
        parse_error(self.lexer.src, found.span(), format!("expected {}, found {}", what, found_text))
    }

    /// The next token, which must be `tok`.
    fn expect(&mut self, tok: Tok, what: &str) -> Result<Token> {
        let token = self.lexer.next()?;
        if token.tok != tok {
            return Err(self.expected(what, token));
        }
        Ok(token)
    }

    /// Consumes the next token if it is `tok`.
    fn eat(&mut self, tok: Tok) -> Result<Option<Token>> {
        let token = self.lexer.peek()?;
        Ok((token.tok == tok).then(|| self.lexer.next().expect("already peeked")))
    }

    fn push(&mut self, kind: NodeKind, span: Range<usize>) -> NodeId {
        self.nodes.push(Node { kind, span });
        self.nodes.len() - 1
    }

    fn end_of(&self, id: NodeId) -> usize {
        self.nodes[id].span.end
    }

    fn begin_expr(&mut self, outer: usize) -> Result<Step> {
        let token = self.lexer.peek()?;
        if !token.tok.starts_operand() {
            return Err(self.expected("an expression", token));
        }
        self.check(outer + 1, token.start)?;
        self.frames.push(Frame::Expr { outer, runs: Vec::new() });
        Ok(Step::Operand(outer))
    }

    fn begin_operand(&mut self, outer: usize) -> Result<Step> {
        let mut unary = Vec::new();
        let mut token = self.lexer.next()?;
        loop {
            let op = match token.tok {
                Tok::Bang => UnaryOp::Not,
                Tok::Minus => UnaryOp::Neg,
                _ => break,
            };
            // Refuse at the operator that leaves no room for a primary beneath it,
            // before reading any further.
            self.check(outer + unary.len() + 2, token.start)?;
            unary.push((op, token.start));
            token = self.lexer.next()?;
        }
        if !token.tok.starts_primary() {
            return Err(self.expected("an expression", token));
        }
        // The primary is beneath every unary operator.
        let primary_outer = outer + unary.len();
        self.check(primary_outer + 1, token.start)?;
        let start = token.start;
        self.frames.push(Frame::Operand { outer, unary, start });
        let inner = primary_outer + 1;

        let literal = |parser: &mut Self, kind| Ok(Step::Value((parser.push(kind, token.span()), 1)));
        match token.tok {
            Tok::Int | Tok::Float => {
                let number = self.number(token)?;
                literal(self, NodeKind::Literal(number))
            }
            Tok::Str => {
                let s = unescape_string(self.lexer.src, token.span())?;
                literal(self, NodeKind::Literal(Primitive::Str(s)))
            }
            Tok::True => literal(self, NodeKind::Literal(Primitive::Bool(true))),
            Tok::False => literal(self, NodeKind::Literal(Primitive::Bool(false))),
            Tok::Ident => {
                let name = self.lexer.text(token).into();
                literal(self, NodeKind::Var(name))
            }
            Tok::LParen => {
                self.frames.push(Frame::Group { start });
                Ok(Step::Expr(inner))
            }
            Tok::LBracket => match self.eat(Tok::RBracket)? {
                Some(close) => Ok(Step::Value((self.push(NodeKind::List(Box::new([])), start..close.end), 1))),
                None => {
                    self.frames.push(Frame::List { start, inner, items: Vec::new(), depth: 0 });
                    Ok(Step::Expr(inner))
                }
            },
            Tok::LBrace => match self.eat(Tok::RBrace)? {
                Some(close) => Ok(Step::Value((self.push(NodeKind::Dict(Box::new([])), start..close.end), 1))),
                None => {
                    self.frames.push(Frame::Dict {
                        start,
                        inner,
                        items: Vec::new(),
                        key: None,
                        depth: 0,
                    });
                    Ok(Step::Expr(inner))
                }
            },
            _ => unreachable!("checked by starts_primary"),
        }
    }

    /// Hands `value`, just finished, to `frame`, which was on top of the stack.
    /// A frame still open afterwards is pushed back.
    fn resume(&mut self, frame: Frame, value: Built) -> Result<Step> {
        match frame {
            Frame::Expr { outer, runs } => self.infix(outer, runs, value),
            Frame::Operand { outer, unary, start } => self.postfix(outer, unary, start, value),
            Frame::Group { start } => {
                let close = self.expect(Tok::RParen, "an operator or ')'")?;
                Ok(Step::Value((self.push(NodeKind::Group(value.0), start..close.end), value.1 + 1)))
            }
            Frame::List { start, inner, mut items, depth } => {
                items.push(value.0);
                let depth = depth.max(value.1);
                match self.separator(Tok::RBracket, true, "an operator, ',' or ']'")? {
                    Some(close) => Ok(Step::Value((self.push(NodeKind::List(items.into()), start..close.end), depth + 1))),
                    None => {
                        self.frames.push(Frame::List { start, inner, items, depth });
                        Ok(Step::Expr(inner))
                    }
                }
            }
            Frame::Dict { start, inner, mut items, key, depth } => {
                let depth = depth.max(value.1);
                let Some(key) = key else {
                    self.expect(Tok::Colon, "an operator or ':'")?;
                    self.frames.push(Frame::Dict {
                        start,
                        inner,
                        items,
                        key: Some(value.0),
                        depth,
                    });
                    return Ok(Step::Expr(inner));
                };
                items.push((key, value.0));
                match self.separator(Tok::RBrace, true, "an operator, ',' or '}'")? {
                    Some(close) => Ok(Step::Value((self.push(NodeKind::Dict(items.into()), start..close.end), depth + 1))),
                    None => {
                        self.frames.push(Frame::Dict { start, inner, items, key: None, depth });
                        Ok(Step::Expr(inner))
                    }
                }
            }
            // The call and the index were checked against the limit at their
            // opening bracket, and their contents one level beneath it, so the
            // finished node is within it.
            Frame::Call { callee, start, inner, depth, mut args } => {
                args.push(value.0);
                let depth = depth.max(value.1);
                match self.separator(Tok::RParen, false, "an operator, ',' or ')'")? {
                    Some(close) => Ok(Step::Value((self.push(NodeKind::Call { callee, args: args.into() }, start..close.end), depth + 1))),
                    None => {
                        self.frames.push(Frame::Call { callee, start, inner, depth, args });
                        Ok(Step::Expr(inner))
                    }
                }
            }
            Frame::Index { object, start, depth } => {
                let close = self.expect(Tok::RBracket, "an operator or ']'")?;
                let index = self.push(NodeKind::Index { object, index: value.0 }, start..close.end);
                Ok(Step::Value((index, depth.max(value.1) + 1)))
            }
        }
    }

    /// After an item of a bracketed sequence: the closing `close` if the
    /// sequence ends there, or `None` if another item follows a comma.
    /// `trailing` allows a comma just before `close`.
    fn separator(&mut self, close: Tok, trailing: bool, what: &str) -> Result<Option<Token>> {
        let token = self.lexer.next()?;
        match token.tok {
            Tok::Comma if trailing => self.eat(close),
            Tok::Comma => Ok(None),
            tok if tok == close => Ok(Some(token)),
            _ => Err(self.expected(what, token)),
        }
    }

    /// `value` is the operand's primary, or its last postfix operation: applies
    /// any further postfix operations, then the unary operators.
    fn postfix(&mut self, outer: usize, unary: Vec<(UnaryOp, usize)>, start: usize, (mut node, mut depth): Built) -> Result<Step> {
        let primary_outer = outer + unary.len();
        // Each operation wraps everything to its left, one level above the deeper
        // of that and its own arguments.
        loop {
            let token = self.lexer.peek()?;
            match token.tok {
                Tok::Dot | Tok::LParen | Tok::LBracket => {
                    // Refuse at the operation, before reading its member or contents.
                    self.check(primary_outer + depth + 1, token.start)?;
                    self.lexer.next()?;
                }
                // `x.5` lexes as `x` then `.5`: say what the `.` needed.
                Tok::Float if self.lexer.text(token).starts_with('.') => {
                    let digits = Token {
                        tok: Tok::Int,
                        start: token.start + 1,
                        end: token.end,
                    };
                    return Err(self.expected("a member name", digits));
                }
                _ => break,
            }
            match token.tok {
                Tok::Dot => {
                    let name = self.lexer.next()?;
                    // `true` and `false` are names here: nothing else could follow a `.`
                    if !matches!(name.tok, Tok::Ident | Tok::True | Tok::False) {
                        return Err(self.expected("a member name", name));
                    }
                    let field = self.lexer.text(name).into();
                    node = self.push(NodeKind::Member { object: node, field }, start..name.end);
                }
                Tok::LParen => match self.eat(Tok::RParen)? {
                    Some(close) => node = self.push(NodeKind::Call { callee: node, args: Box::new([]) }, start..close.end),
                    None => {
                        self.frames.push(Frame::Operand { outer, unary, start });
                        let inner = primary_outer + 1;
                        self.frames.push(Frame::Call {
                            callee: node,
                            start,
                            inner,
                            depth,
                            args: Vec::new(),
                        });
                        return Ok(Step::Expr(inner));
                    }
                },
                _ => {
                    self.frames.push(Frame::Operand { outer, unary, start });
                    self.frames.push(Frame::Index { object: node, start, depth });
                    return Ok(Step::Expr(primary_outer + 1));
                }
            }
            depth += 1;
        }

        // Each unary node ends where the operand does, not after any trailing
        // whitespace or comment. Within the limit already: the operand was
        // checked at `primary_outer`, which counts the operators.
        let end = self.end_of(node);
        let depth = depth + unary.len();
        for (op, op_start) in unary.into_iter().rev() {
            node = self.push(NodeKind::Unary { op, operand: node }, op_start..end);
        }
        Ok(Step::Value((node, depth)))
    }

    /// `value` is an operand of the expression: either its first, or the one
    /// the innermost open run is waiting for. Decides by the next token where it
    /// belongs, by precedence climbing, closing every run that binds at least as
    /// tightly as the next operator.
    fn infix(&mut self, outer: usize, mut runs: Vec<Run>, mut value: Built) -> Result<Step> {
        let token = self.lexer.peek()?;
        let next = token.tok.infix();
        while let Some(run) = runs.last_mut() {
            if let Some((_, level)) = next
                && level > run.level
            {
                // `value` starts a tighter run, inside this one's operand.
                break;
            }
            run.depth = run.depth.max(value.1 + 1);
            self.check(run.outer + run.depth, run.pending.1.start)?;
            let (op, span) = run.pending.clone();
            run.rest.push((op, span, value.0));
            if let Some((op, level)) = next
                && level == run.level
            {
                self.lexer.next()?;
                run.pending = (op, token.span());
                let operand_outer = run.outer + 1;
                self.frames.push(Frame::Expr { outer, runs });
                return Ok(Step::Operand(operand_outer));
            }
            let run = runs.pop().expect("just looked at it");
            value = self.close_run(run);
        }

        let Some((op, level)) = next else {
            debug_assert!(runs.is_empty());
            return Ok(Step::Value(value));
        };
        self.lexer.next()?;
        // A run inside another's operand is a level beneath it.
        let run_outer = runs.last().map_or(outer, |run| run.outer + 1);
        let depth = value.1 + 1;
        // Refuse at the operator, before reading anything to its right.
        self.check(run_outer + depth, token.start)?;
        runs.push(Run {
            level,
            outer: run_outer,
            start: self.nodes[value.0].span.start,
            first: value.0,
            rest: Vec::new(),
            depth,
            pending: (op, token.span()),
        });
        self.frames.push(Frame::Expr { outer, runs });
        Ok(Step::Operand(run_outer + 1))
    }

    fn close_run(&mut self, run: Run) -> Built {
        let Run { level, start, first, rest, depth, .. } = run;
        let end = self.end_of(rest.last().expect("at least one operator").2);
        let kind = if level == POWER {
            let rest = rest.into_iter().map(|(_, span, operand)| (span, operand)).collect();
            NodeKind::Power { first, rest }
        } else {
            let rest = rest.into_iter().map(|(op, span, operand)| (op.expect("only `^` has no BinaryOp"), span, operand)).collect();
            NodeKind::Binary { first, rest }
        };
        (self.push(kind, start..end), depth)
    }

    fn number(&self, token: Token) -> Result<Primitive> {
        let s = self.lexer.text(token);
        let error = |message| parse_error(self.lexer.src, token.span(), message);
        if token.tok == Tok::Int {
            s.parse().map(Primitive::Int).map_err(|_| error(format!("integer literal out of range for a 64-bit signed integer: {}", s)))
        } else {
            s.parse().map(Primitive::Float).map_err(|_| error(format!("invalid float literal: {}", s)))
        }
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

    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, next)) if next == escape_char => out.push(escape_char),
                next => {
                    let message = match next {
                        Some((_, next)) => format!("unknown escape sequence: \\{}", next),
                        None => "string literal ends in a trailing backslash".to_string(),
                    };
                    let at = inner_start + i;
                    return Err(parse_error(source, at..at, message));
                }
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
    use crate::types::expression::tests::structure;

    /// The structure of `input`, parsed as an expression.
    fn parsed(input: &str) -> String {
        structure(&parse_expression(input).unwrap_or_else(|e| panic!("{:?}: {}", input, e)))
    }

    #[test]
    fn test_interpolated_expr() {
        let input: Arc<str> = Arc::from("ab${123}x");
        let (expr, idx) = parse_internal(&input, 4, Rule::DelimitedExpr, &ParseOptions::default()).unwrap();
        assert_eq!(structure(&expr), "123");
        assert_eq!(idx, 4);
        // positions are in the whole input, which the expression shares
        assert_eq!(expr.source(), "ab${123}x");
        assert_eq!(expr.span(), 4..7);
        assert_eq!(expr.as_str(), "123");
    }

    /// `(line, column, offset, message)` of the parse error for `input`.
    fn parse_failure(input: &str) -> (usize, usize, usize, String) {
        let err = parse_expression(input).unwrap_err();
        let location = err.location().unwrap_or_else(|| panic!("no location: {:?}", err)).clone();
        match err.into_kind() {
            ErrorKind::Parse(message) => (location.line, location.column, location.offset, message),
            other => panic!("expected a parse error, got: {:?}", other),
        }
    }

    #[test]
    fn parse_errors_carry_a_position() {
        let (line, column, offset, message) = parse_failure("1 + + ");
        assert_eq!((line, column, offset), (1, 5, 4));
        assert_eq!(message, "expected an expression, found '+'");
    }

    /// The type renders its own prefix; the payload must not repeat it.
    #[test]
    fn parse_error_message_is_not_doubly_prefixed() {
        let rendered = parse_expression("1 + + ").unwrap_err().to_string();
        assert_eq!(rendered.matches("parse error").count(), 1);
    }

    /// The snippet shows the line with a caret under the offending token.
    #[test]
    fn parse_errors_keep_the_caret_diagram() {
        let err = parse_expression("1 + + ").unwrap_err();
        assert_eq!(err.location().unwrap().snippet, "1 | 1 + + \n  |     ^");
        assert_eq!(err.to_string(), "parse error: expected an expression, found '+' at line 1, column 5\n1 | 1 + + \n  |     ^");
    }

    /// A syntax error covers the token that was not expected, or is a single
    /// point at the end of the input.
    #[test]
    fn syntax_errors_say_what_was_expected() {
        for (input, span, message) in [
            ("", 0..0, "expected an expression, found the end of the input"),
            ("  // only a comment", 19..19, "expected an expression, found the end of the input"),
            ("(1", 2..2, "expected an operator or ')', found the end of the input"),
            ("[1 2]", 3..4, "expected an operator, ',' or ']', found a number"),
            ("{'a' 1}", 5..6, "expected an operator or ':', found a number"),
            ("{'a': 1 'b'}", 8..11, "expected an operator, ',' or '}', found a string"),
            ("f(1 2)", 4..5, "expected an operator, ',' or ')', found a number"),
            ("f(1,)", 4..5, "expected an expression, found ')'"),
            ("x[1", 3..3, "expected an operator or ']', found the end of the input"),
            ("1 )", 2..3, "expected an operator or the end of the expression, found ')'"),
            ("x.5", 2..3, "expected a member name, found a number"),
            ("x.(1)", 2..3, "expected a member name, found '('"),
            ("1 = 2", 2..3, "unexpected character '='"),
            ("a & b", 2..3, "unexpected character '&'"),
            ("1 + é", 4..6, "unexpected character 'é'"),
            ("'abc", 0..1, "unterminated string literal"),
        ] {
            let err = parse_expression(input).unwrap_err();
            assert_eq!(err.kind(), &ErrorKind::Parse(message.to_string()), "input: {:?}", input);
            assert_eq!(err.location().unwrap().span(), span, "input: {:?}", input);
        }
    }

    /// Whitespace and comments may go between any two tokens, and none is needed
    /// where the tokens are unambiguous.
    #[test]
    fn tokens_are_separated_by_optional_whitespace() {
        for (input, expected) in [
            ("1+-2", "(1 + (-2))"),
            ("a--b", "(a - (-b))"),
            ("- - 1", "(-(-1))"),
            ("!x!=y", "((!x) != y)"),
            ("a<=b", "(a <= b)"),
            ("f (1) [0] . a", "f(1)[0].a"),
            ("f\n// c\n(1)", "f(1)"),
            ("[ 1 , 2 , ]", "[1, 2]"),
            ("{ 'a' : 1 , }", r#"{"a": 1}"#),
        ] {
            assert_eq!(parsed(input), expected, "input: {:?}", input);
        }
    }

    /// Only a word that is all of `true` or `false` is a boolean, and after a `.`
    /// even those are member names.
    #[test]
    fn keywords_are_whole_words_and_may_be_member_names() {
        assert_eq!(parsed("x.true"), "x.true");
        assert_eq!(parsed("x.false.length"), "x.false.length");
        assert_eq!(parsed("true_ || false"), "(true_ || false)");
    }

    /// A point needs digits after it, and an exponent at least one digit, or they
    /// are not part of the number.
    #[test]
    fn number_literals() {
        for (input, expected) in [
            ("12", "12"),
            ("1.5", "1.5"),
            (".5", "0.5"),
            ("1e3", "1000.0"),
            ("1.5E-3", "0.0015"),
            (".5e+1", "5.0"),
            ("1.e5", "1.e5"),
            ("1.5.length", "1.5.length"),
        ] {
            assert_eq!(parsed(input), expected, "input: {:?}", input);
        }
        assert!(parse_expression("1e").is_err());
        assert!(parse_expression("1.").is_err());
    }

    #[test]
    fn positions_count_lines_and_are_columns_within_them() {
        let (line, column, offset, _) = parse_failure("1 +\n2 * * 3");
        assert_eq!((line, column, offset), (2, 5, 8));
    }

    /// A line break is `\n` or `\r\n`, never a lone `\r`, which error positions
    /// do not count as one. Accepting it would put the reported line out of step
    /// with the line the parser is actually on.
    #[test]
    fn a_lone_carriage_return_is_not_whitespace() {
        let (line, column, offset, _) = parse_failure("1 +\r2");
        assert_eq!((line, column, offset), (1, 4, 3));

        // And so does not end a comment, which runs to the end of the input.
        assert!(parse_expression("1 + // c\r2").is_err());
        assert!(parse_expression("1 + // c\r\n2").is_ok());
        assert!(parse_expression("1 + // c\n2").is_ok());
    }

    /// What counts as a line break between tokens does not change what a string
    /// literal holds: raw line breaks inside one, including a lone `\r`, are kept.
    #[test]
    fn raw_line_breaks_in_string_literals_are_preserved() {
        for (input, expected) in [("'a\rb'", "a\rb"), ("'a\nb'", "a\nb")] {
            assert_eq!(parsed(input), format!("{:?}", expected), "input: {:?}", input);
        }
    }

    /// Both accepted terminators have to count, and both have to leave the reported
    /// offset slicing the caller's own input.
    #[test]
    fn newline_style_does_not_move_reported_positions() {
        for input in ["'a'\n+ 'b' + 99999999999999999999", "'a'\r\n+ 'b' + 99999999999999999999"] {
            let (line, column, offset, _) = parse_failure(input);
            assert_eq!((line, column), (2, 9), "input: {:?}", input);
            assert_eq!(&input[offset..], "99999999999999999999", "input: {:?}", input);
        }
    }

    /// The diagram has to agree with the numbers reported beside it.
    #[test]
    fn rendered_diagram_splits_on_newlines() {
        let err = parse_expression("1 +\r\n2 * * 3").unwrap_err();
        assert_eq!(err.location().unwrap().snippet, "2 | 2 * * 3\n  |     ^");
    }

    /// A literal too large for an `i64` is a user error, not an internal one.
    #[test]
    fn integer_overflow_points_at_the_literal() {
        let (line, column, _, message) = parse_failure("1 + 99999999999999999999");
        assert_eq!((line, column), (1, 5));
        assert!(message.starts_with("integer literal out of range"), "{}", message);
    }

    /// `primary` tries `boolean` before `ident`, so the boolean literals need a
    /// trailing word boundary or every identifier starting with one of them is a
    /// parse error.
    #[test]
    fn identifiers_may_start_with_a_boolean_literal() {
        for name in ["trueish", "true_", "true1", "falsey", "false_value", "false2"] {
            let expr = parse_expression(name).unwrap_or_else(|e| panic!("{:?}: {}", name, e));
            assert!(matches!(&expr.node(expr.root()).kind, NodeKind::Var(v) if &**v == name), "input: {:?}", name);
        }

        // and the literals themselves still parse as literals
        let literal = |src: &str| {
            let expr = parse_expression(src).unwrap();
            matches!(expr.node(expr.root()).kind, NodeKind::Literal(Primitive::Bool(_)))
        };
        assert!(literal("true"));
        assert!(literal("false"));
        assert_eq!(parsed("(true)"), "group(true)");

        // a boundary that is not alphanumeric still ends the literal
        assert_eq!(parsed("true.length"), "true.length");
    }

    #[test]
    fn unknown_escape_points_at_the_backslash() {
        let (line, column, offset, message) = parse_failure(r"'a\tb'");
        assert_eq!((line, column, offset), (1, 3, 2));
        assert_eq!(message, r"unknown escape sequence: \t");
    }

    #[test]
    fn test_comments_in_string() {
        assert_eq!(parsed("'a // not a comment'"), r#""a // not a comment""#);
    }

    /// Outside an interpolation there is no "}" to stop at, so a comment still runs
    /// to the end of the line.
    #[test]
    fn top_level_comments_do_not_end_at_a_brace() {
        assert_eq!(parsed("1 // a } b"), "1");
        assert_eq!(parsed("{'a': 1 // }\n}"), parsed("{'a': 1}"));
    }

    /// Depth as `ParseOptions::max_depth` documents it: each input parses at
    /// exactly its own depth and fails one below.
    #[test]
    fn depth_counts_every_level() {
        for (input, depth) in [
            ("1", 1),
            ("x", 1),
            ("-1", 2),
            ("!!x", 3),
            ("(1)", 2),
            ("((1))", 3),
            ("a + b", 2),
            ("a + b + c", 2),
            ("1 + 2 * 3", 3),
            ("2 ^ 3 ^ 4", 2),
            ("x.a.b", 3),
            ("x[0]", 2),
            ("f(a)(b)", 3),
            ("f(a + b)", 3),
            ("-(x[0])", 4),
            ("[]", 1),
            ("[1, [2]]", 3),
            ("{}", 1),
            ("{'a': [1]}", 3),
            ("{[1]: 2}", 3),
        ] {
            let at = |max_depth| parse_expression_with(input, &ParseOptions::default().with_max_depth(max_depth));
            assert!(at(depth).is_ok(), "{:?} should fit in {}: {:?}", input, depth, at(depth));
            assert!(at(depth - 1).is_err(), "{:?} should not fit in {}", input, depth - 1);
        }
    }

    /// The error points into the part of the expression that goes past the limit:
    /// the binary, unary or postfix operator for a chain of them, otherwise the
    /// deepest part.
    #[test]
    fn too_deep_points_into_the_part_past_the_limit() {
        let shallow = ParseOptions::default().with_max_depth(3);
        let failure = |input: &str| {
            let err = parse_expression_with(input, &shallow).unwrap_err();
            match err.kind() {
                ErrorKind::Parse(message) => (err.location().unwrap().offset, message.clone()),
                other => panic!("expected a parse error, got: {:?}", other),
            }
        };
        // ........................0123456789012
        assert_eq!(failure("1 + 2 * 3 ^ 4"), (10, "expression is nested too deeply (the limit is 3 levels)".to_string()));
        // ....................012345678
        assert_eq!(failure("[[1]] ^ 2").0, 6);
        assert_eq!(failure("[[[1]]]").0, 3);
        // the operator that leaves no room for an operand beneath it
        assert_eq!(failure("---1").0, 2);
        // ....................0123456
        assert_eq!(failure("x.a.b.c").0, 5);
        assert_eq!(failure("f(1)(2)(3)").0, 7);
        assert_eq!(failure("x[0][1][2]").0, 7);
    }

    /// Past the limit, the parser stops at the operator that goes past it,
    /// without reading what follows: a later syntax error is not reported.
    #[test]
    fn too_deep_is_refused_before_reading_further() {
        let limit = ParseOptions::default().with_max_depth(2);
        // ......................0123
        for (input, offset) in [("!!\n@", 1), ("--- 1", 1), ("x.y(\n@)", 3), ("x.y[\n@]", 3), ("x.y.\n@", 3)] {
            let err = parse_expression_with(input, &limit).unwrap_err();
            assert!(matches!(err.kind(), ErrorKind::Parse(m) if m.contains("nested too deeply")), "{:?}: {:?}", input, err);
            assert_eq!(err.location().unwrap().offset, offset, "input: {:?}", input);
        }
        // and within the limit, the same input is a syntax error
        let roomy = ParseOptions::default().with_max_depth(4);
        assert!(matches!(parse_expression_with("!!\n@", &roomy).unwrap_err().kind(), ErrorKind::Parse(m) if m == "unexpected character '@'"));
    }

    /// `a <= b` must stay `a <= b`, not become `b >= a`: operands are evaluated
    /// left to right, so swapping them changes which side runs (and fails) first.
    #[test]
    fn less_or_equal_keeps_its_operand_order() {
        for src in ["a <= b", "a >= b", "a < b", "a > b"] {
            assert_eq!(parsed(src), format!("({})", src), "input: {:?}", src);
        }
    }

    /// A run of operators at one precedence is one node, however long.
    #[test]
    fn binary_operators_group_by_precedence() {
        let cases = [
            ("a + b", "(a + b)"),
            ("a - b + c", "(a - b + c)"),
            ("a * b + c", "((a * b) + c)"),
            ("a + b * c - d", "(a + (b * c) - d)"),
            ("a ^ b", "(a ^ b)"),
            ("a ^ b ^ c", "(a ^ b ^ c)"),
            ("a * b ^ c", "(a * (b ^ c))"),
            ("a || b && c", "(a || (b && c))"),
            ("-a.b(c)[d]", "(-a.b(c)[d])"),
            ("[1, 2.5, {'k': x}]", r#"[1, 2.5, {"k": x}]"#),
        ];
        for (src, expected) in cases {
            assert_eq!(parsed(src), expected, "input: {:?}", src);
        }
    }
}
