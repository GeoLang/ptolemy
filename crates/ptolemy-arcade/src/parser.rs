// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

use crate::lexer::{TemplateChunk, Token, TokenKind, tokenize};
use crate::syntax::{
    Access, BinaryOperator, Expression, FunctionDeclaration, LogicalOperator, MAX_SOURCE_NESTING,
    Name, Position, Property, Statement, TemplatePart, UnaryOperator, source_too_deep,
};
use crate::{ParseError, with_enough_stack};

pub fn parse_statements(source: &str) -> Result<Vec<Statement>, ParseError> {
    let mut parser = Parser {
        tokens: tokenize(source)?,
        index: 0,
        depth: 0,
    };
    let mut statements = Vec::new();
    while !parser.at_end() {
        statements.push(parser.statement()?);
    }
    Ok(statements)
}

const KEYWORDS: &[&str] = &[
    "var", "if", "else", "for", "in", "of", "while", "break", "continue", "return", "function",
    "true", "false", "null",
];

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    depth: usize,
}

fn binary_level(level: usize, punctuation: &str) -> Option<BinaryOperator> {
    use BinaryOperator::*;
    Some(match (level, punctuation) {
        (0, "|") => BitwiseOr,
        (1, "^") => BitwiseXor,
        (2, "&") => BitwiseAnd,
        (3, "==") => Equal,
        (3, "!=") => NotEqual,
        (4, "<") => Less,
        (4, "<=") => LessOrEqual,
        (4, ">") => Greater,
        (4, ">=") => GreaterOrEqual,
        (5, "<<") => ShiftLeft,
        (5, ">>") => ShiftRight,
        (5, ">>>") => ShiftRightUnsigned,
        (6, "+") => Add,
        (6, "-") => Subtract,
        (7, "*") => Multiply,
        (7, "/") => Divide,
        (7, "%") => Remainder,
        _ => return None,
    })
}

const BINARY_LEVELS: usize = 8;

impl Parser {
    fn token(&self) -> &Token {
        &self.tokens[self.index.min(self.tokens.len() - 1)]
    }

    fn position(&self) -> Position {
        self.token().position
    }

    fn at_end(&self) -> bool {
        self.token().kind == TokenKind::End
    }

    fn advance(&mut self) -> Token {
        let token = self.token().clone();
        if self.index < self.tokens.len() - 1 {
            self.index += 1;
        }
        token
    }

