// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::sync::Arc;

pub const MAX_SOURCE_NESTING: usize = 100;

pub fn source_too_deep() -> String {
    format!("the expression nests deeper than {MAX_SOURCE_NESTING} levels")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Name {
    pub written: String,
    pub folded: String,
}

impl Name {
    pub fn new(written: &str) -> Name {
        Name {
            written: written.to_string(),
            folded: written.to_lowercase(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FunctionDeclaration {
    pub name: Name,
    pub parameters: Vec<Name>,
    pub body: Vec<Statement>,
}

#[derive(Debug, Clone)]
pub enum Statement {
    Var(Vec<(Name, Option<Expression>)>),
    Expression(Expression),
    If {
        branches: Vec<(Expression, Statement)>,
        otherwise: Option<Box<Statement>>,
    },
    Block(Vec<Statement>),
    For {
        init: Option<Box<Statement>>,
        condition: Option<Expression>,
        step: Option<Expression>,
        body: Box<Statement>,
    },
    ForIn {
        variable: Name,
        declared: bool,
        iterable: Expression,
        body: Box<Statement>,
    },
    ForOf {
        variable: Name,
        declared: bool,
        iterable: Expression,
        body: Box<Statement>,
    },
    While {
        condition: Expression,
        body: Box<Statement>,
    },
    Break,
    Continue,
    Return(Option<Expression>),
    Function(Arc<FunctionDeclaration>),
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOperator {
    Not,
    Negate,
    Plus,
    BitwiseNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    BitwiseAnd,
    BitwiseOr,
    BitwiseXor,
    ShiftLeft,
    ShiftRight,
    ShiftRightUnsigned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOperator {
    And,
    Or,
}

#[derive(Debug, Clone)]
pub enum TemplatePart {
    Text(String),
    Expression(Expression),
}

#[derive(Debug, Clone)]
pub enum Property {
    Name(Arc<str>),
    Computed(Box<Expression>),
}

#[derive(Debug, Clone)]
pub struct Access {
    pub property: Property,
    pub safe: bool,
    pub position: Position,
}

// operators of one precedence and member accesses are lists, so a long line of them does not nest
#[derive(Debug, Clone)]
pub enum Expression {
    Null,
    Boolean(bool),
    Number(f64),
    Text(Arc<str>),
    Template(Vec<TemplatePart>),
    Array(Vec<Expression>),
    Dictionary(Vec<(String, Expression)>),
    Identifier(Name, Position),
    Member {
        object: Box<Expression>,
        path: Vec<Access>,
    },
    Call {
        callee: Name,
        arguments: Vec<Expression>,
        position: Position,
    },
    Unary {
        operator: UnaryOperator,
        operand: Box<Expression>,
    },
    Binary {
        first: Box<Expression>,
        rest: Vec<(BinaryOperator, Expression)>,
    },
    Logical {
        operator: LogicalOperator,
        operands: Vec<Expression>,
    },
    Assign {
        target: Box<Expression>,
        operator: Option<BinaryOperator>,
        value: Box<Expression>,
    },
    Increment {
        target: Box<Expression>,
        by: f64,
        prefix: bool,
    },
}
