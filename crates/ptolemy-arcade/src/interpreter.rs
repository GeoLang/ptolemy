// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use time::OffsetDateTime;

use crate::functions::{self, Context};
use crate::host::Host;
use crate::syntax::{
    BinaryOperator, Expression, FunctionDeclaration, LogicalOperator, Name, Property, Statement,
    TemplatePart, UnaryOperator,
};
use crate::value::{Value, compare, keys_match, lock, strictly_equal, to_number, to_text};
use crate::{ArcadeError, Program};

pub struct Globals {
    variables: Vec<(String, Value)>,
    pub now: OffsetDateTime,
}

impl Globals {
    pub fn new(now: OffsetDateTime) -> Globals {
        Globals {
            variables: Vec::new(),
            now,
        }
    }

    pub fn with(mut self, name: &str, value: Value) -> Globals {
        self.variables.push((name.to_string(), value));
        self
    }

    fn get(&self, name: &str) -> Option<&Value> {
        self.variables
            .iter()
            .find(|(k, _)| keys_match(k, name))
            .map(|(_, v)| v)
    }
}

pub async fn evaluate<H: Host>(
    program: &Program,
    globals: &Globals,
    host: &mut H,
) -> Result<Value, ArcadeError> {
    let mut interpreter = Interpreter {
        host,
        context: Context { now: globals.now },
        globals,
        global_scope: Scope::default(),
        frames: Vec::new(),
        last_value: Value::Null,
        loop_steps: 0,
    };
    match interpreter.block(&program.statements).await? {
        Flow::Return(value) => Ok(value),
        Flow::Normal => Ok(interpreter.last_value),
        Flow::Break | Flow::Continue => Err(ArcadeError::new(
            "break and continue are only allowed inside a loop",
        )),
    }
}

type Evaluation<'a, T> = Pin<Box<dyn Future<Output = Result<T, ArcadeError>> + Send + 'a>>;

#[derive(Default)]
struct Scope {
    variables: HashMap<String, Value>,
    functions: HashMap<String, Arc<FunctionDeclaration>>,
}

enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

// arcade evaluates only the branch these pick, so a guarded index never raises
const LAZY_FUNCTIONS: &[&str] = &["iif", "when", "decode"];

// a rule runs inside a commit that holds branch locks, so a runaway loop must end
const MAX_LOOP_STEPS: u64 = 10_000_000;
// each call nests a boxed future, and polling them recurses on the stack
const MAX_CALL_DEPTH: usize = 200;

struct Interpreter<'a, H: Host> {
    host: &'a mut H,
    context: Context,
    globals: &'a Globals,
    global_scope: Scope,
    frames: Vec<Scope>,
    last_value: Value,
    loop_steps: u64,
}

fn require_boolean(value: Value, what: &str) -> Result<bool, ArcadeError> {
    match value {
        Value::Boolean(b) => Ok(b),
        other => Err(ArcadeError::new(format!(
            "{what} must be a Boolean, not a {}",
            other.type_name()
        ))),
    }
}

fn array_index(index: f64, len: usize) -> Option<usize> {
    if index.fract() != 0.0 {
        return None;
    }
    let resolved = if index < 0.0 {
        len as f64 + index
    } else {
        index
    };
    (resolved >= 0.0 && resolved < len as f64).then_some(resolved as usize)
}

