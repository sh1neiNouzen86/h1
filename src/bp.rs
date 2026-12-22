//! The `.bp` battle plan text format: labelled blocks of `key = value` lines.
//!
//! Parsing uses an explicit stack, never recursion, and caps nesting.

use std::fmt;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Num(i64),
    Bool(bool),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub key: String,
    pub value: Value,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub kind: String,
    pub name: Option<String>,
    pub attrs: Vec<Attr>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Error {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Num(i64),
    Punct(char),
    End,
}

fn fail<T>(line: usize, message: impl Into<String>) -> Result<T, Error> {
    Err(Error {
        line,
        message: message.into(),
    })
}

fn lex(src: &str) -> Result<Vec<(Tok, usize)>, Error> {
    let mut out = Vec::new();
    let mut chars = src.chars().peekable();
    let mut line = 1;
    while let Some(c) = chars.next() {
        match c {
            '\n' => line += 1,
            c if c.is_whitespace() => {}
            '#' => {
                while chars.next_if(|&c| c != '\n').is_some() {}
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.next_if(|&c| c != '\n').is_some() {}
            }
            '{' | '}' | '[' | ']' | '=' | ',' => out.push((Tok::Punct(c), line)),
            '"' | '`' => {
                let start = line;
                let mut s = String::new();
                loop {
                    match chars.next() {
                        None => return fail(start, "unterminated string"),
                        Some(q) if q == c => break,
                        Some('\\') if c == '"' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(e @ ('"' | '\\')) => s.push(e),
                            _ => return fail(line, "unknown escape; use \\n, \\t, \\\" or \\\\"),
                        },
                        Some(o) => {
                            if o == '\n' {
                                line += 1;
                            }
                            s.push(o);
                        }
                    }
                }
                out.push((Tok::Str(s), start));
            }
            c if c.is_ascii_digit() || c == '-' => {
                let mut s = String::from(c);
                while let Some(d) = chars.next_if(|d| d.is_ascii_digit() || *d == '_') {
                    if d != '_' {
                        s.push(d);
                    }
                }
                match s.parse() {
                    Ok(n) => out.push((Tok::Num(n), line)),
                    Err(_) => return fail(line, format!("bad number `{s}`")),
                }
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut s = String::from(c);
                while let Some(d) = chars.next_if(|d| d.is_alphanumeric() || "_-.".contains(*d)) {
                    s.push(d);
                }
                out.push((Tok::Ident(s), line));
            }
            other => return fail(line, format!("unexpected character `{other}`")),
        }
    }
    out.push((Tok::End, line));
    Ok(out)
}

struct Parser {
    toks: Vec<(Tok, usize)>,
    at: usize,
}

enum Frame {
    List(Vec<Value>),
    Map(Vec<(String, Value)>, String),
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.at].0
    }

    fn line(&self) -> usize {
        self.toks[self.at].1
    }

    fn next(&mut self) -> Tok {
        let t = self.toks[self.at].0.clone();
        if t != Tok::End {
            self.at += 1;
        }
        t
    }

    fn expect(&mut self, p: char) -> Result<(), Error> {
        let line = self.line();
        match self.next() {
            Tok::Punct(c) if c == p => Ok(()),
            other => fail(line, format!("expected `{p}`, found {other:?}")),
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            let line = self.line();
            let closed = match (stack.last(), self.peek()) {
                (Some(Frame::List(_)), Tok::Punct(']'))
                | (Some(Frame::Map(..)), Tok::Punct('}')) => {
                    self.next();
                    true
                }
                _ => false,
            };
            let value = if closed {
                match stack.pop() {
                    Some(Frame::List(items)) => Value::List(items),
                    Some(Frame::Map(items, _)) => Value::Map(items),
                    None => return fail(line, "unbalanced brackets"),
                }
            } else {
                if let Some(Frame::Map(_, key)) = stack.last_mut() {
                    *key = match self.next() {
                        Tok::Ident(k) | Tok::Str(k) => k,
                        other => return fail(line, format!("expected a key, found {other:?}")),
                    };
                    self.expect('=')?;
                }
                match self.next() {
                    Tok::Str(s) => Value::Str(s),
                    Tok::Num(n) => Value::Num(n),
                    Tok::Ident(s) if s == "true" => Value::Bool(true),
                    Tok::Ident(s) if s == "false" => Value::Bool(false),
                    Tok::Punct(p @ ('[' | '{')) => {
                        if stack.len() >= MAX_DEPTH {
                            return fail(line, "nested too deeply");
                        }
                        stack.push(if p == '[' {
                            Frame::List(Vec::new())
                        } else {
                            Frame::Map(Vec::new(), String::new())
                        });
                        continue;
                    }
                    other => return fail(line, format!("expected a value, found {other:?}")),
                }
            };
            match stack.last_mut() {
                None => return Ok(value),
                Some(Frame::List(items)) => items.push(value),
                Some(Frame::Map(items, key)) => items.push((std::mem::take(key), value)),
            }
            if self.peek() == &Tok::Punct(',') {
                self.next();
            }
        }
    }
}

