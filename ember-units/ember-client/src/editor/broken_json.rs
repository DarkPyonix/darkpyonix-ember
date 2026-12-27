//! Reads what can be read of a JSON text that does not parse, as Code-OSS reads a settings file
//! (FR-L31.17): `visit` of `base/common/json.ts` at 1.139.1 with the visitor of
//! `ConfigurationModelParser` (`configurationModels.ts`). The steps below follow `visit`, because
//! which properties survive a mistake depends on where it goes on reading.

use serde_json::{Map, Number, Value};

/// How deep objects and arrays may nest, serde_json's own limit. A deeper text reads as empty.
const MAX_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    Comma,
    Colon,
    Text(String),
    Number(String),
    True,
    False,
    Null,
    End,
}

/// The object `text` holds, without the parts that cannot be read. Empty when it holds none.
pub fn read_object(text: &str) -> Map<String, Value> {
    let mut reader = Reader { chars: text.chars().collect(), pos: 0, token: Token::End, depth: 0, too_deep: false };
    reader.advance();
    match reader.value() {
        Some(Value::Object(object)) if !reader.too_deep => object,
        _ => Map::new(),
    }
}

struct Reader {
    chars: Vec<char>,
    pos: usize,
    token: Token,
    depth: usize,
    too_deep: bool,
}

impl Reader {
    /// Goes on to the next token; comments, white space and unknown words are passed over.
    fn advance(&mut self) {
        self.token = loop {
            if let Some(token) = self.scan() {
                break token;
            }
        };
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    /// The next token, or `None` for something that is passed over.
    fn scan(&mut self) -> Option<Token> {
        let Some(c) = self.peek() else { return Some(Token::End) };
        let start = self.pos;
        self.pos += 1;
        match c {
            '{' => Some(Token::OpenBrace),
            '}' => Some(Token::CloseBrace),
            '[' => Some(Token::OpenBracket),
            ']' => Some(Token::CloseBracket),
            ',' => Some(Token::Comma),
            ':' => Some(Token::Colon),
            '"' => Some(Token::Text(self.string())),
            '/' => {
                match self.peek() {
                    Some('/') => {
                        while self.peek().is_some_and(|c| !is_line_break(c)) {
                            self.pos += 1;
                        }
                    }
                    Some('*') => {
                        self.pos += 1;
                        let end = self.chars[self.pos..].windows(2).position(|two| two == ['*', '/']);
                        self.pos = end.map_or(self.chars.len(), |at| self.pos + at + 2);
                    }
                    _ => {}
                }
                None
            }
            '-' if self.peek().is_none_or(|c| !c.is_ascii_digit()) => None,
            '-' => {
                self.pos += 1;
                Some(Token::Number(self.number(start)))
            }
            '0'..='9' => Some(Token::Number(self.number(start))),
            _ if is_space(c) => None,
            _ => {
                while self.peek().is_some_and(|c| !is_space(c) && !"{}[]\":,/".contains(c)) {
                    self.pos += 1;
                }
                match self.chars[start..self.pos].iter().collect::<String>().as_str() {
                    "true" => Some(Token::True),
                    "false" => Some(Token::False),
                    "null" => Some(Token::Null),
                    _ => None,
                }
            }
        }
    }

    fn digits(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        self.pos > start
    }

    /// The number that starts at `start`; its first digit is already read.
    fn number(&mut self, start: usize) -> String {
        let text = |reader: &Self, end: usize| reader.chars[start..end].iter().collect::<String>();
        if self.chars[self.pos - 1] != '0' {
            self.digits();
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            if !self.digits() {
                return text(self, self.pos);
            }
        }
        let mut end = self.pos;
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            if self.digits() {
                end = self.pos;
            }
        }
        text(self, end)
    }

    /// The string whose opening quote is already read. It ends at the end of its line at the latest.
    fn string(&mut self) -> String {
        // UTF-16, as a character outside the basic plane is written as two escapes.
        let mut out: Vec<u16> = Vec::new();
        while let Some(c) = self.peek() {
            if c == '\n' || c == '\r' {
                break;
            }
            self.pos += 1;
            match c {
                '"' => break,
                '\\' => {
                    let Some(escaped) = self.peek() else { break };
                    self.pos += 1;
                    match escaped {
                        '"' | '\\' | '/' => out.push(escaped as u16),
                        'b' => out.push(0x08),
                        'f' => out.push(0x0c),
                        'n' => out.push(0x0a),
                        'r' => out.push(0x0d),
                        't' => out.push(0x09),
                        'u' => out.extend(self.hex4()),
                        _ => {}
                    }
                }
                _ => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
            }
        }
        String::from_utf16_lossy(&out)
    }

    fn hex4(&mut self) -> Option<u16> {
        let mut value = 0;
        for _ in 0..4 {
            let digit = self.peek()?.to_digit(16)?;
            self.pos += 1;
            value = value * 16 + digit as u16;
        }
        Some(value)
    }

    fn skip_to(&mut self, stops: [Token; 2]) {
        while self.token != Token::End && !stops.contains(&self.token) {
            self.advance();
        }
    }

    /// The value at the current token, or `None` when no value starts there.
    fn value(&mut self) -> Option<Value> {
        let value = match &self.token {
            Token::OpenBrace => return self.nested(|reader| Value::Object(reader.object())),
            Token::OpenBracket => return self.nested(|reader| Value::Array(reader.array())),
            Token::Text(text) => Value::String(text.clone()),
            Token::Number(text) => Value::Number(text.parse().unwrap_or(Number::from(0))),
            Token::True => Value::Bool(true),
            Token::False => Value::Bool(false),
            Token::Null => Value::Null,
            _ => return None,
        };
        self.advance();
        Some(value)
    }

    fn nested(&mut self, read: impl FnOnce(&mut Self) -> Value) -> Option<Value> {
        if self.depth == MAX_DEPTH {
            self.too_deep = true;
            self.pos = self.chars.len();
            self.token = Token::End;
            return None;
        }
        self.depth += 1;
        self.advance();
        let value = read(self);
        self.depth -= 1;
        // The closing bracket, unless the text ended before it.
        self.advance();
        Some(value)
    }

    fn object(&mut self) -> Map<String, Value> {
        let mut object = Map::new();
        while !matches!(self.token, Token::CloseBrace | Token::End) {
            if self.token == Token::Comma {
                self.advance();
            }
            if let Token::Text(name) = &self.token {
                let name = name.clone();
                self.advance();
                if self.token == Token::Colon {
                    self.advance();
                    if let Some(value) = self.value() {
                        object.insert(name, value);
                        continue;
                    }
                }
            }
            self.skip_to([Token::CloseBrace, Token::Comma]);
        }
        object
    }

    fn array(&mut self) -> Vec<Value> {
        let mut array = Vec::new();
        while !matches!(self.token, Token::CloseBracket | Token::End) {
            if self.token == Token::Comma {
                self.advance();
            }
            match self.value() {
                Some(value) => array.push(value),
                None => self.skip_to([Token::CloseBracket, Token::Comma]),
            }
        }
        array
    }
}

fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// White space and line breaks, as `json.ts` counts them.
fn is_space(c: char) -> bool {
    is_line_break(c)
        || matches!(c, ' ' | '\t' | '\u{b}' | '\u{c}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200b}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}
