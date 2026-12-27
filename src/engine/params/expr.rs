use super::jmespath;
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use crate::engine::Context;

const MAX_EXPR_LEN: usize = 10_000;
const MAX_DEPTH: u32 = 32;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARGS: usize = 8;
const MAX_SPLIT: usize = 10_000;
const MAX_ITER: usize = 10_000;
const MAX_LAMBDA_PARAMS: usize = 2;

pub(super) struct Expr {
    root: Node,
}

#[derive(Debug)]
enum Node {
    Lit(Value),
    Var(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
    Unary {
        op: char,
        expr: Box<Node>,
    },
    Binary {
        op: String,
        left: Box<Node>,
        right: Box<Node>,
    },
    Ternary {
        cond: Box<Node>,
        then: Box<Node>,
        otherwise: Box<Node>,
    },
    Field {
        base: Box<Node>,
        name: String,
        optional: bool,
    },
    Index {
        base: Box<Node>,
        index: Box<Node>,
        optional: bool,
    },
    Call {
        callee: Box<Node>,
        args: Vec<Node>,
        optional: bool,
    },
    Lambda {
        params: Vec<String>,
        body: Box<Node>,
    },
    /// `...expr` inside an array or object literal.
    Spread(Box<Node>),
}

impl Expr {
    pub(super) fn parse(s: &str) -> Result<Self, String> {
        if s.len() > MAX_EXPR_LEN {
            return Err("expression is too long".into());
        }
        if s.bytes()
            .filter(|c| b"+-*/!.?[|&(:".contains(c))
            .take(257)
            .count()
            > 256
        {
            return Err("expression too complex".into());
        }
        let mut parser = Parser::new(s);
        let root = parser.expression()?;
        parser.skip_ws();
        if parser.pos != parser.src.len() {
            return Err("unexpected trailing expression characters".into());
        }
        check_depth(&root, 0)?;
        check_static_env(&root)?;
        Ok(Self { root })
    }

    pub(super) fn eval(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        index: usize,
    ) -> Result<Value, String> {
        self.eval_with(ctx, input, index, &[])
    }

    /// Same as [`Expr::eval`] but a missing value binds as `null` instead of
    /// failing. SQL parameters use this: n8n hands `undefined` to the driver,
    /// which sends NULL, and `alwaysOutputData` placeholders are ordinary `{}`
    /// items whose fields are legitimately absent.
    pub(super) fn eval_lenient(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        index: usize,
    ) -> Result<Value, String> {
        let mut evaluator = Evaluator::new(ctx, input, index);
        let value = match evaluator.eval(&self.root)? {
            Val::Undef(_) => Value::Null,
            value => value.into_json()?,
        };
        let encoded = serde_json::to_string(&value).map_err(|e| e.to_string())?;
        if encoded.len() > MAX_RESULT_BYTES {
            return Err("expression result is too large".into());
        }
        Ok(value)
    }