impl<H: Host> Interpreter<'_, H> {
    fn scope(&mut self) -> &mut Scope {
        match self.frames.last_mut() {
            Some(frame) => frame,
            None => &mut self.global_scope,
        }
    }

    fn count_loop_step(&mut self) -> Result<(), ArcadeError> {
        self.loop_steps += 1;
        if self.loop_steps > MAX_LOOP_STEPS {
            return Err(ArcadeError::new(format!(
                "the expression ran more than {MAX_LOOP_STEPS} loop steps"
            )));
        }
        Ok(())
    }

    fn lookup(&self, name: &Name) -> Option<Value> {
        if name.folded.starts_with('$') {
            return self.globals.get(&name.folded).cloned();
        }
        let frames = self.frames.last().into_iter().chain([&self.global_scope]);
        for scope in frames {
            if let Some(value) = scope.variables.get(&name.folded) {
                return Some(value.clone());
            }
            if let Some(function) = scope.functions.get(&name.folded) {
                return Some(Value::Function(function.clone()));
            }
        }
        match name.folded.as_str() {
            "infinity" => Some(Value::Number(f64::INFINITY)),
            "pi" => Some(Value::Number(std::f64::consts::PI)),
            folded if functions::is_supported(folded) => Some(Value::Builtin(name.written.clone())),
            _ => None,
        }
    }

    fn user_function(&self, name: &str) -> Option<Arc<FunctionDeclaration>> {
        self.frames
            .last()
            .into_iter()
            .chain([&self.global_scope])
            .find_map(|scope| scope.functions.get(name).cloned())
    }

    fn assign_variable(&mut self, name: &Name, value: Value) -> Result<(), ArcadeError> {
        if name.folded.starts_with('$') {
            return Err(ArcadeError::new(format!(
                "{} cannot be assigned",
                name.written
            )));
        }
        if let Some(frame) = self.frames.last_mut()
            && let Some(slot) = frame.variables.get_mut(&name.folded)
        {
            *slot = value;
            return Ok(());
        }
        match self.global_scope.variables.get_mut(&name.folded) {
            Some(slot) => {
                *slot = value;
                Ok(())
            }
            None => Err(ArcadeError::new(format!(
                "'{}' is not declared, use var",
                name.written
            ))),
        }
    }

    fn block<'s>(&'s mut self, statements: &'s [Statement]) -> Evaluation<'s, Flow> {
        Box::pin(async move {
            for statement in statements {
                match self.statement(statement).await? {
                    Flow::Normal => {}
                    other => return Ok(other),
                }
            }
            Ok(Flow::Normal)
        })
    }

    fn statement<'s>(&'s mut self, statement: &'s Statement) -> Evaluation<'s, Flow> {
        Box::pin(async move {
            match statement {
                Statement::Empty => Ok(Flow::Normal),
                Statement::Expression(expression) => {
                    self.last_value = self.expression(expression).await?;
                    Ok(Flow::Normal)
                }
                Statement::Var(declarations) => {
                    for (name, value) in declarations {
                        let value = match value {
                            Some(expression) => self.expression(expression).await?,
                            None => Value::Null,
                        };
                        self.scope().variables.insert(name.folded.clone(), value);
                    }
                    self.last_value = Value::Null;
                    Ok(Flow::Normal)
                }
                Statement::Function(declaration) => {
                    self.scope()
                        .functions
                        .insert(declaration.name.folded.clone(), declaration.clone());
                    Ok(Flow::Normal)
                }
                Statement::Block(statements) => self.block(statements).await,
                Statement::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    let value = self.expression(condition).await?;
                    if require_boolean(value, "an if condition")? {
                        self.statement(then).await
                    } else if let Some(otherwise) = otherwise {
                        self.statement(otherwise).await
                    } else {
                        Ok(Flow::Normal)
                    }
                }
                Statement::While { condition, body } => loop {
                    self.count_loop_step()?;
                    let value = self.expression(condition).await?;
                    if !require_boolean(value, "a while condition")? {
                        return Ok(Flow::Normal);
                    }
                    match self.statement(body).await? {
                        Flow::Break => return Ok(Flow::Normal),
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                        Flow::Normal | Flow::Continue => {}
                    }
                },
                Statement::For {
                    init,
                    condition,
                    step,
                    body,
                } => {
                    if let Some(init) = init {
                        self.statement(init).await?;
                    }
                    loop {
                        self.count_loop_step()?;
                        if let Some(condition) = condition {
                            let value = self.expression(condition).await?;
                            if !require_boolean(value, "a for condition")? {
                                return Ok(Flow::Normal);
                            }
                        }
                        match self.statement(body).await? {
                            Flow::Break => return Ok(Flow::Normal),
                            Flow::Return(value) => return Ok(Flow::Return(value)),
                            Flow::Normal | Flow::Continue => {}
                        }
                        if let Some(step) = step {
                            self.expression(step).await?;
                        }
                    }
                }
                Statement::ForIn {
                    variable,
                    declared,
                    iterable,
                    body,
                } => {
                    let iterable = self.expression(iterable).await?;
                    let keys = match &iterable {
                        Value::FeatureSet(set) => {
                            functions::feature_set::rows(set, self.host).await?
                        }
                        other => loop_keys(other)?,
                    };
                    self.iterate(variable, *declared, keys, body).await
                }
                Statement::ForOf {
                    variable,
                    declared,
                    iterable,
                    body,
                } => {
                    let iterable = self.expression(iterable).await?;
                    let values = match &iterable {
                        Value::FeatureSet(set) => {
                            functions::feature_set::rows(set, self.host).await?
                        }
                        other => loop_values(other)?,
                    };
                    self.iterate(variable, *declared, values, body).await
                }
                Statement::Break => Ok(Flow::Break),
                Statement::Continue => Ok(Flow::Continue),
                Statement::Return(value) => {
                    let value = match value {
                        Some(expression) => self.expression(expression).await?,
                        None => Value::Null,
                    };
                    Ok(Flow::Return(value))
                }
            }
        })
    }

    async fn iterate(
        &mut self,
        variable: &Name,
        declared: bool,
        items: Vec<Value>,
        body: &Statement,
    ) -> Result<Flow, ArcadeError> {
        if declared {
            self.scope()
                .variables
                .insert(variable.folded.clone(), Value::Null);
        }
        for item in items {
            self.count_loop_step()?;
            self.assign_variable(variable, item)?;
            match self.statement(body).await? {
                Flow::Break => break,
                Flow::Return(value) => return Ok(Flow::Return(value)),
                Flow::Normal | Flow::Continue => {}
            }
        }
        Ok(Flow::Normal)
    }

    fn expression<'s>(&'s mut self, expression: &'s Expression) -> Evaluation<'s, Value> {
        Box::pin(async move {
            match expression {
                Expression::Null => Ok(Value::Null),
                Expression::Boolean(b) => Ok(Value::Boolean(*b)),
                Expression::Number(n) => Ok(Value::Number(*n)),
                Expression::Text(text) => Ok(Value::Text(text.clone())),
                Expression::Template(parts) => {
                    let mut text = String::new();
                    for part in parts {
                        match part {
                            TemplatePart::Text(chunk) => text.push_str(chunk),
                            TemplatePart::Expression(expression) => {
                                let value = self.expression(expression).await?;
                                text.push_str(&to_text(&value)?);
                            }
                        }
                    }
                    Ok(Value::Text(text))
                }
                Expression::Array(items) => {
                    let mut values = Vec::with_capacity(items.len());
                    for item in items {
                        values.push(self.expression(item).await?);
                    }
                    Ok(Value::array(values))
                }
                Expression::Dictionary(entries) => {
                    let mut values = Vec::with_capacity(entries.len());
                    for (key, item) in entries {
                        values.push((key.clone(), self.expression(item).await?));
                    }
                    Ok(Value::dictionary(values))
                }
                Expression::Identifier(name, position) => self.lookup(name).ok_or_else(|| {
                    ArcadeError::new(format!("'{}' is not declared", name.written)).at(*position)
                }),
                Expression::Member {
                    object,
                    property,
                    safe,
                    position,
                } => {
                    let object = self.expression(object).await?;
                    let key = self.property_key(property).await?;
                    read_member(&object, &key, *safe).map_err(|e| e.at(*position))
                }
                Expression::Call {
                    callee,
                    arguments,
                    position,
                } if self.user_function(&callee.folded).is_none()
                    && LAZY_FUNCTIONS.contains(&callee.folded.as_str()) =>
                {
                    self.lazy_call(&callee.folded, arguments)
                        .await
                        .map_err(|e| e.at(*position))
                }
                Expression::Call {
                    callee,
                    arguments,
                    position,
                } => {
                    let mut values = Vec::with_capacity(arguments.len());
                    for argument in arguments {
                        values.push(self.expression(argument).await?);
                    }
                    self.call(callee, values).await.map_err(|e| e.at(*position))
                }
                Expression::Unary { operator, operand } => {
                    let value = self.expression(operand).await?;
                    unary(*operator, value)
                }
                Expression::Binary {
                    operator,
                    left,
                    right,
                } => {
                    let left = self.expression(left).await?;
                    let right = self.expression(right).await?;
                    binary(*operator, &left, &right)
                }
                Expression::Logical {
                    operator,
                    left,
                    right,
                } => {
                    let left = self.expression(left).await?;
                    let left = require_boolean(left, "a && or || operand")?;
                    match (operator, left) {
                        (LogicalOperator::And, false) => Ok(Value::Boolean(false)),
                        (LogicalOperator::Or, true) => Ok(Value::Boolean(true)),
                        _ => {
                            let right = self.expression(right).await?;
                            Ok(Value::Boolean(require_boolean(
                                right,
                                "a && or || operand",
                            )?))
                        }
                    }
                }
                Expression::Assign {
                    target,
                    operator,
                    value,
                } => {
                    let value = self.expression(value).await?;
                    let value = match operator {
                        Some(operator) => {
                            let current = self.expression(target).await?;
                            binary(*operator, &current, &value)?
                        }
                        None => value,
                    };
                    self.store(target, value.clone()).await?;
                    Ok(value)
                }
                Expression::Increment { target, by, prefix } => {
                    let current = to_number(&self.expression(target).await?);
                    let next = Value::Number(current + by);
                    self.store(target, next.clone()).await?;
                    Ok(if *prefix {
                        next
                    } else {
                        Value::Number(current)
                    })
                }
            }
        })
    }

    async fn property_key(&mut self, property: &Property) -> Result<Value, ArcadeError> {
        match property {
            Property::Name(name) => Ok(Value::Text(name.clone())),
            Property::Computed(expression) => self.expression(expression).await,
        }
    }

    async fn store(&mut self, target: &Expression, value: Value) -> Result<(), ArcadeError> {
        match target {
            Expression::Identifier(name, position) => self
                .assign_variable(name, value)
                .map_err(|e| e.at(*position)),
            Expression::Member {
                object,
                property,
                position,
                ..
            } => {
                let object = self.expression(object).await?;
                let key = self.property_key(property).await?;
                write_member(&object, &key, value).map_err(|e| e.at(*position))
            }
            _ => Err(ArcadeError::new(
                "only a variable or a member can be assigned",
            )),
        }
    }

    async fn lazy_call(
        &mut self,
        name: &str,
        arguments: &[Expression],
    ) -> Result<Value, ArcadeError> {
        match (name, arguments) {
            ("iif", [condition, when_true, when_false]) => {
                let condition = self.expression(condition).await?;
                match require_boolean(condition, "IIf's condition")? {
                    true => self.expression(when_true).await,
                    false => self.expression(when_false).await,
                }
            }
            ("when", [pairs @ .., default]) if !pairs.is_empty() && pairs.len() % 2 == 0 => {
                for pair in pairs.chunks(2) {
                    let condition = self.expression(&pair[0]).await?;
                    if require_boolean(condition, "a When condition")? {
                        return self.expression(&pair[1]).await;
                    }
                }
                self.expression(default).await
            }
            ("decode", [expression, pairs @ .., default]) if pairs.len() % 2 == 0 => {
                let value = self.expression(expression).await?;
                for pair in pairs.chunks(2) {
                    let candidate = self.expression(&pair[0]).await?;
                    if strictly_equal(&candidate, &value) {
                        return self.expression(&pair[1]).await;
                    }
                }
                self.expression(default).await
            }
            ("iif", _) => Err(ArcadeError::new(
                "IIf takes a Boolean condition and two values",
            )),
            ("when", _) => Err(ArcadeError::new(
                "When takes pairs of a Boolean condition and a result, then a default",
            )),
            _ => Err(ArcadeError::new(
                "Decode takes an expression, pairs of a match and a result, and a default",
            )),
        }
    }

    async fn call(&mut self, callee: &Name, arguments: Vec<Value>) -> Result<Value, ArcadeError> {
        if let Some(function) = self.user_function(&callee.folded) {
            return self.call_user(&function, arguments).await;
        }
        match callee.folded.as_str() {
            "filter" if matches!(arguments.first(), Some(Value::FeatureSet(_))) => {
                let variables = match arguments.get(1) {
                    Some(Value::Text(clause)) => functions::feature_set::variable_names(clause)
                        .into_iter()
                        .filter_map(|name| {
                            self.lookup(&Name::new(&name)).map(|value| (name, value))
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                functions::feature_set::filter(&arguments, variables)
            }
            name if functions::feature_set::handles(name, &arguments) => {
                functions::feature_set::call(name, &arguments, &self.context, self.host).await
            }
            "map" | "filter" | "reduce" | "any" | "all" | "none" | "sort" => {
                self.higher_order(&callee.folded, arguments).await
            }
            name if functions::geometry::handles(name, &arguments) => {
                functions::geometry::call(name, &arguments, self.host).await
            }
            name => functions::call(name, &arguments, &self.context).unwrap_or_else(|| {
                Err(ArcadeError::new(format!(
                    "'{}' is not a function",
                    callee.written
                )))
            }),
        }
    }

    async fn call_user(
        &mut self,
        function: &Arc<FunctionDeclaration>,
        arguments: Vec<Value>,
    ) -> Result<Value, ArcadeError> {
        if arguments.len() != function.parameters.len() {
            return Err(ArcadeError::new(format!(
                "{} takes {} arguments, not {}",
                function.name.written,
                function.parameters.len(),
                arguments.len()
            )));
        }
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(ArcadeError::new(format!(
                "calls nest deeper than {MAX_CALL_DEPTH}"
            )));
        }
        let mut frame = Scope::default();
        for (parameter, argument) in function.parameters.iter().zip(arguments) {
            frame.variables.insert(parameter.folded.clone(), argument);
        }
        self.frames.push(frame);
        let outer_last = std::mem::replace(&mut self.last_value, Value::Null);
        let flow = self.block(&function.body).await;
        self.frames.pop();
        let last = std::mem::replace(&mut self.last_value, outer_last);
        match flow? {
            Flow::Return(value) => Ok(value),
            Flow::Normal => Ok(last),
            Flow::Break | Flow::Continue => Err(ArcadeError::new(
                "break and continue are only allowed inside a loop",
            )),
        }
    }

    async fn call_value(
        &mut self,
        function: &Value,
        arguments: Vec<Value>,
    ) -> Result<Value, ArcadeError> {
        match function {
            Value::Function(declaration) => self.call_user(declaration, arguments).await,
            Value::Builtin(name) => Box::pin(self.call(&Name::new(name), arguments)).await,
            other => Err(ArcadeError::new(format!(
                "a {} is not a function",
                other.type_name()
            ))),
        }
    }

    async fn higher_order(
        &mut self,
        name: &str,
        arguments: Vec<Value>,
    ) -> Result<Value, ArcadeError> {
        let items = match arguments.first() {
            Some(Value::Array(items)) => lock(items).clone(),
            Some(other) => {
                return Err(ArcadeError::new(format!(
                    "{name} takes an Array, not a {}",
                    other.type_name()
                )));
            }
            None => return Err(ArcadeError::new(format!("{name} takes an Array"))),
        };
        if name == "sort" {
            return self.sort(items, arguments.get(1)).await;
        }
        let function = arguments
            .get(1)
            .cloned()
            .ok_or_else(|| ArcadeError::new(format!("{name} takes a function")))?;
        match name {
            "map" => {
                let mut mapped = Vec::with_capacity(items.len());
                for item in items {
                    self.count_loop_step()?;
                    mapped.push(self.call_value(&function, vec![item]).await?);
                }
                Ok(Value::array(mapped))
            }
            "filter" => {
                let mut kept = Vec::new();
                for item in items {
                    self.count_loop_step()?;
                    let keep = self.call_value(&function, vec![item.clone()]).await?;
                    if matches!(keep, Value::Boolean(true)) {
                        kept.push(item);
                    }
                }
                Ok(Value::array(kept))
            }
            "reduce" => {
                let mut items = items.into_iter();
                let mut accumulated = match arguments.get(2) {
                    Some(initial) => initial.clone(),
                    None => items.next().ok_or_else(|| {
                        ArcadeError::new("Reduce of an empty Array needs an initial value")
                    })?,
                };
                for item in items {
                    self.count_loop_step()?;
                    accumulated = self.call_value(&function, vec![accumulated, item]).await?;
                }
                Ok(accumulated)
            }
            _ => {
                let wanted = match name {
                    "any" => Some(true),
                    "all" => Some(false),
                    _ => None,
                };
                for item in items {
                    self.count_loop_step()?;
                    let result = self.call_value(&function, vec![item]).await?;
                    let result = matches!(result, Value::Boolean(true));
                    match (wanted, result) {
                        (Some(true), true) => return Ok(Value::Boolean(true)),
                        (Some(false), false) | (None, true) => return Ok(Value::Boolean(false)),
                        _ => {}
                    }
                }
                Ok(Value::Boolean(wanted != Some(true)))
            }
        }
    }

    async fn sort(
        &mut self,
        items: Vec<Value>,
        function: Option<&Value>,
    ) -> Result<Value, ArcadeError> {
        let Some(function) = function.cloned() else {
            let mut sorted = items;
            sorted.sort_by(default_order);
            return Ok(Value::array(sorted));
        };
        // merge sort, since the comparison is an async call
        let mut runs: Vec<Vec<Value>> = items.into_iter().map(|item| vec![item]).collect();
        while runs.len() > 1 {
            let mut merged = Vec::with_capacity(runs.len().div_ceil(2));
            let mut pending = runs.into_iter();
            while let Some(left) = pending.next() {
                let Some(right) = pending.next() else {
                    merged.push(left);
                    break;
                };
                let mut run = Vec::with_capacity(left.len() + right.len());
                let mut left = left.into_iter().peekable();
                let mut right = right.into_iter().peekable();
                while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
                    self.count_loop_step()?;
                    let order = self
                        .call_value(&function, vec![a.clone(), b.clone()])
                        .await?;
                    if to_number(&order) > 0.0 {
                        run.extend(right.next());
                    } else {
                        run.extend(left.next());
                    }
                }
                run.extend(left);
                run.extend(right);
                merged.push(run);
            }
            runs = merged;
        }
        Ok(Value::array(runs.pop().unwrap_or_default()))
    }
}

