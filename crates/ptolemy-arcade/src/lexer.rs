// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use crate::ParseError;
use crate::syntax::{MAX_SOURCE_NESTING, Position, source_too_deep};

#[derive(Debug, Clone, PartialEq)]
pub enum TemplateChunk {
    Text(String),
    Tokens(Vec<Token>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Number(f64),
    Text(String),
    Template(Vec<TemplateChunk>),
    Identifier(String),
    Punctuation(&'static str),
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub position: Position,
}

// longest first, so "a >>>= b" lexes ">>>" before ">>"
const PUNCTUATION: &[&str] = &[
    ">>>", "?.", "++", "--", "+=", "-=", "*=", "/=", "==", "!=", "<=", ">=", "&&", "||", "<<",
    ">>", "+", "-", "*", "/", "%", "=", "<", ">", "!", "&", "|", "^", "~", "(", ")", "[", "]", "{",
    "}", ",", ";", ":", ".",
];

struct Lexer {
    chars: Vec<char>,
    index: usize,
    line: usize,
    column: usize,
    open_templates: usize,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>, ParseError> {
    let mut lexer = Lexer {
        chars: source.chars().collect(),
        index: 0,
        line: 1,
        column: 1,
        open_templates: 0,
    };
    lexer.tokens(false)
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.index + ahead).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.index).copied()?;
        self.index += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn position(&self) -> Position {
        Position {
            line: self.line,
            column: self.column,
        }
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            line: self.line,
            column: self.column,
        }
    }