    /// Same as [`Expr::eval`] with node-supplied variables layered on top of the
    /// workflow surface. `$response` is the only name in use today.
    pub(super) fn eval_with(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        index: usize,
        extras: &[(&'static str, Value)],
    ) -> Result<Value, String> {
        let mut evaluator = Evaluator::new(ctx, input, index);
        evaluator.extras = extras.to_vec();
        let value = evaluator.eval(&self.root)?.into_json()?;
        let encoded = serde_json::to_string(&value).map_err(|e| e.to_string())?;
        if encoded.len() > MAX_RESULT_BYTES {
            return Err("expression result is too large".into());
        }
        Ok(value)
    }
}

fn children_of(node: &Node) -> Vec<&Node> {
    match node {
        Node::Unary { expr, .. } => vec![expr],
        Node::Binary { left, right, .. } => vec![left, right],
        Node::Ternary {
            cond,
            then,
            otherwise,
        } => vec![cond, then, otherwise],
        Node::Field { base, .. } => vec![base],
        Node::Index { base, index, .. } => vec![base, index],
        Node::Call { callee, args, .. } => {
            let mut v = vec![callee.as_ref()];
            v.extend(args);
            v
        }
        Node::Array(items) => items.iter().collect(),
        Node::Object(items) => items.iter().map(|(_, v)| v).collect(),
        Node::Lambda { body, .. } => vec![body],
        Node::Spread(inner) => vec![inner],
        Node::Lit(_) | Node::Var(_) => Vec::new(),
    }
}

fn check_depth(node: &Node, depth: u32) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("expression is too deeply nested".into());
    }
    for child in children_of(node) {
        check_depth(child, depth + 1)?;
    }
    Ok(())
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: u32,
    bound: Vec<String>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            bound: Vec::new(),
        }
    }

    fn expression(&mut self) -> Result<Node, String> {
        if self.depth >= MAX_DEPTH {
            return Err("expression is too deeply nested".into());
        }
        self.depth += 1;
        let result = self.ternary();
        self.depth -= 1;
        result
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn consume(&mut self, c: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.consume(c) {
            Ok(())
        } else {
            Err(format!("expected '{c}'"))
        }
    }

    fn starts(&self, token: &str) -> bool {
        self.src[self.pos..].starts_with(token)
    }

    fn match_op(&mut self, ops: &[&str]) -> Option<String> {
        self.skip_ws();
        for op in ops {
            if self.starts(op) {
                self.pos += op.len();
                return Some((*op).to_string());
            }
        }
        None
    }

    fn ternary(&mut self) -> Result<Node, String> {
        let cond = self.coalesce()?;
        self.skip_ws();
        if self.peek() == Some('?') && !self.starts("?.") && !self.starts("?[") {
            self.bump();
            let then = self.expression()?;
            self.expect(':')?;
            let otherwise = self.expression()?;
            Ok(Node::Ternary {
                cond: Box::new(cond),
                then: Box::new(then),
                otherwise: Box::new(otherwise),
            })
        } else {
            Ok(cond)
        }
    }

    fn binary(
        &mut self,
        sub: fn(&mut Self) -> Result<Node, String>,
        ops: &[&str],
    ) -> Result<Node, String> {
        let mut left = sub(self)?;
        while let Some(op) = self.match_op(ops) {
            let right = sub(self)?;
            left = Node::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn coalesce(&mut self) -> Result<Node, String> {
        self.binary(Self::logical_or, &["??"])
    }

    fn logical_or(&mut self) -> Result<Node, String> {
        self.binary(Self::logical_and, &["||"])
    }

    fn logical_and(&mut self) -> Result<Node, String> {
        self.binary(Self::equality, &["&&"])
    }

    fn equality(&mut self) -> Result<Node, String> {
        self.binary(Self::comparison, &["===", "!==", "==", "!="])
    }

    fn comparison(&mut self) -> Result<Node, String> {
        self.binary(Self::additive, &["<=", ">=", "<", ">"])
    }

    fn additive(&mut self) -> Result<Node, String> {
        self.binary(Self::multiplicative, &["+", "-"])
    }

    fn multiplicative(&mut self) -> Result<Node, String> {
        self.binary(Self::unary, &["*", "/", "%"])
    }

    fn unary(&mut self) -> Result<Node, String> {
        self.skip_ws();
        let mut prefix = Vec::new();
        while matches!(self.peek(), Some('!') | Some('-') | Some('+')) {
            prefix.push(self.bump().unwrap());
            self.skip_ws();
        }
        let mut node = self.postfix()?;
        for op in prefix.into_iter().rev() {
            node = Node::Unary {
                op,
                expr: Box::new(node),
            };
        }
        Ok(node)
    }

    fn postfix(&mut self) -> Result<Node, String> {
        let mut node = self.primary()?;
        loop {
            self.skip_ws();
            if self.starts("?.[") {
                self.pos += 3;
                let index = self.expression()?;
                self.expect(']')?;
                node = Node::Index {
                    base: Box::new(node),
                    index: Box::new(index),
                    optional: true,
                };
            } else if self.starts("?.(") {
                self.pos += 3;
                let args = self.arguments()?;
                self.expect(')')?;
                check_call(&node, args.len())?;
                node = Node::Call {
                    callee: Box::new(node),
                    args,
                    optional: true,
                };
            } else if self.starts("?.") {
                self.pos += 2;
                let name = self.identifier()?;
                node = Node::Field {
                    base: Box::new(node),
                    name,
                    optional: true,
                };
            } else if self.starts("?[") {
                self.pos += 2;
                let index = self.expression()?;
                self.expect(']')?;
                node = Node::Index {
                    base: Box::new(node),
                    index: Box::new(index),
                    optional: true,
                };
            } else if self.consume('.') {
                let name = self.identifier()?;
                node = Node::Field {
                    base: Box::new(node),
                    name,
                    optional: false,
                };
            } else if self.consume('[') {
                let index = self.expression()?;
                self.expect(']')?;
                node = Node::Index {
                    base: Box::new(node),
                    index: Box::new(index),
                    optional: false,
                };
            } else if self.consume('(') {
                let args = self.arguments()?;
                self.expect(')')?;
                check_call(&node, args.len())?;
                node = Node::Call {
                    callee: Box::new(node),
                    args,
                    optional: false,
                };
            } else {
                break;
            }
        }
        Ok(node)
    }

    fn arguments(&mut self) -> Result<Vec<Node>, String> {
        let mut args = Vec::new();
        self.skip_ws();
        if self.peek() == Some(')') {
            return Ok(args);
        }
        loop {
            if args.len() >= MAX_ARGS {
                return Err("too many function arguments".into());
            }
            args.push(self.expression()?);
            self.skip_ws();
            if self.consume(',') {
                if self.peek() == Some(')') {
                    break;
                }
                continue;
            }
            break;
        }
        Ok(args)
    }

    fn primary(&mut self) -> Result<Node, String> {
        self.skip_ws();
        let Some(c) = self.peek() else {
            return Err("unexpected end of expression".into());
        };

        if c == '(' {
            if let Some(lambda) = self.try_paren_lambda()? {
                return Ok(lambda);
            }
            self.bump();
            let node = self.expression()?;
            self.expect(')')?;
            return Ok(node);
        }

        if c == '[' {
            self.bump();
            let mut items = Vec::new();
            self.skip_ws();
            if self.peek() != Some(']') {
                loop {
                    if items.len() > 256 {
                        return Err("array literal is too large".into());
                    }
                    self.skip_ws();
                    if self.starts("...") {
                        self.pos += 3;
                        items.push(Node::Spread(Box::new(self.expression()?)));
                    } else {
                        items.push(self.expression()?);
                    }
                    self.skip_ws();
                    if self.consume(',') {
                        if self.peek() == Some(']') {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            self.expect(']')?;
            return Ok(Node::Array(items));
        }

        if c == '{' {
            self.bump();
            let mut items = Vec::new();
            self.skip_ws();
            if self.peek() != Some('}') {
                loop {
                    self.skip_ws();
                    if self.starts("...") {
                        self.pos += 3;
                        items.push(("..".to_string(), Node::Spread(Box::new(self.expression()?))));
                    } else {
                        let key = self.object_key()?;
                        self.expect(':')?;
                        let value = self.expression()?;
                        items.push((key, value));
                    }
                    self.skip_ws();
                    if self.consume(',') {
                        if self.peek() == Some('}') {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            self.expect('}')?;
            return Ok(Node::Object(items));
        }

        if c == '\'' || c == '"' {
            return Ok(Node::Lit(Value::String(self.string_literal()?)));
        }

        if c.is_ascii_digit() {
            return self.number_literal();
        }

        if c.is_alphabetic() || c == '_' || c == '$' {
            let name = self.identifier()?;
            self.skip_ws();
            if self.starts("=>") {
                if !plain_identifier(&name) {
                    return Err("lambda parameter must be a plain identifier".into());
                }
                self.pos += 2;
                self.bound.push(name.clone());
                let body = self.expression();
                self.bound.pop();
                return Ok(Node::Lambda {
                    params: vec![name],
                    body: Box::new(body?),
                });
            }
            if self.bound.iter().any(|bound| bound == &name) {
                return Ok(Node::Var(name));
            }
            return match name.as_str() {
                "true" => Ok(Node::Lit(Value::Bool(true))),
                "false" => Ok(Node::Lit(Value::Bool(false))),
                "null" => Ok(Node::Lit(Value::Null)),
                "$json" | "$itemIndex" | "$workflow" | "$execution" | "$runIndex" | "$input"
                | "$node" | "$" | "Number" | "String" | "$now" | "$today" | "$env" | "$items"
                | "$if" | "$jmespath" | "$response" => Ok(Node::Var(name)),
                _ => Err(format!("unsupported variable or function '{name}'")),
            };
        }

        Err(format!("unexpected character '{c}'"))
    }

    // `(a, b) => ...` shares a prefix with `(expr)`. Try the lambda form first and
    // restore the cursor when the shape does not match, so `(1 + 2) * 3` still parses.
    fn try_paren_lambda(&mut self) -> Result<Option<Node>, String> {
        let start = self.pos;
        self.bump();
        let mut params = Vec::new();

        loop {
            self.skip_ws();
            match self.peek() {
                Some(c) if c.is_alphabetic() || c == '_' => {}
                Some(')') if params.is_empty() => {
                    self.pos = start;
                    return Ok(None);
                }
                _ => {
                    self.pos = start;
                    return Ok(None);
                }
            }
            params.push(self.identifier()?);
            self.skip_ws();
            if self.consume(',') {
                continue;
            }
            if self.consume(')') {
                break;
            }
            self.pos = start;
            return Ok(None);
        }

        self.skip_ws();
        if !self.starts("=>") {
            self.pos = start;
            return Ok(None);
        }
        if params.len() > MAX_LAMBDA_PARAMS {
            return Err("lambda takes at most two parameters".into());
        }
        self.pos += 2;
        for param in &params {
            self.bound.push(param.clone());
        }
        let body = self.expression();
        self.bound.truncate(self.bound.len() - params.len());
        Ok(Some(Node::Lambda {
            params,
            body: Box::new(body?),
        }))
    }

    fn identifier(&mut self) -> Result<String, String> {
        self.skip_ws();
        let start = self.pos;
        let Some(c) = self.peek() else {
            return Err("expected identifier".into());
        };
        if !(c.is_alphanumeric() || c == '_' || c == '$') {
            return Err("expected identifier".into());
        }
        self.bump();
        while let Some(c) = self.peek() {
            if c.is_alphanumeric() || c == '_' || c == '$' {
                self.bump();
            } else {
                break;
            }
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn number_literal(&mut self) -> Result<Node, String> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }
        if self.peek() == Some('.') {
            let mut lookahead = self.src[self.pos + 1..].chars();
            if lookahead.next().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() {
                        self.bump();
                    } else {
                        break;
                    }
                }
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            self.bump();
            if matches!(self.peek(), Some('+') | Some('-')) {
                self.bump();
            }
            let exponent_start = self.pos;
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.pos == exponent_start {
                return Err("invalid number exponent".into());
            }
        }
        let text = &self.src[start..self.pos];
        let value: Value = serde_json::from_str(text).map_err(|_| "invalid number literal")?;
        Ok(Node::Lit(value))
    }

    /// Object literal key: `"quoted"`, `'quoted'`, or a bare identifier like `id`.
    fn object_key(&mut self) -> Result<String, String> {
        self.skip_ws();
        match self.peek() {
            Some('"') | Some('\'') => self.string_literal(),
            Some(c) if c.is_alphabetic() || c == '_' || c == '$' => self.identifier(),
            _ => Err("object keys must be quoted strings or bare identifiers".into()),
        }
    }

    fn string_literal(&mut self) -> Result<String, String> {
        self.skip_ws();
        let quote = self
            .bump()
            .filter(|c| matches!(c, '"' | '\''))
            .ok_or("expected quoted string")?;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("unterminated string".into()),
                Some(c) if c == quote => break,
                Some('\\') => match self.bump() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\u{0008}'),
                    Some('f') => out.push('\u{000C}'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('\'') => out.push('\''),
                    Some('"') => out.push('"'),
                    Some('u') => {
                        let high = self.hex4()?;
                        let code = if (0xD800..=0xDBFF).contains(&high)
                            && self.src[self.pos..].starts_with("\\u")
                        {
                            self.pos += 2;
                            let low = self.hex4()?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err("invalid unicode surrogate".into());
                            }
                            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                        } else {
                            high
                        };
                        out.push(
                            char::from_u32(code)
                                .ok_or_else(|| "invalid unicode escape".to_string())?,
                        );
                    }
                    _ => return Err("invalid string escape".into()),
                },
                Some(c) => out.push(c),
            }
        }
        Ok(out)
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut code = 0;
        for _ in 0..4 {
            let c = self.bump().ok_or("invalid unicode escape")?;
            let digit = c.to_digit(16).ok_or("invalid unicode escape")?;
            code = code * 16 + digit;
        }
        Ok(code)
    }
}

fn plain_identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('$')
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        && !matches!(name, "true" | "false" | "null")
}

fn check_call(callee: &Node, argc: usize) -> Result<(), String> {
    match callee {
        Node::Var(name) => {
            let allowed = match name.as_str() {
                "Number" | "String" | "$" => argc == 1,
                "$items" => argc <= 3,
                "$if" => argc == 3,
                "$jmespath" => argc == 2,
                _ => false,
            };
            if allowed {
                Ok(())
            } else {
                Err(format!("unsupported function '{name}'"))
            }
        }
        Node::Field { name, .. } => {
            let allowed = matches!(
                name.as_str(),
                "first"
                    | "last"
                    | "all"
                    | "item"
                    | "toLowerCase"
                    | "toUpperCase"
                    | "trim"
                    | "trimStart"
                    | "trimEnd"
                    | "includes"
                    | "startsWith"
                    | "endsWith"
                    | "indexOf"
                    | "slice"
                    | "substring"
                    | "split"
                    | "replace"
                    | "replaceAll"
                    | "concat"
                    | "charAt"
                    | "padStart"
                    | "padEnd"
                    | "toString"
                    | "join"
                    | "map"
                    | "filter"
                    | "find"
                    | "some"
                    | "every"
                    | "reduce"
                    | "reverse"
                    | "flat"
                    | "sort"
                    | "toISOString"
                    | "toMillis"
                    | "toUnix"
                    | "toFormat"
                    | "setZone"
                    | "inZone"
                    | "plus"
                    | "minus"
            );
            if !allowed {
                return Err(format!("unsupported method '{name}'"));
            }
            let (min, max) = match name.as_str() {
                "first" | "last" | "all" => (0, 2),
                "item" | "toLowerCase" | "toUpperCase" | "trim" | "trimStart" | "trimEnd"
                | "toString" | "toISOString" | "toMillis" | "toUnix" => (0, 0),
                "includes" | "startsWith" | "endsWith" | "indexOf" => (1, 2),
                "slice" | "substring" => (0, 2),
                "split" => (0, 2),
                "replace" | "replaceAll" => (2, 2),
                "concat" => (0, MAX_ARGS),
                "charAt" => (1, 1),
                "padStart" | "padEnd" => (1, 2),
                "join" => (0, 1),
                "map" | "filter" | "find" | "some" | "every" => (1, 1),
                "reduce" => (1, 2),
                "toFormat" => (1, 2),
                "setZone" | "inZone" => (1, 1),
                "plus" | "minus" => (2, 2),
                "reverse" | "flat" | "sort" => (0, 1),
                _ => (0, MAX_ARGS),
            };
            if !(min..=max).contains(&argc) {
                return Err(format!("wrong number of arguments for '{name}'"));
            }
            Ok(())
        }
        Node::Lambda { .. } => Err("lambda must be passed to an array method".into()),
        _ => Err("unsupported dynamic function call".into()),
    }
}

// Keep .all()[i] and .all().length constant-time in a batch. Only clone
// whole items when an expression actually returns the whole list.
enum Items<'a> {
    Input(&'a [&'a Value]),
    Output(&'a [Value]),
}
impl Items<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Input(v) => v.len(),
            Self::Output(v) => v.len(),
        }
    }
    fn get(&self, i: usize) -> Option<Value> {
        match self {
            Self::Input(v) => v.get(i).map(|v| json!({"json":v})),
            Self::Output(v) => v.get(i).cloned(),
        }
    }
}
enum Val<'a> {
    J(Value),
    Item(Value),
    Items(Items<'a>),
    Input,
    NodeMap,
    Node(String),
    /// A key that does not exist. Distinct from JSON null so a missing field
    /// cannot be bound as SQL NULL by accident.
    Undef(String),
    Date(DateTime<Utc>, Option<Tz>),
    EnvMap,
}

impl Val<'_> {
    fn into_json(self) -> Result<Value, String> {
        match self {
            Self::J(v) => Ok(v),
            Self::Item(v) => Ok(v),
            Self::Items(v) => Ok(Value::Array(
                (0..v.len()).filter_map(|i| v.get(i)).collect(),
            )),
            Self::Date(d, tz) => Ok(Value::String(iso_in_zone(d, tz))),
            Self::Undef(path) => Err(format!("{path} 不存在（可用 ?? 提供默认值）")),
            Self::Input => Err("$input requires item, first(), last(), all(), or indexing".into()),
            Self::NodeMap => Err("$node requires a node name".into()),
            Self::EnvMap => Err("$env requires a variable name".into()),
            Self::Node(_) => {
                Err("node selector requires .item, .first(), .last(), or .all()".into())
            }
        }
    }
}