// arcade sorts numbers and dates by value, nulls last, and anything else by its text
fn default_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Greater,
        (_, Value::Null) => Ordering::Less,
        (Value::Number(_), Value::Number(_))
        | (Value::Date(_), Value::Date(_))
        | (Value::DateOnly(_), Value::DateOnly(_))
        | (Value::Time(_), Value::Time(_)) => compare(a, b).unwrap_or(Ordering::Equal),
        _ => {
            let text = |value: &Value| to_text(value).unwrap_or_default();
            text(a).encode_utf16().cmp(text(b).encode_utf16())
        }
    }
}

fn loop_keys(iterable: &Value) -> Result<Vec<Value>, ArcadeError> {
    Ok(match iterable {
        Value::Array(items) => (0..lock(items).len())
            .map(|i| Value::Number(i as f64))
            .collect(),
        Value::Text(text) => (0..text.chars().count())
            .map(|i| Value::Number(i as f64))
            .collect(),
        Value::Dictionary(dictionary) => lock(dictionary)
            .entries()
            .iter()
            .map(|(k, _)| Value::Text(k.clone()))
            .collect(),
        Value::Feature(feature) => feature
            .attributes
            .iter()
            .map(|(k, _)| Value::Text(k.clone()))
            .collect(),
        other => {
            return Err(ArcadeError::new(format!(
                "for ... in cannot loop over a {}",
                other.type_name()
            )));
        }
    })
}