    fn error_at(&self, position: Position, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            line: position.line,
            column: position.column,
        }
    }

    fn unexpected(&self) -> ParseError {
        let found = match &self.token().kind {
            TokenKind::End => "the end of the expression".to_string(),
            TokenKind::Number(n) => format!("number {n}"),
            TokenKind::Text(t) => format!("text \"{t}\""),
            TokenKind::Template(_) => "a template literal".to_string(),
            TokenKind::Identifier(name) => format!("'{name}'"),
            TokenKind::Punctuation(p) => format!("'{p}'"),
        };
        self.error_at(self.position(), format!("unexpected {found}"))
    }

    fn is(&self, punctuation: &str) -> bool {
        matches!(&self.token().kind, TokenKind::Punctuation(p) if *p == punctuation)
    }

    fn eat(&mut self, punctuation: &str) -> bool {
        if self.is(punctuation) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, punctuation: &str) -> Result<(), ParseError> {
        if self.eat(punctuation) {
            Ok(())
        } else {
            Err(self.error_at(
                self.position(),
                format!("expected '{punctuation}', found {}", self.found_text()),
            ))
        }
    }

    fn found_text(&self) -> String {
        match &self.token().kind {
            TokenKind::End => "the end".into(),
            TokenKind::Identifier(name) => format!("'{name}'"),
            TokenKind::Punctuation(p) => format!("'{p}'"),
            TokenKind::Number(n) => n.to_string(),
            TokenKind::Text(t) => format!("\"{t}\""),
            TokenKind::Template(_) => "a template literal".into(),
        }
    }

    fn keyword(&self) -> Option<String> {
        match &self.token().kind {
            TokenKind::Identifier(name) => {
                let folded = name.to_lowercase();
                KEYWORDS.contains(&folded.as_str()).then_some(folded)
            }
            _ => None,
        }
    }

    fn is_keyword(&self, keyword: &str) -> bool {
        self.keyword().as_deref() == Some(keyword)
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        if self.is_keyword(keyword) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn name(&mut self) -> Result<Name, ParseError> {
        if self.keyword().is_some() {
            return Err(self.unexpected());
        }
        match self.advance().kind {
            TokenKind::Identifier(name) => Ok(Name::new(&name)),
            _ => {
                self.index -= 1;
                Err(self.unexpected())
            }
        }
    }

    fn end_statement(&mut self) {
        self.eat(";");
    }

    fn nested<T>(
        &mut self,
        parse: fn(&mut Parser) -> Result<T, ParseError>,
    ) -> Result<T, ParseError> {
        self.depth += 1;
        if self.depth > MAX_SOURCE_NESTING {
            return Err(self.error_at(self.position(), source_too_deep()));
        }
        let parsed = with_enough_stack(|| parse(self));
        self.depth -= 1;
        parsed
    }

    fn statement(&mut self) -> Result<Statement, ParseError> {
        self.nested(Parser::one_statement)
    }

    fn one_statement(&mut self) -> Result<Statement, ParseError> {
        if self.eat(";") {
            return Ok(Statement::Empty);
        }
        if self.is("{") {
            return self.block().map(Statement::Block);
        }
        match self.keyword().as_deref() {
            Some("var") => {
                self.advance();
                let declaration = self.var_declaration()?;
                self.end_statement();
                Ok(declaration)
            }
            Some("if") => self.if_statement(),
            Some("for") => self.for_statement(),
            Some("while") => {
                self.advance();
                self.expect("(")?;
                let condition = self.expression()?;
                self.expect(")")?;
                let body = Box::new(self.statement()?);
                Ok(Statement::While { condition, body })
            }
            Some("break") => {
                self.advance();
                self.end_statement();
                Ok(Statement::Break)
            }
            Some("continue") => {
                self.advance();
                self.end_statement();
                Ok(Statement::Continue)
            }
            Some("return") => {
                let line = self.advance().position.line;
                let ends_here =
                    self.at_end() || self.is(";") || self.is("}") || self.position().line != line;
                let value = if ends_here {
                    None
                } else {
                    Some(self.expression()?)
                };
                self.end_statement();
                Ok(Statement::Return(value))
            }
            Some("function") => self.function_declaration(),
            _ => {
                let expression = self.expression()?;
                self.end_statement();
                Ok(Statement::Expression(expression))
            }
        }
    }

    fn block(&mut self) -> Result<Vec<Statement>, ParseError> {
        self.expect("{")?;
        let mut statements = Vec::new();
        while !self.is("}") {
            if self.at_end() {
                return Err(self.unexpected());
            }
            statements.push(self.statement()?);
        }
        self.advance();
        Ok(statements)
    }

    fn var_declaration(&mut self) -> Result<Statement, ParseError> {
        let mut declarations = Vec::new();
        loop {
            let name = self.name()?;
            let value = if self.eat("=") {
                Some(self.expression()?)
            } else {
                None
            };
            declarations.push((name, value));
            if !self.eat(",") {
                return Ok(Statement::Var(declarations));
            }
        }
    }

    fn if_statement(&mut self) -> Result<Statement, ParseError> {
        let mut branches = Vec::new();
        while self.eat_keyword("if") {
            self.expect("(")?;
            let condition = self.expression()?;
            self.expect(")")?;
            branches.push((condition, self.statement()?));
            if !self.eat_keyword("else") {
                return Ok(Statement::If {
                    branches,
                    otherwise: None,
                });
            }
        }
        Ok(Statement::If {
            branches,
            otherwise: Some(Box::new(self.statement()?)),
        })
    }

    fn loop_variable(&mut self) -> Option<(Name, bool, bool)> {
        let start = self.index;
        let declared = self.eat_keyword("var");
        let name = self.name().ok();
        let of = self.is_keyword("of");
        match name {
            Some(name) if of || self.is_keyword("in") => {
                self.advance();
                Some((name, declared, of))
            }
            _ => {
                self.index = start;
                None
            }
        }
    }

    fn for_statement(&mut self) -> Result<Statement, ParseError> {
        self.advance();
        self.expect("(")?;
        if let Some((variable, declared, of)) = self.loop_variable() {
            let iterable = self.expression()?;
            self.expect(")")?;
            let body = Box::new(self.statement()?);
            return Ok(if of {
                Statement::ForOf {
                    variable,
                    declared,
                    iterable,
                    body,
                }
            } else {
                Statement::ForIn {
                    variable,
                    declared,
                    iterable,
                    body,
                }
            });
        }
        let init = if self.is(";") {
            None
        } else if self.eat_keyword("var") {
            Some(Box::new(self.var_declaration()?))
        } else {
            Some(Box::new(Statement::Expression(self.expression()?)))
        };
        self.expect(";")?;
        let condition = if self.is(";") {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(";")?;
        let step = if self.is(")") {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(")")?;
        let body = Box::new(self.statement()?);
        Ok(Statement::For {
            init,
            condition,
            step,
            body,
        })
    }

    fn function_declaration(&mut self) -> Result<Statement, ParseError> {
        self.advance();
        let name = self.name()?;
        self.expect("(")?;
        let mut parameters = Vec::new();
        if !self.eat(")") {
            loop {
                parameters.push(self.name()?);
                if self.eat(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        let body = self.block()?;
        Ok(Statement::Function(Arc::new(FunctionDeclaration {
            name,
            parameters,
            body,
        })))
    }

    fn expression(&mut self) -> Result<Expression, ParseError> {
        self.nested(Parser::one_expression)
    }

    fn one_expression(&mut self) -> Result<Expression, ParseError> {
        let target = self.logical_or()?;
        let operator = match &self.token().kind {
            TokenKind::Punctuation("=") => None,
            TokenKind::Punctuation("+=") => Some(BinaryOperator::Add),
            TokenKind::Punctuation("-=") => Some(BinaryOperator::Subtract),
            TokenKind::Punctuation("*=") => Some(BinaryOperator::Multiply),
            TokenKind::Punctuation("/=") => Some(BinaryOperator::Divide),
            _ => return Ok(target),
        };
        let position = self.position();
        if !matches!(
            target,
            Expression::Identifier(..) | Expression::Member { .. }
        ) {
            return Err(self.error_at(position, "only a variable or a member can be assigned"));
        }
        self.advance();
        let value = self.expression()?;
        Ok(Expression::Assign {
            target: Box::new(target),
            operator,
            value: Box::new(value),
        })
    }

    fn logical_or(&mut self) -> Result<Expression, ParseError> {
        self.logical(LogicalOperator::Or, "||", |parser| {
            parser.logical(LogicalOperator::And, "&&", |parser| parser.binary(0))
        })
    }

    fn logical(
        &mut self,
        operator: LogicalOperator,
        punctuation: &str,
        operand: fn(&mut Parser) -> Result<Expression, ParseError>,
    ) -> Result<Expression, ParseError> {
        let first = operand(self)?;
        if !self.is(punctuation) {
            return Ok(first);
        }
        let mut operands = vec![first];
        while self.eat(punctuation) {
            operands.push(operand(self)?);
        }
        Ok(Expression::Logical { operator, operands })
    }

    fn binary_operator(&self, level: usize) -> Option<BinaryOperator> {
        match &self.token().kind {
            TokenKind::Punctuation(p) => binary_level(level, p),
            _ => None,
        }
    }

    fn binary(&mut self, lowest_level: usize) -> Result<Expression, ParseError> {
        let mut first = self.unary()?;
        for level in (lowest_level..BINARY_LEVELS).rev() {
            let mut rest = Vec::new();
            while let Some(operator) = self.binary_operator(level) {
                self.advance();
                rest.push((operator, self.binary(level + 1)?));
            }
            if !rest.is_empty() {
                first = Expression::Binary {
                    first: Box::new(first),
                    rest,
                };
            }
        }
        Ok(first)
    }

    fn unary(&mut self) -> Result<Expression, ParseError> {
        let operator = match &self.token().kind {
            TokenKind::Punctuation("!") => Some(UnaryOperator::Not),
            TokenKind::Punctuation("-") => Some(UnaryOperator::Negate),
            TokenKind::Punctuation("+") => Some(UnaryOperator::Plus),
            TokenKind::Punctuation("~") => Some(UnaryOperator::BitwiseNot),
            _ => None,
        };
        if let Some(operator) = operator {
            self.advance();
            let operand = self.nested(Parser::unary)?;
            return Ok(Expression::Unary {
                operator,
                operand: Box::new(operand),
            });
        }
        let by = if self.is("++") {
            Some(1.0)
        } else if self.is("--") {
            Some(-1.0)
        } else {
            None
        };
        if let Some(by) = by {
            let position = self.advance().position;
            let target = self.nested(Parser::unary)?;
            return increment(target, by, true, position);
        }
        let expression = self.postfix()?;
        let by = if self.is("++") {
            1.0
        } else if self.is("--") {
            -1.0
        } else {
            return Ok(expression);
        };
        let position = self.advance().position;
        increment(expression, by, false, position)
    }

    fn postfix(&mut self) -> Result<Expression, ParseError> {
        let object = self.primary()?;
        let mut path = Vec::new();
        loop {
            let position = self.position();
            let safe = self.is("?.");
            let property = if self.eat("[") {
                self.computed_property()?
            } else if self.eat(".") {
                Property::Name(self.property_name()?.into())
            } else if !self.eat("?.") {
                break;
            } else if self.eat("[") {
                self.computed_property()?
            } else {
                Property::Name(self.property_name()?.into())
            };
            path.push(Access {
                property,
                safe,
                position,
            });
        }
        if path.is_empty() {
            return Ok(object);
        }
        Ok(Expression::Member {
            object: Box::new(object),
            path,
        })
    }

    fn computed_property(&mut self) -> Result<Property, ParseError> {
        let index = self.expression()?;
        self.expect("]")?;
        Ok(Property::Computed(Box::new(index)))
    }

    fn property_name(&mut self) -> Result<String, ParseError> {
        match self.advance().kind {
            TokenKind::Identifier(name) => Ok(name),
            _ => {
                self.index -= 1;
                Err(self.unexpected())
            }
        }
    }

    fn primary(&mut self) -> Result<Expression, ParseError> {
        let token = self.token().clone();
        match token.kind {
            TokenKind::Number(n) => {
                self.advance();
                Ok(Expression::Number(n))
            }
            TokenKind::Text(text) => {
                self.advance();
                Ok(Expression::Text(text.into()))
            }
            TokenKind::Template(chunks) => {
                self.advance();
                let mut parts = Vec::new();
                for chunk in chunks {
                    parts.push(match chunk {
                        TemplateChunk::Text(text) => TemplatePart::Text(text),
                        TemplateChunk::Tokens(tokens) => {
                            let mut inner = Parser {
                                tokens,
                                index: 0,
                                depth: self.depth,
                            };
                            let expression = inner.expression()?;
                            if !inner.at_end() {
                                return Err(inner.unexpected());
                            }
                            TemplatePart::Expression(expression)
                        }
                    });
                }
                Ok(Expression::Template(parts))
            }
            TokenKind::Punctuation("(") => {
                self.advance();
                let expression = self.expression()?;
                self.expect(")")?;
                Ok(expression)
            }
            TokenKind::Punctuation("[") => {
                self.advance();
                let mut items = Vec::new();
                while !self.eat("]") {
                    items.push(self.expression()?);
                    if !self.eat(",") {
                        self.expect("]")?;
                        break;
                    }
                }
                Ok(Expression::Array(items))
            }
            TokenKind::Punctuation("{") => {
                self.advance();
                let mut entries = Vec::new();
                while !self.eat("}") {
                    let key = match self.advance().kind {
                        TokenKind::Text(key) | TokenKind::Identifier(key) => key,
                        _ => {
                            self.index -= 1;
                            return Err(self.unexpected());
                        }
                    };
                    self.expect(":")?;
                    entries.push((key, self.expression()?));
                    if !self.eat(",") {
                        self.expect("}")?;
                        break;
                    }
                }
                Ok(Expression::Dictionary(entries))
            }
            TokenKind::Identifier(_) => match self.keyword().as_deref() {
                Some("true") => {
                    self.advance();
                    Ok(Expression::Boolean(true))
                }
                Some("false") => {
                    self.advance();
                    Ok(Expression::Boolean(false))
                }
                Some("null") => {
                    self.advance();
                    Ok(Expression::Null)
                }
                Some(_) => Err(self.unexpected()),
                None => {
                    let name = self.name()?;
                    if !self.eat("(") {
                        return Ok(Expression::Identifier(name, token.position));
                    }
                    let mut arguments = Vec::new();
                    while !self.eat(")") {
                        arguments.push(self.expression()?);
                        if !self.eat(",") {
                            self.expect(")")?;
                            break;
                        }
                    }
                    Ok(Expression::Call {
                        callee: name,
                        arguments,
                        position: token.position,
                    })
                }
            },
            _ => Err(self.unexpected()),
        }
    }
}

fn increment(
    target: Expression,
    by: f64,
    prefix: bool,
    position: Position,
) -> Result<Expression, ParseError> {
    if !matches!(
        target,
        Expression::Identifier(..) | Expression::Member { .. }
    ) {
        return Err(ParseError {
            message: "only a variable or a member can be incremented".into(),
            line: position.line,
            column: position.column,
        });
    }
    Ok(Expression::Increment {
        target: Box::new(target),
        by,
        prefix,
    })
}