struct Evaluator<'a, 'b, 'c> {
    ctx: &'a Context<'b>,
    input: &'c [&'c Value],
    index: usize,
    scope: Vec<(String, Value)>,
    // Node-provided variables outside the workflow surface. Only the HTTP node's
    // pagination loop supplies one (`$response`), and it exists for exactly the
    // lifetime of one `nextURL` evaluation.
    extras: Vec<(&'static str, Value)>,
}

impl<'a, 'b, 'c: 'a> Evaluator<'a, 'b, 'c> {
    fn new(ctx: &'a Context<'b>, input: &'c [&'c Value], index: usize) -> Self {
        Self {
            ctx,
            input,
            index,
            scope: Vec::new(),
            extras: Vec::new(),
        }
    }

    fn current(&self) -> Value {
        self.input
            .get(self.index)
            .copied()
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn eval(&mut self, node: &Node) -> Result<Val<'a>, String> {
        let result = self.eval_inner(node)?;
        if let Val::J(Value::String(ref s)) = result
            && s.len() > MAX_RESULT_BYTES
        {
            return Err("expression string too large".into());
        }
        Ok(result)
    }
    fn eval_inner(&mut self, node: &Node) -> Result<Val<'a>, String> {
        match node {
            Node::Lit(v) => Ok(Val::J(v.clone())),
            Node::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut remaining = MAX_RESULT_BYTES;
                for item in items {
                    if let Node::Spread(inner) = item {
                        let spread = self.value(inner)?;
                        let Value::Array(extra) = spread else {
                            return Err("array spread needs an array".into());
                        };
                        remaining = remaining
                            .checked_sub(extra.len() * 8)
                            .ok_or("expression array too large")?;
                        out.extend(extra);
                        continue;
                    }
                    let v = match self.literal(item)? {
                        Some(v) => v,
                        None => Value::Null,
                    };
                    remaining = remaining
                        .checked_sub(v.to_string().len())
                        .ok_or("expression array too large")?;
                    out.push(v);
                }
                Ok(Val::J(Value::Array(out)))
            }
            Node::Object(items) => {
                let mut map = serde_json::Map::with_capacity(items.len());
                let mut remaining = MAX_RESULT_BYTES;
                for (key, value) in items {
                    if let Node::Spread(inner) = value {
                        let spread = self.value(inner)?;
                        let Value::Object(extra) = spread else {
                            return Err("object spread needs an object".into());
                        };
                        for (k, v) in extra {
                            remaining = remaining
                                .checked_sub(v.to_string().len())
                                .ok_or("expression object too large")?;
                            map.insert(k, v);
                        }
                        continue;
                    }
                    let Some(v) = self.literal(value)? else {
                        // `{a: undefined}` 在 JS 里没有 a 这个键
                        continue;
                    };
                    remaining = remaining
                        .checked_sub(v.to_string().len())
                        .ok_or("expression object too large")?;
                    map.insert(key.clone(), v);
                }
                Ok(Val::J(Value::Object(map)))
            }
            Node::Spread(_) => {
                Err("spread is only allowed inside an array or object literal".into())
            }
            Node::Var(name) => self.var(name),
            Node::Unary { op, expr } => match op {
                '!' => {
                    let truthy_value = match self.eval(expr)? {
                        Val::Undef(_) => false,
                        other => truthy(&other.into_json()?),
                    };
                    Ok(Val::J(Value::Bool(!truthy_value)))
                }
                '-' => {
                    let n = to_number(&self.value(expr)?)?;
                    number_value(-n).map(Val::J)
                }
                '+' => {
                    let n = to_number(&self.value(expr)?)?;
                    number_value(n).map(Val::J)
                }
                _ => Err("unsupported unary operator".into()),
            },
            Node::Binary { op, left, right } => self.binary(op, left, right),
            Node::Ternary {
                cond,
                then,
                otherwise,
            } => {
                let c = self.loose(cond)?;
                if truthy(&c) {
                    self.eval(then)
                } else {
                    self.eval(otherwise)
                }
            }
            Node::Field {
                base,
                name,
                optional,
            } => {
                let receiver = self.eval(base)?;
                if *optional && is_nullish(&receiver) {
                    return Ok(Val::J(Value::Null));
                }
                self.field(base, receiver, name)
            }
            Node::Index {
                base,
                index,
                optional,
            } => {
                let receiver = self.eval(base)?;
                if *optional && is_nullish(&receiver) {
                    return Ok(Val::J(Value::Null));
                }
                let key = self.value(index)?;
                self.index(base, receiver, key)
            }
            Node::Call {
                callee,
                args,
                optional,
            } => self.call(callee, args, *optional),
            Node::Lambda { .. } => Err("lambda must be passed to an array method".into()),
        }
    }

    fn value(&mut self, node: &Node) -> Result<Value, String> {
        self.eval(node)?.into_json()
    }

    /// 字面量内部取值的 JS 语义：数组里的 `undefined` 变成 `null`，对象里的
    /// `undefined` 整个键丢掉（`JSON.stringify([undefined])` 也是这个结果）。
    /// 一个参数**整体**就是未定义值时仍然报错，拼写错误不会被悄悄吞掉。
    fn literal(&mut self, node: &Node) -> Result<Option<Value>, String> {
        match self.eval(node)? {
            Val::Undef(_) => Ok(None),
            value => value.into_json().map(Some),
        }
    }

    // 宽松取值的场景（`==`、布尔判断）里，未定义等价于 null，和 JS 的 undefined 行为一致。
    fn loose(&mut self, node: &Node) -> Result<Value, String> {
        match self.eval(node)? {
            Val::Undef(_) => Ok(Value::Null),
            value => value.into_json(),
        }
    }

    fn var(&self, name: &str) -> Result<Val<'a>, String> {
        if let Some((_, value)) = self.extras.iter().find(|(n, _)| *n == name) {
            return Ok(Val::J(value.clone()));
        }
        if let Some((_, value)) = self.scope.iter().rev().find(|(n, _)| n == name) {
            return Ok(Val::J(value.clone()));
        }
        match name {
            "$json" => Ok(Val::J(self.current())),
            "$itemIndex" => Ok(Val::J(json!(self.index))),
            "$runIndex" => Ok(Val::J(json!(self.ctx.run_index()))),
            "$workflow" => Ok(Val::J(
                json!({"name":self.ctx.workflow["name"],"id":self.ctx.workflow["id"]}),
            )),
            "$execution" => Ok(Val::J(json!({ "id": self.ctx.execution_id }))),
            "$input" => Ok(Val::Input),
            "$node" => Ok(Val::NodeMap),
            "$now" => Ok(Val::Date(Utc::now(), None)),
            "$today" => Ok(Val::J(Value::String(today_in(None)))),
            "$env" => Ok(Val::EnvMap),
            "$items" => {
                Err("$items requires a node name, or no argument for the current input".into())
            }
            "$response" => {
                Err("$response is only available in the pagination next-URL expression".into())
            }
            "$" => Err("$ requires a node name argument".into()),
            _ => Err(format!("unsupported variable '{name}'")),
        }
    }

    fn binary(&mut self, op: &str, left: &Node, right: &Node) -> Result<Val<'a>, String> {
        match op {
            "&&" => {
                // undefined 在 JS 里是 falsy，但返回值仍是 undefined（绑定点才报错），
                // 这样 `$json.a && $json.a.b` 不会悄悄变成 NULL。
                let lv = self.eval(left)?;
                if is_undef(&lv) {
                    return Ok(lv);
                }
                let jv = lv.into_json()?;
                if !truthy(&jv) {
                    Ok(Val::J(jv))
                } else {
                    self.eval(right)
                }
            }
            "||" => {
                let lv = self.eval(left)?;
                if is_undef(&lv) {
                    return self.eval(right);
                }
                let jv = lv.into_json()?;
                if truthy(&jv) {
                    Ok(Val::J(jv))
                } else {
                    self.eval(right)
                }
            }
            "==" | "!=" => {
                let a = self.loose(left)?;
                let b = self.loose(right)?;
                let eq = apply_binary("==", &a, &b)?;
                Ok(Val::J(if op == "==" {
                    eq
                } else {
                    Value::Bool(eq != Value::Bool(true))
                }))
            }
            "===" | "!==" => {
                let a = self.eval(left)?;
                let b = self.eval(right)?;
                let eq = match (is_undef(&a), is_undef(&b)) {
                    (true, true) => true,
                    (true, false) | (false, true) => false,
                    _ => {
                        apply_binary("===", &a.into_json()?, &b.into_json()?)? == Value::Bool(true)
                    }
                };
                Ok(Val::J(Value::Bool(if op == "===" { eq } else { !eq })))
            }
            "??" => {
                let lv = self.eval(left)?;
                if is_nullish(&lv) {
                    self.eval(right)
                } else {
                    Ok(lv)
                }
            }
            _ => {
                let a = self.value(left)?;
                let b = self.value(right)?;
                Ok(Val::J(apply_binary(op, &a, &b)?))
            }
        }
    }

    fn field(&self, base: &Node, receiver: Val<'a>, name: &str) -> Result<Val<'a>, String> {
        match receiver {
            Val::Input => match name {
                "item" | "json" => Ok(Val::Item(json!({"json":self.current()}))),
                "first" | "last" | "all" => {
                    Err(format!("$input.{name} must be called as a function"))
                }
                _ => Err(format!("unsupported $input property '{name}'")),
            },
            Val::NodeMap => Ok(Val::Node(name.to_string())),
            Val::Node(node) => match name {
                "item" => {
                    let value = self.ctx.linked(&node, self.index)?;
                    Ok(Val::Item(json!({"json":value})))
                }
                "json" => Ok(Val::J(self.ctx.linked(&node, self.index)?.clone())),
                "first" | "last" | "all" => {
                    Err(format!("$('{node}').{name} must be called as a function"))
                }
                _ => Err(format!("unsupported node property '{name}'")),
            },
            Val::Item(v) => match v.as_object().and_then(|map| map.get(name)) {
                Some(v) => Ok(Val::J(v.clone())),
                None => Ok(Val::Undef(format!("{}{name}", path_prefix(base)))),
            },
            Val::Items(values) => match name {
                "length" => Ok(Val::J(json!(values.len()))),
                _ => Err(format!("unsupported item list property '{name}'")),
            },
            Val::Undef(path) => Err(format!(
                "{path} 不存在，无法继续取 .{name}（可用 ?? 提供默认值）"
            )),
            Val::Date(d, tz) => date_field(d, tz, name).map(Val::J),
            Val::EnvMap => match env_value(name)? {
                Some(text) => Ok(Val::J(Value::String(text))),
                None => Ok(Val::Undef(format!("$env.{name}"))),
            },
            Val::J(v) => match name {
                "length" if !v.is_object() => Ok(Val::J(length_value(&v))),
                _ => match v.as_object() {
                    Some(map) => match map.get(name) {
                        Some(value) => Ok(Val::J(value.clone())),
                        None => Ok(Val::Undef(format!("{}{name}", path_prefix(base)))),
                    },
                    None => Ok(Val::J(Value::Null)),
                },
            },
        }
    }

    fn index(&self, base: &Node, receiver: Val<'a>, key: Value) -> Result<Val<'a>, String> {
        match receiver {
            Val::Input => {
                let i = index_key(&key)?;
                Ok(self
                    .input
                    .get(i)
                    .map(|v| Val::Item(json!({"json":v})))
                    .unwrap_or_else(|| {
                        Val::Undef(format!("{}[{i}]", path_prefix(base).trim_end_matches('.')))
                    }))
            }
            Val::NodeMap => {
                let name = key
                    .as_str()
                    .ok_or("$node index must be a string node name")?;
                Ok(Val::Node(name.to_string()))
            }
            Val::Node(name) => {
                if let Some(i) = key.as_u64() {
                    let items = self.ctx.node_items(&name, 0, None)?;
                    Ok(items
                        .get(i as usize)
                        .cloned()
                        .map(Val::Item)
                        .unwrap_or_else(|| Val::Undef(format!("$('{name}')[{i}]"))))
                } else {
                    Err("node selector only supports numeric indexing".into())
                }
            }
            Val::Item(v) => match index_present(&explicit_json(v), &key)? {
                Some(value) => Ok(Val::J(value)),
                None => Ok(Val::Undef(format!(
                    "{}[{}]",
                    path_prefix(base).trim_end_matches('.'),
                    key_text(&key)
                ))),
            },
            Val::Items(values) => {
                let i = index_key(&key)?;
                Ok(values.get(i).map(Val::Item).unwrap_or_else(|| {
                    Val::Undef(format!("{}[{i}]", path_prefix(base).trim_end_matches('.')))
                }))
            }
            Val::Date(..) | Val::EnvMap | Val::Undef(_) => Err(format!(
                "{} 不可用下标访问",
                path_prefix(base).trim_end_matches('.')
            )),
            Val::J(v) => match index_present(&v, &key)? {
                Some(value) => Ok(Val::J(value)),
                None => Ok(Val::Undef(format!(
                    "{}[{}]",
                    path_prefix(base).trim_end_matches('.'),
                    key_text(&key)
                ))),
            },
        }
    }

    fn call(
        &mut self,
        callee: &Node,
        arg_nodes: &[Node],
        optional_call: bool,
    ) -> Result<Val<'a>, String> {
        if let Node::Var(name) = callee {
            if name == "$items" {
                return self.items_fn(arg_nodes);
            }
            // `$if` is a conditional, not a function: only the taken branch is
            // evaluated, so `$if($json.a, $json.a.b, null)` stays usable even
            // though reaching into a missing `$json.a` would otherwise fail.
            if name == "$if" {
                let [cond, then, otherwise] = arg_nodes else {
                    return Err("$if takes exactly 3 arguments".into());
                };
                let branch = if truthy(&self.loose(cond)?) {
                    then
                } else {
                    otherwise
                };
                return self.eval(branch);
            }
            let args = self.eval_args(arg_nodes)?;
            return match name.as_str() {
                "Number" => {
                    let n = to_number(&args[0])?;
                    number_value(n).map(Val::J)
                }
                "String" => Ok(Val::J(Value::String(js_string(&args[0])))),
                "$" => {
                    let node = args[0].as_str().ok_or("$ requires a string node name")?;
                    Ok(Val::Node(node.to_string()))
                }
                "$jmespath" => {
                    let expression = args[1]
                        .as_str()
                        .ok_or("$jmespath needs a query string as the second argument")?;
                    Ok(Val::J(jmespath::query(&args[0], expression)?))
                }
                _ => Err(format!("unsupported function '{name}'")),
            };
        }

        let Node::Field {
            base,
            name,
            optional,
        } = callee
        else {
            return Err("unsupported function call".into());
        };

        if arg_nodes.iter().any(|n| matches!(n, Node::Lambda { .. })) {
            let receiver = self.eval(base)?;
            if (*optional || optional_call) && is_nullish(&receiver) {
                return Ok(Val::J(Value::Null));
            }
            return self.call_lambda_method(receiver, name, arg_nodes, base);
        }

        let receiver = self.eval(base)?;
        if (*optional || optional_call) && is_nullish(&receiver) {
            return Ok(Val::J(Value::Null));
        }
        let args = self.eval_args(arg_nodes)?;
        self.call_method(receiver, name, args)
    }

    // `$items()`, `$items("Node")`, `$items("Node", 0, 1)`. Argument-free form
    // reads the current node input, which matches n8n's `$items()`.
    fn items_fn(&mut self, arg_nodes: &[Node]) -> Result<Val<'a>, String> {
        if arg_nodes.is_empty() {
            return Ok(Val::Items(Items::Input(self.input)));
        }
        let args = self.eval_args(arg_nodes)?;
        let node = args[0]
            .as_str()
            .ok_or("$items requires a string node name")?
            .to_string();
        let output = args.get(1).map(index_key).transpose()?.unwrap_or(0);
        let run = args.get(2).map(index_key).transpose()?;
        Ok(Val::Items(Items::Output(
            self.ctx.node_items(&node, output, run)?,
        )))
    }

    fn scope_bind(&mut self, params: &[String], values: &[Value]) {
        for (name, value) in params.iter().zip(values.iter()) {
            self.scope.push((name.clone(), value.clone()));
        }
    }

    fn scope_drop(&mut self, count: usize) {
        for _ in 0..count {
            self.scope.pop();
        }
    }

    fn lambda_items(&mut self, receiver: Val<'a>, base: &Node) -> Result<Vec<Value>, String> {
        match receiver {
            Val::J(Value::Array(items)) => Ok(items),
            Val::Items(values) => Ok((0..values.len()).filter_map(|i| values.get(i)).collect()),
            Val::Undef(path) => Err(format!("{path} 不存在（可用 ?? 提供默认值）")),
            Val::Item(v) => match explicit_json(v) {
                Value::Array(items) => Ok(items),
                _ => Err(format!("{} 不是数组，不能用集合方法", path_prefix(base))),
            },
            Val::Date(..) | Val::EnvMap | Val::Input | Val::NodeMap | Val::Node(_) => {
                Err(format!("{} 不是数组，不能用集合方法", path_prefix(base)))
            }
            Val::J(other) => Err(format!(
                "{} 不是数组（实际是 {}），不能用集合方法",
                path_prefix(base).trim_end_matches('.'),
                type_name(&other)
            )),
        }
    }

    fn call_lambda_method(
        &mut self,
        receiver: Val<'a>,
        name: &str,
        arg_nodes: &[Node],
        base: &Node,
    ) -> Result<Val<'a>, String> {
        let items = self.lambda_items(receiver, base)?;
        if items.len() > MAX_ITER {
            return Err(format!("集合方法最多处理 {MAX_ITER} 条元素"));
        }
        let Some(Node::Lambda { params, body }) =
            arg_nodes.iter().find(|n| matches!(n, Node::Lambda { .. }))
        else {
            return Err("missing lambda argument".into());
        };
        let params = params.clone();

        match name {
            "map" => {
                let mut out = Vec::with_capacity(items.len());
                let mut remaining = MAX_RESULT_BYTES;
                for (i, item) in items.iter().enumerate() {
                    self.scope_bind(&params, &[item.clone(), json!(i)]);
                    let result = self.value(body);
                    self.scope_drop(params.len());
                    let value = result?;
                    remaining = remaining
                        .checked_sub(value.to_string().len())
                        .ok_or("map 结果超过 8 MiB")?;
                    out.push(value);
                }
                Ok(Val::J(Value::Array(out)))
            }
            "filter" => {
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    self.scope_bind(&params, &[item.clone(), json!(i)]);
                    let keep = self.value(body).map(|v| truthy(&v));
                    self.scope_drop(params.len());
                    if keep? {
                        out.push(item.clone());
                    }
                }
                Ok(Val::J(Value::Array(out)))
            }
            "find" => {
                for (i, item) in items.iter().enumerate() {
                    self.scope_bind(&params, &[item.clone(), json!(i)]);
                    let hit = self.value(body).map(|v| truthy(&v));
                    self.scope_drop(params.len());
                    if hit? {
                        return Ok(Val::J(item.clone()));
                    }
                }
                Ok(Val::Undef("find() 没有匹配项".into()))
            }
            "some" | "every" => {
                let want = name == "some";
                let mut result = !want;
                for (i, item) in items.iter().enumerate() {
                    self.scope_bind(&params, &[item.clone(), json!(i)]);
                    let hit = self.value(body).map(|v| truthy(&v));
                    self.scope_drop(params.len());
                    if hit? == want {
                        result = want;
                        break;
                    }
                }
                Ok(Val::J(Value::Bool(result)))
            }
            "reduce" => {
                let has_init = arg_nodes.len() > 1;
                let mut acc = match arg_nodes.get(1) {
                    Some(init) => Some(self.value(init)?),
                    None => items.first().cloned(),
                };
                let start = if has_init { 0 } else { 1 };
                for (i, item) in items.iter().enumerate().skip(start) {
                    let _ = i;
                    let Some(current) = acc.clone() else {
                        break;
                    };
                    self.scope_bind(&params, &[current, item.clone()]);
                    let next = self.value(body);
                    self.scope_drop(params.len());
                    acc = Some(next?);
                }
                match acc {
                    Some(value) => Ok(Val::J(value)),
                    None => Err("reduce 需要初始值，或数组不能为空".into()),
                }
            }
            _ => Err(format!("method '{name}' does not take a lambda")),
        }
    }

    fn eval_args(&mut self, nodes: &[Node]) -> Result<Vec<Value>, String> {
        let mut args = Vec::with_capacity(nodes.len());
        for node in nodes {
            args.push(self.value(node)?);
        }
        Ok(args)
    }

    fn call_method(
        &self,
        receiver: Val<'a>,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Val<'a>, String> {
        match receiver {
            Val::Input => match name {
                "item" => Ok(Val::Item(json!({"json":self.current()}))),
                "first" => Ok(self
                    .input
                    .first()
                    .map(|v| Val::Item(json!({"json":v})))
                    .unwrap_or(Val::J(Value::Null))),
                "last" => Ok(self
                    .input
                    .last()
                    .map(|v| Val::Item(json!({"json":v})))
                    .unwrap_or(Val::J(Value::Null))),
                "all" => Ok(Val::Items(Items::Input(self.input))),
                _ => Err(format!("unsupported $input method '{name}'")),
            },
            Val::Node(node) => match name {
                "item" => Ok(Val::Item(
                    json!({"json":self.ctx.linked(&node,self.index)?}),
                )),
                "first" => {
                    let items = self.ctx.node_items(
                        &node,
                        args.first().map(index_key).transpose()?.unwrap_or(0),
                        args.get(1).map(index_key).transpose()?,
                    )?;
                    Ok(items
                        .first()
                        .cloned()
                        .map(Val::Item)
                        .unwrap_or(Val::J(Value::Null)))
                }
                "last" => {
                    let items = self.ctx.node_items(
                        &node,
                        args.first().map(index_key).transpose()?.unwrap_or(0),
                        args.get(1).map(index_key).transpose()?,
                    )?;
                    Ok(items
                        .last()
                        .cloned()
                        .map(Val::Item)
                        .unwrap_or(Val::J(Value::Null)))
                }
                "all" => Ok(Val::Items(Items::Output(self.ctx.node_items(
                    &node,
                    args.first().map(index_key).transpose()?.unwrap_or(0),
                    args.get(1).map(index_key).transpose()?,
                )?))),
                _ => Err(format!("unsupported node method '{name}'")),
            },
            Val::Items(values) => match name {
                "first" => Ok(values
                    .get(0)
                    .map(Val::Item)
                    .unwrap_or_else(|| Val::Undef("first() 没有元素".into()))),
                "last" => Ok(values
                    .get(values.len().saturating_sub(1))
                    .map(Val::Item)
                    .unwrap_or_else(|| Val::Undef("last() 没有元素".into()))),
                _ => Err(format!("unsupported item list method '{name}'")),
            },
            Val::Item(v) => call_json_method(explicit_json(v), name, args).map(Val::J),
            Val::J(v) => call_json_method(v, name, args).map(Val::J),
            Val::Date(d, tz) => date_method(d, tz, name, args),
            Val::Undef(path) => Err(format!("{path} 不存在（可用 ?? 提供默认值）")),
            Val::EnvMap => Err("$env requires a variable name".into()),
            Val::NodeMap => Err("$node requires an index before calling methods".into()),
        }
    }
}