fn loop_values(iterable: &Value) -> Result<Vec<Value>, ArcadeError> {
    Ok(match iterable {
        Value::Array(items) => lock(items).clone(),
        Value::Text(text) => text.chars().map(|c| Value::Text(c.to_string())).collect(),
        Value::Dictionary(dictionary) => lock(dictionary)
            .entries()
            .iter()
            .map(|(_, v)| v.clone())
            .collect(),
        other => {
            return Err(ArcadeError::new(format!(
                "for ... of cannot loop over a {}",
                other.type_name()
            )));
        }
    })
}

fn read_member(object: &Value, key: &Value, safe: bool) -> Result<Value, ArcadeError> {
    let missing = |what: String| {
        if safe {
            Ok(Value::Null)
        } else {
            Err(ArcadeError::new(what))
        }
    };
    match (object, key) {
        (Value::Null, _) => missing(format!("cannot read {} of null", to_text(key)?)),
        (Value::Dictionary(dictionary), Value::Text(name)) => match lock(dictionary).get(name) {
            Some(value) => Ok(value.clone()),
            None => missing(format!("the dictionary has no key '{name}'")),
        },
        (Value::Feature(feature), Value::Text(name)) => match feature.attribute(name)? {
            Some(value) => Ok(value),
            None => missing(format!("the feature has no attribute '{name}'")),
        },
        (Value::Array(items), Value::Number(index)) => {
            let items = lock(items);
            match array_index(*index, items.len()) {
                Some(i) => Ok(items[i].clone()),
                None => missing(format!("index {index} is outside the Array")),
            }
        }
        (Value::Text(text), Value::Number(index)) => {
            let chars: Vec<char> = text.chars().collect();
            match array_index(*index, chars.len()) {
                Some(i) => Ok(Value::Text(chars[i].to_string())),
                None => missing(format!("index {index} is outside the text")),
            }
        }
        (Value::Geometry(geometry), Value::Text(name)) => {
            match functions::geometry::member(geometry, name)? {
                Some(value) => Ok(value),
                None => missing(format!("a geometry has no member '{name}'")),
            }
        }
        (object, key) => missing(format!(
            "a {} has no member {}",
            object.type_name(),
            to_text(key)?
        )),
    }
}