    fn skip_space_and_comments(&mut self) -> Result<(), ParseError> {
        loop {
            match (self.peek(0), self.peek(1)) {
                (Some(c), _) if c.is_whitespace() => {
                    self.bump();
                }
                (Some('/'), Some('/')) => {
                    while let Some(c) = self.peek(0) {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                (Some('/'), Some('*')) => {
                    let start = self.position();
                    self.bump();
                    self.bump();
                    loop {
                        match (self.peek(0), self.peek(1)) {
                            (Some('*'), Some('/')) => {
                                self.bump();
                                self.bump();
                                break;
                            }
                            (Some(_), _) => {
                                self.bump();
                            }
                            (None, _) => {
                                return Err(ParseError {
                                    message: "comment is never closed".into(),
                                    line: start.line,
                                    column: start.column,
                                });
                            }
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    // inside a template, tokens stop at the brace that closes "${"
    fn tokens(&mut self, in_template: bool) -> Result<Vec<Token>, ParseError> {
        let mut tokens = Vec::new();
        let mut depth = 0usize;
        loop {
            self.skip_space_and_comments()?;
            let position = self.position();
            let Some(c) = self.peek(0) else {
                if in_template {
                    return Err(self.error("template expression is never closed"));
                }
                tokens.push(Token {
                    kind: TokenKind::End,
                    position,
                });
                return Ok(tokens);
            };
            if in_template && c == '}' && depth == 0 {
                self.bump();
                return Ok(tokens);
            }
            let kind = if c.is_ascii_digit()
                || (c == '.' && self.peek(1).is_some_and(|d| d.is_ascii_digit()))
            {
                TokenKind::Number(self.number()?)
            } else if c == '"' || c == '\'' {
                TokenKind::Text(self.text(c)?)
            } else if c == '`' {
                TokenKind::Template(self.template()?)
            } else if c.is_alphabetic() || c == '_' || c == '$' {
                let mut name = String::new();
                while let Some(c) = self.peek(0) {
                    if c.is_alphanumeric() || c == '_' || c == '$' {
                        name.push(c);
                        self.bump();
                    } else {
                        break;
                    }
                }
                TokenKind::Identifier(name)
            } else {
                let rest: String = self.chars[self.index..].iter().take(3).collect();
                let Some(found) = PUNCTUATION.iter().find(|p| rest.starts_with(**p)) else {
                    return Err(self.error(format!("unexpected character '{c}'")));
                };
                for _ in 0..found.chars().count() {
                    self.bump();
                }
                match *found {
                    "{" => depth += 1,
                    "}" => depth = depth.saturating_sub(1),
                    _ => {}
                }
                TokenKind::Punctuation(found)
            };
            tokens.push(Token { kind, position });
        }
    }

    fn number(&mut self) -> Result<f64, ParseError> {
        let mut text = String::new();
        if self.peek(0) == Some('0') && matches!(self.peek(1), Some('x' | 'X')) {
            self.bump();
            self.bump();
            while let Some(c) = self.peek(0).filter(|c| c.is_ascii_hexdigit()) {
                text.push(c);
                self.bump();
            }
            return u64::from_str_radix(&text, 16)
                .map(|n| n as f64)
                .map_err(|_| self.error("hexadecimal number has no digits"));
        }
        while let Some(c) = self.peek(0).filter(|c| c.is_ascii_digit() || *c == '.') {
            text.push(c);
            self.bump();
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let sign = self.peek(1);
            let digit_at = if matches!(sign, Some('+' | '-')) {
                2
            } else {
                1
            };
            if self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                for _ in 0..digit_at {
                    text.extend(self.bump());
                }
                while let Some(c) = self.peek(0).filter(|c| c.is_ascii_digit()) {
                    text.push(c);
                    self.bump();
                }
            }
        }
        text.parse()
            .map_err(|_| self.error(format!("'{text}' is not a number")))
    }

    fn escape(&mut self) -> Result<char, ParseError> {
        let Some(c) = self.bump() else {
            return Err(self.error("text ends inside an escape"));
        };
        Ok(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'b' => '\u{8}',
            'f' => '\u{c}',
            '0' => '\0',
            'u' => {
                let mut hex = String::new();
                if self.peek(0) == Some('{') {
                    self.bump();
                    while let Some(c) = self.bump() {
                        if c == '}' {
                            break;
                        }
                        hex.push(c);
                    }
                } else {
                    for _ in 0..4 {
                        hex.extend(self.bump());
                    }
                }
                u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| self.error(format!("'\\u{hex}' is not a character")))?
            }
            other => other,
        })
    }

    fn text(&mut self, quote: char) -> Result<String, ParseError> {
        let start = self.position();
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                Some('\\') => text.push(self.escape()?),
                Some(c) if c == quote => return Ok(text),
                Some(c) => text.push(c),
                None => {
                    return Err(ParseError {
                        message: "text is never closed".into(),
                        line: start.line,
                        column: start.column,
                    });
                }
            }
        }
    }

    fn template(&mut self) -> Result<Vec<TemplateChunk>, ParseError> {
        let start = self.position();
        self.bump();
        let mut chunks = Vec::new();
        let mut text = String::new();
        loop {
            match self.bump() {
                Some('\\') => text.push(self.escape()?),
                Some('`') => {
                    if !text.is_empty() {
                        chunks.push(TemplateChunk::Text(text));
                    }
                    return Ok(chunks);
                }
                Some('$') if self.peek(0) == Some('{') => {
                    self.bump();
                    if !text.is_empty() {
                        chunks.push(TemplateChunk::Text(std::mem::take(&mut text)));
                    }
                    self.open_templates += 1;
                    if self.open_templates > MAX_SOURCE_NESTING {
                        return Err(self.error(source_too_deep()));
                    }
                    let mut tokens = self.tokens(true)?;
                    self.open_templates -= 1;
                    tokens.push(Token {
                        kind: TokenKind::End,
                        position: self.position(),
                    });
                    chunks.push(TemplateChunk::Tokens(tokens));
                }
                Some(c) => text.push(c),
                None => {
                    return Err(ParseError {
                        message: "template literal is never closed".into(),
                        line: start.line,
                        column: start.column,
                    });
                }
            }
        }
    }
}