fn is_undef(v: &Val<'_>) -> bool {
    matches!(v, Val::Undef(_))
}

fn is_nullish(v: &Val<'_>) -> bool {
    match v {
        Val::J(Value::Null) | Val::Undef(_) => true,
        Val::Item(item) => explicit_json(item.clone()).is_null(),
        _ => false,
    }
}

fn explicit_json(v: Value) -> Value {
    match v.as_object() {
        Some(map) if map.contains_key("json") => map["json"].clone(),
        _ => v,
    }
}

/// Human-readable location of a sub-expression, used in "field does not exist"
/// messages. Returns a trailing dot so callers can append the member name.
fn path_prefix(node: &Node) -> String {
    match node {
        Node::Var(name) => format!("{name}."),
        Node::Field { base, name, .. } => format!("{}{name}.", path_prefix(base)),
        Node::Index { base, index, .. } => {
            format!(
                "{}{}",
                path_prefix(base).trim_end_matches('.'),
                index_text(index)
            )
        }
        _ => "表达式结果".to_string(),
    }
}

fn index_text(node: &Node) -> String {
    match node {
        Node::Lit(Value::String(s)) => format!("[{s:?}]"),
        Node::Lit(Value::Number(n)) => format!("[{n}]"),
        _ => "[…]".to_string(),
    }
}

