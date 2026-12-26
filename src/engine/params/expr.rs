use serde_json::{Value, json};

use crate::engine::Context;

const MAX_EXPR_LEN: usize = 10_000;
const MAX_DEPTH: u32 = 32;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARGS: usize = 8;
const MAX_SPLIT: usize = 10_000;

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
        Ok(Self { root })
    }

    pub(super) fn eval(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        index: usize,
    ) -> Result<Value, String> {
        let mut evaluator = Evaluator { ctx, input, index };
        let value = evaluator.eval(&self.root)?.into_json()?;
        let encoded = serde_json::to_string(&value).map_err(|e| e.to_string())?;
        if encoded.len() > MAX_RESULT_BYTES {
            return Err("expression result is too large".into());
        }
        Ok(value)
    }
}

fn check_depth(node: &Node, depth: u32) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("expression is too deeply nested".into());
    }
    let children: Vec<&Node> = match node {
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
        Node::Lit(_) | Node::Var(_) => Vec::new(),
    };
    for child in children {
        check_depth(child, depth + 1)?;
    }
    Ok(())
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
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
                    items.push(self.expression()?);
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
                    let key = self.string_literal()?;
                    self.expect(':')?;
                    let value = self.expression()?;
                    items.push((key, value));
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
            return match name.as_str() {
                "true" => Ok(Node::Lit(Value::Bool(true))),
                "false" => Ok(Node::Lit(Value::Bool(false))),
                "null" => Ok(Node::Lit(Value::Null)),
                "$json" | "$itemIndex" | "$workflow" | "$execution" | "$runIndex" | "$input"
                | "$node" | "$" | "Number" | "String" => Ok(Node::Var(name)),
                _ => Err(format!("unsupported variable or function '{name}'")),
            };
        }

        Err(format!("unexpected character '{c}'"))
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