fn write_member(object: &Value, key: &Value, value: Value) -> Result<(), ArcadeError> {
    match (object, key) {
        (Value::Dictionary(dictionary), Value::Text(name)) => {
            lock(dictionary).set(name, value);
            Ok(())
        }
        (Value::Array(items), Value::Number(index)) => {
            let mut items = lock(items);
            if *index == items.len() as f64 {
                items.push(value);
                return Ok(());
            }
            match array_index(*index, items.len()) {
                Some(i) => {
                    items[i] = value;
                    Ok(())
                }
                None => Err(ArcadeError::new(format!(
                    "index {index} is outside the Array"
                ))),
            }
        }
        (object, key) => Err(ArcadeError::new(format!(
            "a {} member {} cannot be assigned",
            object.type_name(),
            to_text(key)?
        ))),
    }
}

fn unary(operator: UnaryOperator, value: Value) -> Result<Value, ArcadeError> {
    Ok(match operator {
        UnaryOperator::Not => Value::Boolean(!require_boolean(value, "a ! operand")?),
        UnaryOperator::Negate => Value::Number(-to_number(&value)),
        UnaryOperator::Plus => Value::Number(to_number(&value)),
        UnaryOperator::BitwiseNot => Value::Number(f64::from(!to_int32(&value))),
    })
}