fn key_text(key: &Value) -> String {
    match key {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

fn index_present(v: &Value, key: &Value) -> Result<Option<Value>, String> {
    Ok(match v {
        Value::Array(items) => match key.as_u64() {
            Some(i) => items.get(i as usize).cloned(),
            None => match to_number(key) {
                Ok(n) if n >= 0.0 && n.fract() == 0.0 => items.get(n as usize).cloned(),
                _ => return Err("array index must be a non-negative integer".into()),
            },
        },
        Value::Object(map) => key.as_str().and_then(|k| map.get(k)).cloned(),
        _ => None,
    })
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "布尔",
        Value::Number(_) => "数字",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

fn iso_string(d: &DateTime<Utc>) -> String {
    d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn resolve_zone(name: &str) -> Result<Tz, String> {
    let text = name.trim();
    if text.eq_ignore_ascii_case("utc") || text.eq_ignore_ascii_case("z") {
        return Ok(chrono_tz::UTC);
    }
    text.parse::<Tz>()
        .map_err(|_| format!("unknown time zone '{text}' (use an IANA name such as Asia/Shanghai)"))
}

fn zone_or_utc(tz: Option<Tz>) -> Tz {
    tz.unwrap_or(chrono_tz::UTC)
}

fn zoned(d: DateTime<Utc>, tz: Option<Tz>) -> DateTime<Tz> {
    d.with_timezone(&zone_or_utc(tz))
}

fn iso_in_zone(d: DateTime<Utc>, tz: Option<Tz>) -> String {
    match tz {
        None => iso_string(&d),
        Some(_) => zoned(d, tz).format("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string(),
    }
}

fn today_in(tz: Option<Tz>) -> String {
    zoned(Utc::now(), tz).format("%Y-%m-%d").to_string()
}

fn date_field(d: DateTime<Utc>, tz: Option<Tz>, name: &str) -> Result<Value, String> {
    let local = zoned(d, tz);
    Ok(match name {
        "year" => json!(local.year()),
        "month" => json!(local.month()),
        "day" => json!(local.day()),
        "hour" => json!(local.hour()),
        "minute" => json!(local.minute()),
        "second" => json!(local.second()),
        "timestamp" => json!(d.timestamp()),
        "iso" => json!(iso_in_zone(d, tz)),
        "zone" => json!(zone_or_utc(tz).name()),
        _ => {
            return Err(format!(
                "unsupported date property '{name}' \
                 (year/month/day/hour/minute/second/timestamp/iso/zone)"
            ));
        }
    })
}

fn date_shift(
    d: DateTime<Utc>,
    tz: Option<Tz>,
    name: &str,
    args: &[Value],
) -> Result<Val<'static>, String> {
    let amount = to_number(args.first().unwrap_or(&Value::Null))? as i64;
    let unit = args.get(1).map(js_string).unwrap_or_else(|| "days".into());
    let sign = if name == "minus" { -1 } else { 1 };
    let amount = amount * sign;

    let shifted = match unit.trim_end_matches('s') {
        "second" => d + Duration::seconds(amount),
        "minute" => d + Duration::minutes(amount),
        "hour" => d + Duration::hours(amount),
        "day" => d + Duration::days(amount),
        "week" => d + Duration::weeks(amount),
        "month" | "year" => {
            let months = if unit.trim_end_matches('s') == "year" {
                amount.checked_mul(12).ok_or("date overflow")?
            } else {
                amount
            };
            let magnitude = months.unsigned_abs().min(u32::MAX as u64) as u32;
            let step = chrono::Months::new(magnitude);
            let moved = if months >= 0 {
                d.checked_add_months(step)
            } else {
                d.checked_sub_months(step)
            };
            moved.ok_or("date overflow")?
        }
        other => return Err(format!("unsupported date unit '{other}'")),
    };

    Ok(Val::Date(shifted, tz))
}

fn format_date<Tz2>(d: &DateTime<Tz2>, pattern: &str) -> String
where
    Tz2: chrono::TimeZone,
    Tz2::Offset: std::fmt::Display,
{
    let mut out = String::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        let mut matched = false;
        for (token, fmt) in [
            ("yyyy", "%Y"),
            ("SSS", "%.3f"),
            ("MM", "%m"),
            ("dd", "%d"),
            ("HH", "%H"),
            ("mm", "%M"),
            ("ss", "%S"),
        ] {
            if let Some(tail) = rest.strip_prefix(token) {
                out.push_str(&d.format(fmt).to_string());
                rest = tail;
                matched = true;
                break;
            }
        }
        if !matched {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn date_method(
    d: DateTime<Utc>,
    tz: Option<Tz>,
    name: &str,
    args: Vec<Value>,
) -> Result<Val<'static>, String> {
    Ok(match name {
        "toISOString" | "toString" => Val::J(Value::String(iso_in_zone(d, tz))),
        "toMillis" => Val::J(json!(d.timestamp_millis())),
        "toUnix" => Val::J(json!(d.timestamp())),
        "toFormat" => {
            let pattern = args.first().map(js_string).unwrap_or_default();
            if pattern.len() > 128 {
                return Err("format pattern is too long".into());
            }
            let zone = match args.get(1) {
                Some(Value::String(n)) => Some(resolve_zone(n)?),
                Some(Value::Null) | None => tz,
                Some(_) => return Err("toFormat zone must be a time zone name".into()),
            };
            Val::J(Value::String(format_date(&zoned(d, zone), &pattern)))
        }
        "setZone" | "inZone" => {
            let zone = args.first().map(js_string).unwrap_or_default();
            Val::Date(d, Some(resolve_zone(&zone)?))
        }
        "plus" | "minus" => date_shift(d, tz, name, &args)?,
        _ => return Err(format!("unsupported date method '{name}'")),
    })
}

const ENV_DENY: [&str; 5] = ["RUSTFLOW_", "N8N_", "QUEUE_BULL_", "DATABASE_URL", "PG"];
const ENV_SECRET: [&str; 6] = ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASS", "CRED"];

/// `$env` is deny-by-default. Names must be whitelisted in
/// RUSTFLOW_EXPR_ENV_ALLOW (exact name, `PREFIX_*`, or `*`), and names that look
/// like secrets or belong to RustFlow itself are refused even then.
fn env_name_forbidden(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    if ENV_DENY.iter().any(|p| upper.starts_with(p)) {
        return Some("本服务自用变量");
    }
    if ENV_SECRET.iter().any(|p| upper.contains(p)) {
        return Some("敏感变量");
    }
    None
}

// $env.NAME 的名字如果是字面量，准入期就拒绝，而不是等到跑起来才 400。
fn check_static_env(node: &Node) -> Result<(), String> {
    let name = match node {
        Node::Field { base, name, .. } if matches!(**base, Node::Var(ref v) if v == "$env") => {
            Some(name.as_str())
        }
        Node::Index { base, index, .. } if matches!(**base, Node::Var(ref v) if v == "$env") => {
            match &**index {
                Node::Lit(Value::String(s)) => Some(s.as_str()),
                _ => None,
            }
        }
        _ => None,
    };
    if let Some(name) = name {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err("$env name must match [A-Za-z0-9_]".into());
        }
        if let Some(reason) = env_name_forbidden(name) {
            return Err(format!("$env.{name} 被策略拒绝（{reason}）"));
        }
    }
    for child in children_of(node) {
        check_static_env(child)?;
    }
    Ok(())
}

fn env_value(name: &str) -> Result<Option<String>, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("$env name must match [A-Za-z0-9_]".into());
    }
    let upper = name.to_ascii_uppercase();
    if let Some(reason) = env_name_forbidden(name) {
        return Err(format!("$env.{name} 被策略拒绝（{reason}）"));
    }

    let allow = std::env::var("RUSTFLOW_EXPR_ENV_ALLOW").unwrap_or_default();
    let permitted = allow
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            match entry.strip_suffix('*') {
                Some(prefix) => !prefix.is_empty() && upper.starts_with(prefix),
                None => entry.eq_ignore_ascii_case(&upper),
            }
        });
    if !permitted {
        return Err(format!(
            "$env.{name} 未放行（在 RUSTFLOW_EXPR_ENV_ALLOW 里加白名单）"
        ));
    }

    Ok(std::env::var(name).ok())
}

