// This Source Code Form is subject to the terms of the GNU Affero General Public
// License, v. 3.0. If a copy of the AGPL was not distributed with this
// file, You can obtain one at https://gnu.org/licenses/agpl-3.0.html.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use time::OffsetDateTime;

use crate::functions::{self, Context};
use crate::host::Host;
use crate::memory::{Allowance, LimitedText, Memory, TEXT_BYTES};
use crate::syntax::{
    Access, BinaryOperator, Expression, FunctionDeclaration, LogicalOperator, Name, Property,
    Statement, TemplatePart, UnaryOperator,
};
use crate::value::{
    ArrayRef, Value, compare, keys_match, lock, strictly_equal, to_number, to_text,
};
use crate::{ArcadeError, Program, with_enough_stack};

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
}

pub async fn evaluate<H: Host>(
    program: &Program,
    globals: &Globals,
    host: &mut H,
) -> Result<Value, ArcadeError> {
    let mut memory = Memory::default();
    let mut variables = Vec::with_capacity(globals.variables.len());
    for (name, value) in &globals.variables {
        variables.push((name.as_str(), memory.keep(value.detached()?)?));
    }
    let mut interpreter = Interpreter {
        host,
        globals: variables,
        global_scope: Scope::default(),
        frames: Vec::new(),
        last_value: Value::Null,
        loop_steps: 0,
        depth: 0,
        context: Context {
            now: globals.now,
            memory,
        },
    };
    match interpreter.block(&program.statements).await? {
        // `Memory` empties every Array and Dictionary the script made when it is dropped
        Flow::Return(value) => value.detached(),
        Flow::Normal => interpreter.last_value.detached(),
        Flow::Break | Flow::Continue => Err(ArcadeError::new(
            "break and continue are only allowed inside a loop",
        )),
    }
}

struct Evaluation<'a, T>(Pin<Box<dyn Future<Output = Result<T, ArcadeError>> + Send + 'a>>);

impl<'a, T> Evaluation<'a, T> {
    fn new(future: impl Future<Output = Result<T, ArcadeError>> + Send + 'a) -> Evaluation<'a, T> {
        Evaluation(Box::pin(future))
    }
}

impl<T> Future for Evaluation<'_, T> {
    type Output = Result<T, ArcadeError>;

    fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<Self::Output> {
        with_enough_stack(|| self.0.as_mut().poll(context))
    }
}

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
const MAX_DEPTH: usize = 1000;