fn check_call(callee: &Node, argc: usize) -> Result<(), String> {
    match callee {
        Node::Var(name) => {
            if matches!(name.as_str(), "Number" | "String" | "$") && argc == 1 {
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
            );
            if !allowed {
                return Err(format!("unsupported method '{name}'"));
            }
            let (min, max) = match name.as_str() {
                "first" | "last" | "all" => (0, 2),
                "item" | "toLowerCase" | "toUpperCase" | "trim" | "trimStart" | "trimEnd"
                | "toString" => (0, 0),
                "includes" | "startsWith" | "endsWith" | "indexOf" => (1, 2),
                "slice" | "substring" => (1, 2),
                "split" => (0, 2),
                "replace" | "replaceAll" => (2, 2),
                "concat" => (1, MAX_ARGS),
                "charAt" => (1, 1),
                "padStart" | "padEnd" => (1, 2),
                "join" => (0, 1),
                _ => (0, MAX_ARGS),
            };
            if !(min..=max).contains(&argc) {
                return Err(format!("wrong number of arguments for '{name}'"));
            }
            Ok(())
        }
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
}

impl Val<'_> {
    fn into_json(self) -> Result<Value, String> {
        match self {
            Self::J(v) => Ok(v),
            Self::Item(v) => Ok(v),
            Self::Items(v) => Ok(Value::Array(
                (0..v.len()).filter_map(|i| v.get(i)).collect(),
            )),
            Self::Input => Err("$input requires item, first(), last(), all(), or indexing".into()),
            Self::NodeMap => Err("$node requires a node name".into()),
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
}

impl<'a, 'b, 'c: 'a> Evaluator<'a, 'b, 'c> {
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
                    let v = self.value(item)?;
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
                    let v = self.value(value)?;
                    remaining = remaining
                        .checked_sub(v.to_string().len())
                        .ok_or("expression object too large")?;
                    map.insert(key.clone(), v);
                }
                Ok(Val::J(Value::Object(map)))
            }
            Node::Var(name) => self.var(name),
            Node::Unary { op, expr } => {
                let v = self.value(expr)?;
                match op {
                    '!' => Ok(Val::J(Value::Bool(!truthy(&v)))),
                    '-' => {
                        let n = to_number(&v)?;
                        number_value(-n).map(Val::J)
                    }
                    '+' => {
                        let n = to_number(&v)?;
                        number_value(n).map(Val::J)
                    }
                    _ => Err("unsupported unary operator".into()),
                }
            }
            Node::Binary { op, left, right } => self.binary(op, left, right),
            Node::Ternary {
                cond,
                then,
                otherwise,
            } => {
                let c = self.value(cond)?;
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
                if *optional && is_null_val(&receiver) {
                    return Ok(Val::J(Value::Null));
                }
                self.field(receiver, name)
            }
            Node::Index {
                base,
                index,
                optional,
            } => {
                let receiver = self.eval(base)?;
                if *optional && is_null_val(&receiver) {
                    return Ok(Val::J(Value::Null));
                }
                let key = self.value(index)?;
                self.index(receiver, key)
            }
            Node::Call {
                callee,
                args,
                optional,
            } => self.call(callee, args, *optional),
        }
    }

    fn value(&mut self, node: &Node) -> Result<Value, String> {
        self.eval(node)?.into_json()
    }

    fn var(&self, name: &str) -> Result<Val<'a>, String> {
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
            "$" => Err("$ requires a node name argument".into()),
            _ => Err(format!("unsupported variable '{name}'")),
        }
    }

    fn binary(&mut self, op: &str, left: &Node, right: &Node) -> Result<Val<'a>, String> {
        match op {
            "&&" => {
                let lv = self.value(left)?;
                if !truthy(&lv) {
                    Ok(Val::J(lv))
                } else {
                    self.eval(right)
                }
            }
            "||" => {
                let lv = self.value(left)?;
                if truthy(&lv) {
                    Ok(Val::J(lv))
                } else {
                    self.eval(right)
                }
            }
            "??" => {
                let lv = self.eval(left)?;
                if is_null_val(&lv) {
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

    fn field(&self, receiver: Val<'a>, name: &str) -> Result<Val<'a>, String> {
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
            Val::Item(v) => Ok(Val::J(v.get(name).cloned().unwrap_or_default())),
            Val::Items(values) => match name {
                "length" => Ok(Val::J(json!(values.len()))),
                _ => Err(format!("unsupported item list property '{name}'")),
            },
            Val::J(v) => match name {
                "length" if !v.is_object() => Ok(Val::J(length_value(&v))),
                _ => Ok(Val::J(match v.as_object() {
                    Some(map) => map.get(name).cloned().unwrap_or(Value::Null),
                    None => Value::Null,
                })),
            },
        }
    }

    fn index(&self, receiver: Val<'a>, key: Value) -> Result<Val<'a>, String> {
        match receiver {
            Val::Input => {
                let i = index_key(&key)?;
                Ok(self
                    .input
                    .get(i)
                    .map(|v| Val::Item(json!({"json":v})))
                    .unwrap_or(Val::J(Value::Null)))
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
                        .unwrap_or(Val::J(Value::Null)))
                } else {
                    Err("node selector only supports numeric indexing".into())
                }
            }
            Val::Item(v) => {
                let json = v;
                Ok(Val::J(index_json(&json, &key)))
            }
            Val::Items(values) => {
                let i = index_key(&key)?;
                Ok(values.get(i).map(Val::Item).unwrap_or(Val::J(Value::Null)))
            }
            Val::J(v) => Ok(Val::J(index_json(&v, &key))),
        }
    }

    fn call(
        &mut self,
        callee: &Node,
        arg_nodes: &[Node],
        optional_call: bool,
    ) -> Result<Val<'a>, String> {
        if let Node::Var(name) = callee {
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

        let receiver = self.eval(base)?;
        if (*optional || optional_call) && is_null_val(&receiver) {
            return Ok(Val::J(Value::Null));
        }
        let args = self.eval_args(arg_nodes)?;
        self.call_method(receiver, name, args)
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
                "first" => Ok(values.get(0).map(Val::Item).unwrap_or(Val::J(Value::Null))),
                "last" => Ok(values
                    .get(values.len().saturating_sub(1))
                    .map(Val::Item)
                    .unwrap_or(Val::J(Value::Null))),
                _ => Err(format!("unsupported item list method '{name}'")),
            },
            Val::Item(v) => call_json_method(explicit_json(v), name, args).map(Val::J),
            Val::J(v) => call_json_method(v, name, args).map(Val::J),
            Val::NodeMap => Err("$node requires an index before calling methods".into()),
        }
    }
}

fn is_null_val(v: &Val<'_>) -> bool {
    match v {
        Val::J(Value::Null) => true,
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

fn index_json(v: &Value, key: &Value) -> Value {
    match v {
        Value::Array(items) => key
            .as_u64()
            .and_then(|i| items.get(i as usize))
            .cloned()
            .unwrap_or(Value::Null),
        Value::Object(map) => key
            .as_str()
            .and_then(|k| map.get(k))
            .cloned()
            .unwrap_or(Value::Null),
        _ => Value::Null,
    }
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
        _ => return Err(format!("unsupported array method '{name}'")),
    })
}