fn index_key(v: &Value) -> Result<usize, String> {
    let n = to_number(v)?;
    if n < 0.0 || !n.is_finite() || n.fract() != 0.0 || n > usize::MAX as f64 {
        return Err("array index must be a non-negative integer".into());
    }
    Ok(n as usize)
}

fn length_value(v: &Value) -> Value {
    match v {
        Value::String(s) => json!(s.chars().count()),
        Value::Array(a) => json!(a.len()),
        Value::Object(o) => json!(o.len()),
        _ => Value::Null,
    }
}

fn apply_binary(op: &str, a: &Value, b: &Value) -> Result<Value, String> {
    match op {
        "+" => {
            let pa = primitive(a);
            let pb = primitive(b);
            if pa.is_string() || pb.is_string() {
                Ok(Value::String(format!(
                    "{}{}",
                    js_string(&pa),
                    js_string(&pb)
                )))
            } else {
                number_value(to_number(a)? + to_number(b)?)
            }
        }
        "-" => number_value(to_number(a)? - to_number(b)?),
        "*" => number_value(to_number(a)? * to_number(b)?),
        "/" => {
            let denominator = to_number(b)?;
            if denominator == 0.0 {
                Err("division by zero".into())
            } else {
                number_value(to_number(a)? / denominator)
            }
        }
        "%" => {
            let denominator = to_number(b)?;
            if denominator == 0.0 {
                Err("modulo by zero".into())
            } else {
                number_value(to_number(a)? % denominator)
            }
        }
        "===" => Ok(Value::Bool(a == b)),
        "!==" => Ok(Value::Bool(a != b)),
        "==" => Ok(Value::Bool(loose_eq(a, b))),
        "!=" => Ok(Value::Bool(!loose_eq(a, b))),
        "<" | ">" | "<=" | ">=" => {
            let pa = primitive(a);
            let pb = primitive(b);
            let ordered = if pa.is_string() && pb.is_string() {
                pa.as_str().unwrap().cmp(pb.as_str().unwrap())
            } else {
                let x = to_number(&pa)?;
                let y = to_number(&pb)?;
                x.partial_cmp(&y).ok_or("cannot compare NaN")?
            };
            use std::cmp::Ordering;
            let result = match op {
                "<" => ordered == Ordering::Less,
                ">" => ordered == Ordering::Greater,
                "<=" => ordered != Ordering::Greater,
                ">=" => ordered != Ordering::Less,
                _ => false,
            };
            Ok(Value::Bool(result))
        }
        _ => Err(format!("unsupported operator '{op}'")),
    }
}

