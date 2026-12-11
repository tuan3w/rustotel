// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! Reader of the tab separated golden files written by `gen.py` (format: see its docstring).

use std::path::Path;

/// A decoded `M` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    Str(String),
    Int(i64),
}

/// One data line of a golden file, consumed token by token.
pub struct Row {
    tokens: Vec<String>,
    pos: usize,
    context: String,
}

pub fn rows(file: &str) -> Vec<Row> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(file);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    text.split('\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty() && !line.starts_with('#'))
        .map(|(number, line)| Row {
            tokens: line.split('\t').map(str::to_owned).collect(),
            pos: 0,
            context: format!("{file}:{}", number + 1),
        })
        .collect()
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('u') => {
                let hex: String = chars.by_ref().skip(1).take_while(|&h| h != '}').collect();
                let code = u32::from_str_radix(&hex, 16).expect("hex escape");
                out.push(char::from_u32(code).expect("scalar value"));
            }
            other => panic!("bad escape {other:?} in {text:?}"),
        }
    }
    out
}

impl Row {
    pub fn context(&self) -> &str {
        &self.context
    }

    fn next(&mut self) -> &str {
        let token = self
            .tokens
            .get(self.pos)
            .unwrap_or_else(|| panic!("{}: row ended early", self.context));
        self.pos += 1;
        token
    }

    fn tagged(&mut self, tag: char) -> String {
        let context = self.context.clone();
        let token = self.next();
        let rest = token
            .strip_prefix(tag)
            .unwrap_or_else(|| panic!("{context}: expected {tag}, got {token:?}"));
        rest.to_owned()
    }

    /// Consumes an `N` token if it is next.
    pub fn is_none(&mut self) -> bool {
        let none = self.tokens.get(self.pos).is_some_and(|token| token == "N");
        self.pos += usize::from(none);
        none
    }

    /// Whether the next token starts with `tag`, without consuming it.
    pub fn next_is(&self, tag: char) -> bool {
        self.tokens
            .get(self.pos)
            .is_some_and(|token| token.starts_with(tag))
    }

    pub fn raw(&mut self) -> String {
        self.next().to_owned()
    }

    pub fn str(&mut self) -> String {
        unescape(&self.tagged('S'))
    }

    pub fn opt_str(&mut self) -> Option<String> {
        (!self.is_none()).then(|| self.str())
    }

    pub fn int(&mut self) -> i64 {
        let text = self.tagged('I');
        text.parse()
            .unwrap_or_else(|err| panic!("{}: {text:?}: {err}", self.context))
    }

    pub fn opt_int(&mut self) -> Option<i64> {
        (!self.is_none()).then(|| self.int())
    }

    pub fn bool(&mut self) -> bool {
        match self.tagged('B').as_str() {
            "1" => true,
            "0" => false,
            other => panic!("{}: bad bool {other:?}", self.context),
        }
    }

    pub fn opt_bool(&mut self) -> Option<bool> {
        (!self.is_none()).then(|| self.bool())
    }

    /// `N`, or an `L2` of a host (`S` or `N`) and a port (`I` or `N`).
    pub fn opt_addr(&mut self) -> Option<(Option<String>, Option<i64>)> {
        if self.is_none() {
            return None;
        }
        assert_eq!(self.tagged('L'), "2", "{}: address is a pair", self.context);
        let host = self.opt_str();
        Some((host, self.opt_int()))
    }

    pub fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> T) -> Vec<T> {
        let count: usize = self.tagged('L').parse().expect("list length");
        (0..count).map(|_| item(self)).collect()
    }

    pub fn strs(&mut self) -> Vec<String> {
        self.list(Self::str)
    }

    /// An `M` of `S` keys and `item` values.
    pub fn map<T>(&mut self, mut item: impl FnMut(&mut Self) -> T) -> Vec<(String, T)> {
        let count: usize = self.tagged('M').parse().expect("map length");
        (0..count)
            .map(|_| {
                let key = self.str();
                (key, item(self))
            })
            .collect()
    }

    pub fn val(&mut self) -> Val {
        if self.next_is('I') {
            Val::Int(self.int())
        } else {
            Val::Str(self.str())
        }
    }

    pub fn attrs(&mut self) -> Vec<(String, Val)> {
        self.map(Self::val)
    }

    pub fn finish(self) {
        assert_eq!(
            self.pos,
            self.tokens.len(),
            "{}: unread tokens",
            self.context
        );
    }
}