fn to_int32(value: &Value) -> i32 {
    let n = to_number(value);
    if !n.is_finite() {
        return 0;
    }
    (n.trunc().rem_euclid(4_294_967_296.0) as u32) as i32
}

fn binary(operator: BinaryOperator, left: &Value, right: &Value) -> Result<Value, ArcadeError> {
    use BinaryOperator::*;
    let numbers = || (to_number(left), to_number(right));
    Ok(match operator {
        Add => match (left, right) {
            (Value::Text(_), _) | (_, Value::Text(_)) => {
                Value::Text(to_text(left)? + &to_text(right)?)
            }
            _ => {
                let (a, b) = numbers();
                Value::Number(a + b)
            }
        },
        Subtract => {
            let (a, b) = numbers();
            Value::Number(a - b)
        }
        Multiply => {
            let (a, b) = numbers();
            Value::Number(a * b)
        }
        Divide => {
            let (a, b) = numbers();
            Value::Number(a / b)
        }
        Remainder => {
            let (a, b) = numbers();
            Value::Number(a % b)
        }
        Equal => Value::Boolean(strictly_equal(left, right)),
        NotEqual => Value::Boolean(!strictly_equal(left, right)),
        Less | LessOrEqual | Greater | GreaterOrEqual => {
            let order = compare(left, right);
            Value::Boolean(match (operator, order) {
                (_, None) => false,
                (Less, Some(o)) => o.is_lt(),
                (LessOrEqual, Some(o)) => o.is_le(),
                (Greater, Some(o)) => o.is_gt(),
                (_, Some(o)) => o.is_ge(),
            })
        }
        BitwiseAnd => Value::Number(f64::from(to_int32(left) & to_int32(right))),
        BitwiseOr => Value::Number(f64::from(to_int32(left) | to_int32(right))),
        BitwiseXor => Value::Number(f64::from(to_int32(left) ^ to_int32(right))),
        ShiftLeft => Value::Number(f64::from(
            to_int32(left).wrapping_shl(to_int32(right) as u32 & 31),
        )),
        ShiftRight => Value::Number(f64::from(
            to_int32(left).wrapping_shr(to_int32(right) as u32 & 31),
        )),
        ShiftRightUnsigned => Value::Number(f64::from(
            (to_int32(left) as u32).wrapping_shr(to_int32(right) as u32 & 31),
        )),
    })
}