fn primitive(v: &Value) -> Value {
    match v {
        Value::Array(_) | Value::Object(_) => Value::String(js_string(v)),
        _ => v.clone(),
    }
}

fn loose_eq(a: &Value, b: &Value) -> bool {
    let a = primitive(a);
    let b = primitive(b);
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    if a.is_boolean() || b.is_boolean() {
        return match (to_number(&a), to_number(&b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        };
    }
    if (a.is_number() || a.is_string()) && (b.is_number() || b.is_string()) {
        return match (to_number(&a), to_number(&b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        };
    }
    false
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) | Value::Array(_) | Value::Object(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
    }
}

fn to_number(v: &Value) -> Result<f64, String> {
    let v = primitive(v);
    match v {
        Value::Null => Ok(0.0),
        Value::Bool(b) => Ok(if b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64().ok_or_else(|| "invalid number".to_string()),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                return Ok(0.0);
            }
            t.parse::<f64>()
                .map_err(|_| format!("cannot convert '{s}' to number"))
        }
        _ => Err("expected a number".into()),
    }
}

fn number_value(n: f64) -> Result<Value, String> {
    if !n.is_finite() {
        return Err("numeric result is not finite".into());
    }
    if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Ok(json!(n as i64))
    } else {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .ok_or_else(|| "invalid numeric result".to_string())
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn call_json_method(v: Value, name: &str, args: Vec<Value>) -> Result<Value, String> {
    if name == "toString" {
        return Ok(Value::String(js_string(&v)));
    }

    if let Some(s) = v.as_str() {
        return string_method(s, name, args);
    }

    if let Some(items) = v.as_array() {
        return array_method(items, name, args);
    }

    Err(format!("method '{name}' is not supported on this value"))
}

fn arg_string(args: &[Value], i: usize) -> Result<String, String> {
    args.get(i)
        .map(js_string)
        .ok_or_else(|| "missing string argument".to_string())
}

fn arg_number(args: &[Value], i: usize, default: f64) -> Result<f64, String> {
    match args.get(i) {
        None => Ok(default),
        Some(v) => to_number(v),
    }
}

fn char_byte(s: &str, pos: usize) -> usize {
    s.char_indices()
        .nth(pos)
        .map(|(byte, _)| byte)
        .unwrap_or(s.len())
}

fn char_count_before(s: &str, byte: usize) -> usize {
    s[..byte.min(s.len())].chars().count()
}

fn normalize_index(i: f64, len: usize) -> usize {
    let len = len as i64;
    let mut n = if i.is_nan() { 0 } else { i as i64 };
    if n < 0 {
        n = (n + len).max(0);
    }
    (n as usize).min(len as usize)
}

fn string_method(s: &str, name: &str, args: Vec<Value>) -> Result<Value, String> {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();

    Ok(match name {
        "toLowerCase" => Value::String(s.to_lowercase()),
        "toUpperCase" => Value::String(s.to_uppercase()),
        "trim" => Value::String(s.trim().to_string()),
        "trimStart" => Value::String(s.trim_start().to_string()),
        "trimEnd" => Value::String(s.trim_end().to_string()),
        "includes" => {
            let pat = arg_string(&args, 0)?;
            let pos = normalize_index(arg_number(&args, 1, 0.0)?, len);
            let byte = char_byte(s, pos);
            Value::Bool(s[byte..].contains(&pat))
        }
        "startsWith" => {
            let pat = arg_string(&args, 0)?;
            let pos = normalize_index(arg_number(&args, 1, 0.0)?, len);
            let byte = char_byte(s, pos);
            Value::Bool(s[byte..].starts_with(&pat))
        }
        "endsWith" => {
            let pat = arg_string(&args, 0)?;
            let end = normalize_index(arg_number(&args, 1, len as f64)?, len);
            let prefix: String = chars.into_iter().take(end).collect();
            Value::Bool(prefix.ends_with(&pat))
        }
        "indexOf" => {
            let pat = arg_string(&args, 0)?;
            let pos = normalize_index(arg_number(&args, 1, 0.0)?, len);
            let byte = char_byte(s, pos);
            match s[byte..].find(&pat) {
                Some(rel) => json!(char_count_before(s, byte + rel)),
                None => json!(-1),
            }
        }
        "slice" => {
            let start = normalize_index(arg_number(&args, 0, 0.0)?, len);
            let end = match args.get(1) {
                Some(_) => normalize_index(arg_number(&args, 1, len as f64)?, len),
                None => len,
            };
            let end = end.max(start);
            Value::String(chars[start..end].iter().collect())
        }
        "substring" => {
            let mut start = normalize_index(arg_number(&args, 0, 0.0)?, len);
            let mut end = match args.get(1) {
                Some(_) => normalize_index(arg_number(&args, 1, len as f64)?, len),
                None => len,
            };
            if start > end {
                std::mem::swap(&mut start, &mut end);
            }
            Value::String(chars[start..end].iter().collect())
        }
        "split" => {
            let sep = args.first().map(js_string).unwrap_or_default();
            let limit = match args.get(1) {
                Some(v) => index_key(v)?,
                None => MAX_SPLIT,
            }
            .min(MAX_SPLIT);
            let parts: Vec<String> = if sep.is_empty() {
                chars.iter().take(limit).map(|c| c.to_string()).collect()
            } else {
                s.split(&sep).take(limit).map(str::to_string).collect()
            };
            Value::Array(parts.into_iter().take(limit).map(Value::String).collect())
        }
        "replace" => {
            let from = arg_string(&args, 0)?;
            let to = arg_string(&args, 1)?;
            Value::String(s.replacen(&from, &to, 1))
        }
        "replaceAll" => {
            let from = arg_string(&args, 0)?;
            let to = arg_string(&args, 1)?;
            if s.matches(&from).count().saturating_mul(to.len()) > MAX_RESULT_BYTES {
                return Err("replacement too large".into());
            }
            Value::String(s.replace(&from, &to))
        }
        "concat" => {
            let mut out = s.to_string();
            for arg in &args {
                out.push_str(&js_string(arg));
            }
            Value::String(out)
        }
        "charAt" => {
            let i = normalize_index(arg_number(&args, 0, 0.0)?, len);
            Value::String(chars.get(i).map(|c| c.to_string()).unwrap_or_default())
        }
        "padStart" | "padEnd" => {
            let target = arg_number(&args, 0, 0.0)? as usize;
            if target > MAX_RESULT_BYTES / 4 {
                return Err("padded string too long".into());
            }
            let pad = args.get(1).map(js_string).unwrap_or_else(|| " ".into());
            let mut out = s.to_string();
            if target > len && !pad.is_empty() {
                let needed = target - len;
                let pad_chars: Vec<char> = pad.chars().collect();
                let mut padding = String::new();
                for i in 0..needed {
                    padding.push(pad_chars[i % pad_chars.len()]);
                }
                if name == "padStart" {
                    out = format!("{padding}{out}");
                } else {
                    out.push_str(&padding);
                }
            }
            Value::String(out)
        }
        _ => return Err(format!("unsupported string method '{name}'")),
    })
}

fn array_method(items: &[Value], name: &str, args: Vec<Value>) -> Result<Value, String> {
    Ok(match name {
        "join" => {
            let sep = args.first().and_then(Value::as_str).unwrap_or(",");
            if items.len().saturating_mul(sep.len()) > MAX_RESULT_BYTES {
                return Err("joined string too large".into());
            }
            Value::String(items.iter().map(js_string).collect::<Vec<_>>().join(sep))
        }
        "includes" => {
            let target = args.first().cloned().unwrap_or(Value::Null);
            Value::Bool(items.iter().any(|v| v == &target))
        }
        "indexOf" => {
            let target = args.first().cloned().unwrap_or(Value::Null);
            json!(
                items
                    .iter()
                    .position(|v| v == &target)
                    .map(|i| i as i64)
                    .unwrap_or(-1)
            )
        }
        "slice" => {
            let len = items.len() as i64;
            let at = |v: &Value| -> Result<i64, String> {
                let n = to_number(v)?;
                if !n.is_finite() || n.fract() != 0.0 {
                    return Err("slice bounds must be integers".into());
                }
                Ok(n as i64)
            };
            let start = args.first().map(&at).transpose()?.unwrap_or(0);
            let end = args.get(1).map(&at).transpose()?.unwrap_or(len);
            let start = if start < 0 {
                (len + start).max(0)
            } else {
                start.min(len)
            };
            let end = if end < 0 {
                (len + end).max(0)
            } else {
                end.min(len)
            };
            if end <= start {
                Value::Array(Vec::new())
            } else {
                Value::Array(items[start as usize..end as usize].to_vec())
            }
        }
        "concat" => {
            let mut out = items.to_vec();
            for arg in args {
                match arg {
                    Value::Array(more) => out.extend(more),
                    other => out.push(other),
                }
                if out.len() > MAX_ITER {
                    return Err(format!("数组最多 {MAX_ITER} 个元素"));
                }
            }
            Value::Array(out)
        }
        "reverse" => {
            let mut out = items.to_vec();
            out.reverse();
            Value::Array(out)
        }
        "flat" => {
            let depth = match args.first() {
                None | Some(Value::Null) => 1usize,
                Some(v) => v
                    .as_i64()
                    .ok_or("flat depth must be a number")?
                    .clamp(0, 32) as usize,
            };
            fn flatten(items: &[Value], depth: usize, out: &mut Vec<Value>) {
                for item in items {
                    match item {
                        Value::Array(inner) if depth > 0 => flatten(inner, depth - 1, out),
                        other => out.push(other.clone()),
                    }
                }
            }
            let mut out = Vec::new();
            flatten(items, depth, &mut out);
            if out.len() > MAX_ITER {
                return Err(format!("数组最多 {MAX_ITER} 个元素"));
            }
            Value::Array(out)
        }
        "sort" => {
            let mut out = items.to_vec();
            let numeric = out.iter().all(Value::is_number);
            if numeric {
                out.sort_by(|a, b| {
                    a.as_f64()
                        .partial_cmp(&b.as_f64())
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            } else if out.iter().all(Value::is_string) {
                out.sort_by_key(|v| v.as_str().unwrap_or_default().to_string());
            } else {
                return Err("sort 只支持全数字或全字符串数组".into());
            }
            Value::Array(out)
        }
        _ => return Err(format!("unsupported array method '{name}'")),
    })
}
