// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

pub mod functions;
pub mod host;
mod interpreter;
mod lexer;
pub mod memory;
mod parser;
pub mod rule_result;
pub mod syntax;
pub mod value;

use std::collections::BTreeSet;
use std::fmt;

pub use host::{Answer, Bind, GeometryQuery, Host, Output, Statistic};
pub use interpreter::{Globals, evaluate};
pub use value::Value;

use syntax::{Expression, Property, Statement, TemplatePart};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}, column {}: {}",
            self.line, self.column, self.message
        )
    }
}

impl std::error::Error for ParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcadeError {
    pub message: String,
    pub position: Option<syntax::Position>,
}

impl ArcadeError {
    pub fn new(message: impl Into<String>) -> ArcadeError {
        ArcadeError {
            message: message.into(),
            position: None,
        }
    }

    pub fn at(self, position: syntax::Position) -> ArcadeError {
        ArcadeError {
            position: self.position.or(Some(position)),
            ..self
        }
    }
}

impl fmt::Display for ArcadeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some(position) => write!(
                f,
                "line {}, column {}: {}",
                position.line, position.column, self.message
            ),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ArcadeError {}

#[derive(Debug, Clone)]
pub struct Program {
    statements: Vec<Statement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeatureSetName {
    Literal(String),
    NotLiteral,
}

pub fn parse(source: &str) -> Result<Program, ParseError> {
    Ok(Program {
        statements: parser::parse_statements(source)?,
    })
}

// a debug build uses up to 22 KiB of stack for each level, and tokio's threads have 2 MiB
const FREE_STACK_BYTES: usize = 256 * 1024;
const ADDED_STACK_BYTES: usize = 1024 * 1024;

fn with_enough_stack<T>(run: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(FREE_STACK_BYTES, ADDED_STACK_BYTES, run)
}

const SUPPORTED_GLOBALS: &[&str] = &[
    "$feature",
    "$originalfeature",
    "$editcontext",
    "$datastore",
    "$featureset",
];

impl Program {
    pub fn unsupported_functions(&self) -> Vec<String> {
        let mut declared = BTreeSet::new();
        let mut calls = Vec::new();
        let mut globals = Vec::new();
        walk_statements(&self.statements, &mut |node| match node {
            Node::Declaration(name) => {
                declared.insert(name.to_string());
            }
            Node::Call(name, _) => calls.push(name.written.clone()),
            Node::Identifier(name) if name.folded.starts_with('$') => {
                globals.push(name.written.clone())
            }
            Node::Identifier(_) => {}
        });
        let mut unsupported = Vec::new();
        for name in calls {
            let folded = name.to_lowercase();
            if !declared.contains(&folded)
                && !functions::is_supported(&folded)
                && !unsupported.contains(&name)
            {
                unsupported.push(name);
            }
        }
        for name in globals {
            if !SUPPORTED_GLOBALS.contains(&name.to_lowercase().as_str())
                && !unsupported.contains(&name)
            {
                unsupported.push(name);
            }
        }
        unsupported
    }

    pub fn feature_set_names(&self) -> Vec<FeatureSetName> {
        self.second_arguments_of("featuresetbyname")
    }

    pub fn relationship_names(&self) -> Vec<FeatureSetName> {
        self.second_arguments_of("featuresetbyrelationshipname")
    }

    fn second_arguments_of(&self, function: &str) -> Vec<FeatureSetName> {
        let mut names = Vec::new();
        walk_statements(&self.statements, &mut |node| match node {
            Node::Call(name, arguments) if name.folded == function => {
                names.push(match arguments.get(1) {
                    Some(Expression::Text(text)) => FeatureSetName::Literal(text.to_string()),
                    _ => FeatureSetName::NotLiteral,
                })
            }
            // arcade calls a function passed as a callback too
            Node::Identifier(name) if name.folded == function => {
                names.push(FeatureSetName::NotLiteral)
            }
            _ => {}
        });
        names
    }
}

enum Node<'a> {
    Declaration(&'a str),
    Call(&'a syntax::Name, &'a [Expression]),
    Identifier(&'a syntax::Name),
}

fn walk_statements<'a>(statements: &'a [Statement], visit: &mut impl FnMut(Node<'a>)) {
    for statement in statements {
        walk_statement(statement, visit);
    }
}

fn walk_statement<'a>(statement: &'a Statement, visit: &mut impl FnMut(Node<'a>)) {
    match statement {
        Statement::Var(declarations) => {
            for (_, value) in declarations {
                if let Some(value) = value {
                    walk_expression(value, visit);
                }
            }
        }
        Statement::Expression(expression) => walk_expression(expression, visit),
        Statement::If {
            branches,
            otherwise,
        } => {
            for (condition, then) in branches {
                walk_expression(condition, visit);
                walk_statement(then, visit);
            }
            if let Some(otherwise) = otherwise {
                walk_statement(otherwise, visit);
            }
        }
        Statement::Block(statements) => walk_statements(statements, visit),
        Statement::For {
            init,
            condition,
            step,
            body,
        } => {
            if let Some(init) = init {
                walk_statement(init, visit);
            }
            for expression in condition.iter().chain(step) {
                walk_expression(expression, visit);
            }
            walk_statement(body, visit);
        }
        Statement::ForIn { iterable, body, .. } | Statement::ForOf { iterable, body, .. } => {
            walk_expression(iterable, visit);
            walk_statement(body, visit);
        }
        Statement::While { condition, body } => {
            walk_expression(condition, visit);
            walk_statement(body, visit);
        }
        Statement::Return(Some(expression)) => walk_expression(expression, visit),
        Statement::Function(declaration) => {
            visit(Node::Declaration(&declaration.name.folded));
            walk_statements(&declaration.body, visit);
        }
        Statement::Return(None) | Statement::Break | Statement::Continue | Statement::Empty => {}
    }
}

fn walk_expression<'a>(expression: &'a Expression, visit: &mut impl FnMut(Node<'a>)) {
    match expression {
        Expression::Null | Expression::Boolean(_) | Expression::Number(_) | Expression::Text(_) => {
        }
        Expression::Template(parts) => {
            for part in parts {
                if let TemplatePart::Expression(expression) = part {
                    walk_expression(expression, visit);
                }
            }
        }
        Expression::Array(items) => {
            for item in items {
                walk_expression(item, visit);
            }
        }
        Expression::Dictionary(entries) => {
            for (_, item) in entries {
                walk_expression(item, visit);
            }
        }
        Expression::Identifier(name, _) => visit(Node::Identifier(name)),
        Expression::Member { object, path } => {
            walk_expression(object, visit);
            for access in path {
                if let Property::Computed(index) = &access.property {
                    walk_expression(index, visit);
                }
            }
        }
        Expression::Call {
            callee, arguments, ..
        } => {
            visit(Node::Call(callee, arguments));
            for argument in arguments {
                walk_expression(argument, visit);
            }
        }
        Expression::Unary { operand, .. } => walk_expression(operand, visit),
        Expression::Binary { first, rest } => {
            walk_expression(first, visit);
            for (_, operand) in rest {
                walk_expression(operand, visit);
            }
        }
        Expression::Logical { operands, .. } => {
            for operand in operands {
                walk_expression(operand, visit);
            }
        }
        Expression::Assign { target, value, .. } => {
            walk_expression(target, visit);
            walk_expression(value, visit);
        }
        Expression::Increment { target, .. } => walk_expression(target, visit),
    }
}