struct Interpreter<'a, H: Host> {
    host: &'a mut H,
    globals: Vec<(&'a str, Value)>,
    global_scope: Scope,
    frames: Vec<Scope>,
    last_value: Value,
    loop_steps: u64,
    depth: usize,
    // dropped last, since freeing the other fields' values nests once `Memory` is gone
    context: Context,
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

    fn enter(&mut self) -> Result<(), ArcadeError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ArcadeError::new(format!(
                "calls and expressions nest deeper than {MAX_DEPTH} levels"
            )));
        }
        Ok(())
    }

    fn lookup(&self, name: &Name) -> Option<Value> {
        if name.folded.starts_with('$') {
            return self
                .globals
                .iter()
                .find(|(global, _)| keys_match(global, &name.folded))
                .map(|(_, value)| value.clone());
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
            "nan" => Some(Value::Number(f64::NAN)),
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
        Evaluation::new(async move {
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
        Evaluation::new(async move {
            self.enter()?;
            let flow = match statement {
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
                    branches,
                    otherwise,
                } => {
                    let mut taken = otherwise.as_deref();
                    for (condition, then) in branches {
                        let value = self.expression(condition).await?;
                        if require_boolean(value, "an if condition")? {
                            taken = Some(then);
                            break;
                        }
                    }
                    match taken {
                        Some(statement) => self.statement(statement).await,
                        None => Ok(Flow::Normal),
                    }
                }
                Statement::While { condition, body } => loop {
                    self.count_loop_step()?;
                    let value = self.expression(condition).await?;
                    if !require_boolean(value, "a while condition")? {
                        break Ok(Flow::Normal);
                    }
                    match self.statement(body).await? {
                        Flow::Break => break Ok(Flow::Normal),
                        Flow::Return(value) => break Ok(Flow::Return(value)),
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
                                break Ok(Flow::Normal);
                            }
                        }
                        match self.statement(body).await? {
                            Flow::Break => break Ok(Flow::Normal),
                            Flow::Return(value) => break Ok(Flow::Return(value)),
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
                        other => loop_keys(other, &mut self.context.memory)?,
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
                        other => loop_values(other, &mut self.context.memory)?,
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
            };
            self.depth -= 1;
            flow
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
        let items = self.context.memory.keep_array(items)?;
        let count = lock(&items).len();
        for index in 0..count {
            self.count_loop_step()?;
            let item = lock(&items)[index].clone();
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
        Evaluation::new(async move {
            self.enter()?;
            let value: Result<Value, ArcadeError> = match expression {
                Expression::Null => Ok(Value::Null),
                Expression::Boolean(b) => Ok(Value::Boolean(*b)),
                Expression::Number(n) => Ok(Value::Number(*n)),
                Expression::Text(text) => Ok(Value::Text(text.clone())),
                Expression::Template(parts) => {
                    let mut text = LimitedText::default();
                    for part in parts {
                        match part {
                            TemplatePart::Text(chunk) => text.push(chunk)?,
                            TemplatePart::Expression(expression) => {
                                let value = self.expression(expression).await?;
                                text.push(&to_text(&value)?)?;
                            }
                        }
                    }
                    Ok(Value::text(text.into_text()))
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
                Expression::Member { object, path } => self.member(object, path).await,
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
                Expression::Binary { first, rest } => {
                    let mut value = self.expression(first).await?;
                    for (operator, operand) in rest {
                        let operand = self.expression(operand).await?;
                        let result = binary(*operator, &value, &operand)?;
                        value = self.context.memory.keep(result)?;
                    }
                    Ok(value)
                }
                Expression::Logical { operator, operands } => {
                    let deciding = *operator == LogicalOperator::Or;
                    let mut result = !deciding;
                    for operand in operands {
                        let value = self.expression(operand).await?;
                        result = require_boolean(value, "a && or || operand")?;
                        if result == deciding {
                            break;
                        }
                    }
                    Ok(Value::Boolean(result))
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
                            let result = binary(*operator, &current, &value)?;
                            self.context.memory.keep(result)?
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
            };
            self.depth -= 1;
            self.context.memory.keep(value?)
        })
    }

    async fn member(&mut self, object: &Expression, path: &[Access]) -> Result<Value, ArcadeError> {
        let mut value = self.expression(object).await?;
        for access in path {
            let key = self.property_key(&access.property).await?;
            value = read_member(&value, &key, access.safe, &mut self.context.memory)
                .map_err(|e| e.at(access.position))?;
        }
        Ok(value)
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
            Expression::Member { object, path } => {
                let Some((last, path)) = path.split_last() else {
                    return Err(not_assignable());
                };
                let object = self.member(object, path).await?;
                let key = self.property_key(&last.property).await?;
                write_member(&object, &key, value, &mut self.context.memory)
                    .map_err(|e| e.at(last.position))
            }
            _ => Err(not_assignable()),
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
                functions::feature_set::call(name, &arguments, &mut self.context, self.host).await
            }
            "map" | "filter" | "reduce" | "any" | "all" | "none" | "sort" => {
                self.higher_order(&callee.folded, arguments).await
            }
            name if functions::geometry::handles(name, &arguments) => {
                functions::geometry::call(name, &arguments, &mut self.context, self.host).await
            }
            name => functions::call(name, &arguments, &mut self.context).unwrap_or_else(|| {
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
            Value::Builtin(name) => {
                let result = Box::pin(self.call(&Name::new(name), arguments)).await?;
                self.context.memory.keep(result)
            }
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
            Some(Value::Array(items)) => {
                let items = lock(items).clone();
                self.context.memory.keep_array(items)?
            }
            Some(other) => {
                return Err(ArcadeError::new(format!(
                    "{name} takes an Array, not a {}",
                    other.type_name()
                )));
            }
            None => return Err(ArcadeError::new(format!("{name} takes an Array"))),
        };
        if name == "sort" {
            return self.sort(&items, arguments.get(1)).await;
        }
        let function = arguments
            .get(1)
            .cloned()
            .ok_or_else(|| ArcadeError::new(format!("{name} takes a function")))?;
        let count = lock(&items).len();
        let item_at = |index: usize| lock(&items)[index].clone();
        match name {
            "map" => {
                let mut mapped = Vec::with_capacity(count);
                for item in (0..count).map(item_at) {
                    self.count_loop_step()?;
                    mapped.push(self.call_value(&function, vec![item]).await?);
                }
                Ok(Value::array(mapped))
            }
            "filter" => {
                let mut kept = Vec::new();
                for item in (0..count).map(item_at) {
                    self.count_loop_step()?;
                    let keep = self.call_value(&function, vec![item.clone()]).await?;
                    if matches!(keep, Value::Boolean(true)) {
                        kept.push(item);
                    }
                }
                Ok(Value::array(kept))
            }
            "reduce" => {
                let mut items = (0..count).map(item_at);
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
                for item in (0..count).map(item_at) {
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
        items: &ArrayRef,
        function: Option<&Value>,
    ) -> Result<Value, ArcadeError> {
        let mut sorted = lock(items).clone();
        let Some(function) = function.cloned() else {
            return default_sorted(sorted).map(Value::array);
        };
        // merge sort, since the comparison is an async call
        let mut width = 1;
        while width < sorted.len() {
            let mut merged = Vec::with_capacity(sorted.len());
            for pair in sorted.chunks(2 * width) {
                let (left, right) = pair.split_at(width.min(pair.len()));
                let mut left = left.iter().peekable();
                let mut right = right.iter().peekable();
                while let (Some(a), Some(b)) = (left.peek(), right.peek()) {
                    self.count_loop_step()?;
                    let compared = vec![Value::clone(a), Value::clone(b)];
                    let order = self.call_value(&function, compared).await?;
                    let next = match to_number(&order) > 0.0 {
                        true => right.next(),
                        false => left.next(),
                    };
                    merged.extend(next.cloned());
                }
                merged.extend(left.cloned());
                merged.extend(right.cloned());
            }
            sorted = merged;
            width *= 2;
        }
        Ok(Value::array(sorted))
    }
}

fn default_sorted(items: Vec<Value>) -> Result<Vec<Value>, ArcadeError> {
    // esri leaves an Array with a Dictionary or another container in its order
    if items.iter().any(|item| {
        matches!(
            item,
            Value::Array(_)
                | Value::Dictionary(_)
                | Value::Feature(_)
                | Value::Geometry(_)
                | Value::FeatureSet(_)
                | Value::Datastore
        )
    }) {
        return Ok(items);
    }
    let (nulls, mut sorted): (Vec<Value>, Vec<Value>) = items.into_iter().partition(Value::is_null);
    let one_type = sorted
        .windows(2)
        .all(|pair| pair[0].type_name() == pair[1].type_name());
    match sorted.first() {
        Some(Value::Number(_)) if one_type => sorted.sort_by(|a, b| {
            let (a, b) = (to_number(a), to_number(b));
            a.partial_cmp(&b)
                .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
        }),
        Some(Value::Date(_) | Value::DateOnly(_) | Value::Time(_)) if one_type => {
            sorted.sort_by(|a, b| compare(a, b).unwrap_or(Ordering::Equal))
        }
        _ => {
            let mut allowance = Allowance::default();
            let mut keyed = Vec::with_capacity(sorted.len());
            for item in sorted {
                let text = to_text(&item)?;
                allowance.spend(text.len())?;
                keyed.push((text, item));
            }
            keyed.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            sorted = keyed.into_iter().map(|(_, item)| item).collect();
        }
    }
    sorted.extend(nulls);
    Ok(sorted)
}

fn index_values(count: usize, memory: &mut Memory) -> Result<Vec<Value>, ArcadeError> {
    memory.charge_items(count)?;
    Ok((0..count)
        .map(|index| Value::Number(index as f64))
        .collect())
}

fn loop_keys(iterable: &Value, memory: &mut Memory) -> Result<Vec<Value>, ArcadeError> {
    Ok(match iterable {
        Value::Array(items) => index_values(lock(items).len(), memory)?,
        Value::Text(text) => index_values(text.chars().count(), memory)?,
        Value::Dictionary(dictionary) => lock(dictionary)
            .entries()
            .iter()
            .map(|(k, _)| Value::text(k.as_str()))
            .collect(),
        Value::Feature(feature) => feature
            .attributes
            .iter()
            .map(|(k, _)| Value::text(k.as_str()))
            .collect(),
        other => {
            return Err(ArcadeError::new(format!(
                "for ... in cannot loop over a {}",
                other.type_name()
            )));
        }
    })
}

fn loop_values(iterable: &Value, memory: &mut Memory) -> Result<Vec<Value>, ArcadeError> {
    Ok(match iterable {
        Value::Array(items) => lock(items).clone(),
        Value::Text(text) => {
            memory.charge(text.chars().count().saturating_mul(TEXT_BYTES))?;
            text.chars().map(|c| Value::text(c.to_string())).collect()
        }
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

fn read_member(
    object: &Value,
    key: &Value,
    safe: bool,
    memory: &mut Memory,
) -> Result<Value, ArcadeError> {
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
                Some(i) => Ok(Value::text(chars[i].to_string())),
                None => missing(format!("index {index} is outside the text")),
            }
        }
        (Value::Geometry(geometry), Value::Text(name)) => {
            match functions::geometry::member(geometry, name, memory)? {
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

fn not_assignable() -> ArcadeError {
    ArcadeError::new("only a variable or a member can be assigned")
}

fn write_member(
    object: &Value,
    key: &Value,
    value: Value,
    memory: &mut Memory,
) -> Result<(), ArcadeError> {
    match (object, key) {
        (Value::Dictionary(dictionary), Value::Text(name)) => {
            memory.charge_entry(name)?;
            lock(dictionary).set(name, value);
            Ok(())
        }
        (Value::Array(items), Value::Number(index)) => {
            memory.charge_items(1)?;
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
                Value::text(to_text(left)? + &to_text(right)?)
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