/// Parse a whole file. The `battleplan 1` header is optional for scope files.
pub fn parse(src: &str) -> Result<Vec<Block>, Error> {
    let mut p = Parser {
        toks: lex(src)?,
        at: 0,
    };
    if p.peek() == &Tok::Ident("battleplan".into()) {
        p.next();
        let line = p.line();
        if p.next() != Tok::Num(1) {
            return fail(line, "only `battleplan 1` is supported");
        }
    }
    let mut blocks = Vec::new();
    loop {
        let line = p.line();
        let kind = match p.next() {
            Tok::End => return Ok(blocks),
            Tok::Ident(k) => k,
            other => return fail(line, format!("expected a block, found {other:?}")),
        };
        let name = match p.peek() {
            Tok::Str(_) => match p.next() {
                Tok::Str(s) => Some(s),
                _ => None,
            },
            _ => None,
        };
        p.expect('{')?;
        let mut attrs: Vec<Attr> = Vec::new();
        loop {
            let line = p.line();
            let key = match p.next() {
                Tok::Punct('}') => break,
                Tok::Ident(k) | Tok::Str(k) => k,
                other => return fail(line, format!("expected a key or `}}`, found {other:?}")),
            };
            if attrs.iter().any(|a| a.key == key) {
                return fail(line, format!("`{key}` is set twice"));
            }
            p.expect('=')?;
            let value = p.value()?;
            attrs.push(Attr { key, value, line });
        }
        blocks.push(Block {
            kind,
            name,
            attrs,
            line,
        });
    }
}

/// Replace `${name}` using `look`; names it does not know are kept for later.
pub fn expand(text: &str, look: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 2..];
        let Some(end) = tail.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &tail[..end];
        match look(name) {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[start..start + end + 3]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

impl Value {
    pub fn as_str(&self) -> Result<&str, &'static str> {
        match self {
            Value::Str(s) => Ok(s),
            _ => Err("a string"),
        }
    }

    pub fn as_num(&self) -> Result<i64, &'static str> {
        match self {
            Value::Num(n) if *n >= 0 => Ok(*n),
            _ => Err("a number, zero or more"),
        }
    }

    pub fn as_strings(&self) -> Result<Vec<String>, &'static str> {
        const WANT: &str = "a list of strings";
        match self {
            Value::List(items) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned).map_err(|_| WANT))
                .collect(),
            _ => Err(WANT),
        }
    }

    pub fn as_pairs(&self) -> Result<Vec<(String, String)>, &'static str> {
        const WANT: &str = "a map of strings";
        match self {
            Value::Map(items) => items
                .iter()
                .map(|(k, v)| Ok((k.clone(), v.as_str().map_err(|_| WANT)?.to_owned())))
                .collect(),
            _ => Err(WANT),
        }
    }
}
