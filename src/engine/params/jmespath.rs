//! A bounded JMESPath subset for `$jmespath(data, "query")`.
//!
//! Supported: identifiers, `"quoted keys"`, `.`-chains, `[n]`, `[-n]`, `[a:b:c]`
//! slices, `[*]` and `.*` projections, `[]` flatten, `[?cond]` filters, `|` pipes,
//! `&&`/`||`/`!`, comparisons, `` `json` `` literals, `@`, parentheses, and the
//! functions listed in `FUNCTIONS`.
//!
//! Deliberately not supported: expression references (`&expr`) and therefore
//! `sort_by`/`max_by`/`min_by`, multiselect hashes `{a: b}`, and multiselect
//! lists `[a, b]` — they need a richer grammar than the rest of the engine uses.

use serde_json::{Map, Value, json};

const MAX_QUERY_LEN: usize = 1024;
const MAX_STEPS: usize = 64;
const MAX_DEPTH: u32 = 32;

pub(super) fn query(data: &Value, expression: &str) -> Result<Value, String> {
    let text = expression.trim();
    if text.is_empty() {
        return Err("$jmespath needs a query".into());
    }
    if text.len() > MAX_QUERY_LEN {
        return Err("$jmespath query is too long".into());
    }
    let mut parser = Parser {
        src: text.as_bytes(),
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_pipe()?;
    parser.skip_ws();
    if parser.pos != parser.src.len() {
        return Err(format!(
            "$jmespath: unexpected '{}' at byte {}",
            parser.src[parser.pos] as char, parser.pos
        ));
    }
    eval(&expr, data)
}

#[derive(Debug, Clone)]
enum Expr {
    Identity,
    Chain(Vec<Link>),
    Pipe(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Compare(&'static str, Box<Expr>, Box<Expr>),
    Lit(Value),
    Fun(String, Vec<Expr>),
}

#[derive(Debug, Clone)]
enum Link {
    Field(String),
    Index(i64),
    Slice(Option<i64>, Option<i64>, Option<i64>),
    Wildcard,
    Flatten,
    Filter(Box<Expr>),
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: u32,
}

impl Parser<'_> {
    fn parse_pipe(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("$jmespath query is too deeply nested".into());
        }
        let mut left = self.parse_or()?;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'|') && self.src.get(self.pos + 1) != Some(&b'|') {
                self.pos += 1;
                let right = self.parse_or()?;
                left = Expr::Pipe(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        self.depth -= 1;
        Ok(left)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        loop {
            self.skip_ws();
            if self.starts(b"||") {
                self.pos += 2;
                let right = self.parse_and()?;
                left = Expr::Or(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        loop {
            self.skip_ws();
            if self.starts(b"&&") {
                self.pos += 2;
                let right = self.parse_not()?;
                left = Expr::And(Box::new(left), Box::new(right));
            } else {
                break;
            }
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        self.skip_ws();
        if self.peek() == Some(b'!') && !self.starts(b"!=") {
            self.pos += 1;
            return Ok(Expr::Not(Box::new(self.parse_not()?)));
        }
        self.parse_compare()
    }

    fn parse_compare(&mut self) -> Result<Expr, String> {
        let left = self.parse_chain()?;
        self.skip_ws();
        for (token, op) in [
            ("==", "=="),
            ("!=", "!="),
            ("<=", "<="),
            (">=", ">="),
            ("<", "<"),
            (">", ">"),
        ] {
            if self.starts(token.as_bytes()) {
                // `!=` must not swallow the `!` of a negation; handled by parse_not.
                self.pos += token.len();
                let right = self.parse_chain()?;
                return Ok(Expr::Compare(op, Box::new(left), Box::new(right)));
            }
        }
        Ok(left)
    }

    fn parse_chain(&mut self) -> Result<Expr, String> {
        self.skip_ws();
        let mut steps = Vec::new();
        let mut head = match self.peek() {
            Some(b'@') => {
                self.pos += 1;
                Expr::Identity
            }
            Some(b'(') => {
                self.pos += 1;
                let inner = self.parse_pipe()?;
                self.skip_ws();
                if !self.consume(b')') {
                    return Err("$jmespath: missing ')'".into());
                }
                inner
            }
            Some(b'`') => Expr::Lit(self.backtick_json()?),
            // A leading bracket applies to the current node: `[0]`, `[?c]`, `[]`.
            Some(b'[') => Expr::Identity,
            Some(b'\'') => Expr::Lit(Value::String(self.raw_string()?)),
            Some(b'"') => {
                let name = self.quoted()?;
                Expr::Chain(vec![Link::Field(name)])
            }
            Some(c) if is_ident_start(c) => {
                let name = self.ident();
                self.skip_ws();
                if self.peek() == Some(b'(') {
                    return self.parse_call(name);
                }
                match name.as_str() {
                    "true" => Expr::Lit(Value::Bool(true)),
                    "false" => Expr::Lit(Value::Bool(false)),
                    "null" => Expr::Lit(Value::Null),
                    _ => Expr::Chain(vec![Link::Field(name)]),
                }
            }
            Some(_) => return Err("$jmespath: unexpected character".into()),
            None => return Ok(Expr::Identity),
        };

        loop {
            match self.peek() {
                Some(b'.') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'*') {
                        self.pos += 1;
                        steps.push(Link::Wildcard);
                        continue;
                    }
                    let name = match self.peek() {
                        Some(b'"') => self.quoted()?,
                        Some(c) if is_ident_start(c) => self.ident(),
                        _ => return Err("$jmespath: expected a field after '.'".into()),
                    };
                    steps.push(Link::Field(name));
                }
                Some(b'[') => {
                    self.pos += 1;
                    steps.push(self.parse_bracket()?);
                }
                _ => break,
            }
            if steps.len() > MAX_STEPS {
                return Err("$jmespath query has too many steps".into());
            }
        }

        if steps.is_empty() {
            return Ok(head);
        }
        match &mut head {
            Expr::Chain(existing) => existing.extend(steps),
            Expr::Identity => head = Expr::Chain(steps),
            _ => {
                // `(expr).a` / `lit.a`: keep the shape by piping through a chain.
                head = Expr::Pipe(Box::new(head), Box::new(Expr::Chain(steps)));
            }
        }
        Ok(head)
    }

    fn parse_bracket(&mut self) -> Result<Link, String> {
        self.skip_ws();
        match self.peek() {
            Some(b']') => {
                self.pos += 1;
                Ok(Link::Flatten)
            }
            Some(b'*') => {
                self.pos += 1;
                self.skip_ws();
                if !self.consume(b']') {
                    return Err("$jmespath: expected ']' after '*'".into());
                }
                Ok(Link::Wildcard)
            }
            Some(b'?') => {
                self.pos += 1;
                let cond = self.parse_pipe()?;
                self.skip_ws();
                if !self.consume(b']') {
                    return Err("$jmespath: expected ']' after a filter".into());
                }
                Ok(Link::Filter(Box::new(cond)))
            }
            _ => {
                let mut bounds: [Option<i64>; 3] = [None, None, None];
                let mut slot = 0;
                let mut sliced = false;
                loop {
                    self.skip_ws();
                    match self.peek() {
                        Some(b':') => {
                            if !sliced {
                                sliced = true;
                            }
                            slot += 1;
                            if slot > 2 {
                                return Err("$jmespath: slice takes at most three parts".into());
                            }
                            self.pos += 1;
                        }
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        Some(c) if c == b'-' || c.is_ascii_digit() => {
                            let n = self.integer()?;
                            bounds[slot] = Some(n);
                        }
                        _ => return Err("$jmespath: invalid index expression".into()),
                    }
                }
                if sliced {
                    Ok(Link::Slice(bounds[0], bounds[1], bounds[2]))
                } else {
                    match bounds[0] {
                        Some(n) => Ok(Link::Index(n)),
                        None => Err("$jmespath: empty index".into()),
                    }
                }
            }
        }
    }

    fn parse_call(&mut self, name: String) -> Result<Expr, String> {
        if !FUNCTIONS.contains(&name.as_str()) {
            return Err(format!("$jmespath: unknown function '{name}'"));
        }
        self.pos += 1; // '('
        let mut args = Vec::new();
        loop {
            self.skip_ws();
            if self.consume(b')') {
                break;
            }
            if self.peek() == Some(b'&') {
                return Err("$jmespath: expression references (&) are not supported".into());
            }
            args.push(self.parse_pipe()?);
            self.skip_ws();
            if self.consume(b',') {
                continue;
            }
            if self.consume(b')') {
                break;
            }
            return Err("$jmespath: expected ',' or ')' in a function call".into());
        }
        Ok(Expr::Fun(name, args))
    }

    fn integer(&mut self) -> Result<i64, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        std::str::from_utf8(&self.src[start..self.pos])
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(|| "$jmespath: invalid number".to_string())
    }

    fn backtick_json(&mut self) -> Result<Value, String> {
        self.pos += 1;
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == b'`' {
                break;
            }
            self.pos += 1;
        }
        if self.peek() != Some(b'`') {
            return Err("$jmespath: unterminated `literal`".into());
        }
        let raw = std::str::from_utf8(&self.src[start..self.pos])
            .map_err(|_| "$jmespath: literal is not utf8")?
            .trim();
        self.pos += 1;
        if raw.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(raw)
            .or_else(|_| Ok::<Value, serde_json::Error>(json!(raw)))
            .map_err(|_| "$jmespath: invalid `literal`".into())
    }

    /// JMESPath raw string literal: `'text'`, only `\'` and `\\` are escapes.
    fn raw_string(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut escaped = false;
        while let Some(c) = self.peek() {
            self.pos += 1;
            if escaped {
                out.push(match c {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    other => other as char,
                });
                escaped = false;
                continue;
            }
            match c {
                b'\\' => escaped = true,
                b'\'' => return Ok(out),
                other => out.push(other as char),
            }
        }
        Err("$jmespath: unterminated raw string".into())
    }

    fn quoted(&mut self) -> Result<String, String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut escaped = false;
        while let Some(c) = self.peek() {
            self.pos += 1;
            if escaped {
                out.push(match c {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    other => other as char,
                });
                escaped = false;
                continue;
            }
            match c {
                b'\\' => escaped = true,
                b'"' => return Ok(out),
                other => out.push(other as char),
            }
        }
        Err("$jmespath: unterminated quoted identifier".into())
    }

    fn ident(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(is_ident_char) {
            self.pos += 1;
        }
        String::from_utf8_lossy(&self.src[start..self.pos]).into_owned()
    }

    fn starts(&self, token: &[u8]) -> bool {
        self.src[self.pos..].starts_with(token)
    }
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }
    fn consume(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            return true;
        }
        false
    }
    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}
fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

const FUNCTIONS: [&str; 18] = [
    "length",
    "keys",
    "values",
    "type",
    "sort",
    "reverse",
    "max",
    "min",
    "sum",
    "avg",
    "contains",
    "starts_with",
    "ends_with",
    "to_string",
    "to_number",
    "join",
    "merge",
    "not_null",
];

fn eval(expr: &Expr, current: &Value) -> Result<Value, String> {
    Ok(match expr {
        Expr::Identity => current.clone(),
        Expr::Lit(v) => v.clone(),
        Expr::Chain(steps) => walk(steps, current, 0)?,
        Expr::Pipe(left, right) => {
            let mid = eval(left, current)?;
            eval(right, &mid)?
        }
        Expr::Or(a, b) => {
            let left = eval(a, current)?;
            if is_false(&left) {
                eval(b, current)?
            } else {
                left
            }
        }
        Expr::And(a, b) => {
            let left = eval(a, current)?;
            if is_false(&left) {
                left
            } else {
                eval(b, current)?
            }
        }
        Expr::Not(inner) => Value::Bool(is_false(&eval(inner, current)?)),
        Expr::Compare(op, a, b) => compare(op, &eval(a, current)?, &eval(b, current)?)?,
        Expr::Fun(name, args) => call(name, args, current)?,
    })
}

fn is_false(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn compare(op: &str, a: &Value, b: &Value) -> Result<Value, String> {
    Ok(match op {
        "==" => Value::Bool(a == b),
        "!=" => Value::Bool(a != b),
        _ => {
            let ordering = match (a, b) {
                (Value::Number(x), Value::Number(y)) => x.as_f64().partial_cmp(&y.as_f64()),
                (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
                _ => None,
            };
            let Some(ordering) = ordering else {
                return Ok(Value::Null);
            };
            Value::Bool(match op {
                "<" => ordering.is_lt(),
                "<=" => ordering.is_le(),
                ">" => ordering.is_gt(),
                ">=" => ordering.is_ge(),
                _ => return Err(format!("$jmespath: unknown comparison '{op}'")),
            })
        }
    })
}

fn walk(steps: &[Link], current: &Value, depth: u32) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("$jmespath: evaluation is too deep".into());
    }
    let Some((first, rest)) = steps.split_first() else {
        return Ok(current.clone());
    };
    match first {
        Link::Field(name) => {
            let next = match current {
                Value::Object(map) => map.get(name).cloned().unwrap_or(Value::Null),
                _ => Value::Null,
            };
            walk(rest, &next, depth + 1)
        }
        Link::Index(index) => {
            let next = match current {
                Value::Array(items) => {
                    let len = items.len() as i64;
                    let idx = if *index < 0 { len + index } else { *index };
                    items
                        .get(usize::try_from(idx).unwrap_or(usize::MAX))
                        .cloned()
                        .unwrap_or(Value::Null)
                }
                _ => Value::Null,
            };
            walk(rest, &next, depth + 1)
        }
        Link::Slice(start, stop, step) => {
            let Value::Array(items) = current else {
                return Ok(Value::Null);
            };
            let step = step.unwrap_or(1);
            if step == 0 {
                return Err("$jmespath: slice step cannot be 0".into());
            }
            let len = items.len() as i64;
            let norm = |v: Option<i64>, default: i64| -> i64 {
                match v {
                    None => default,
                    Some(n) if n < 0 => (len + n).clamp(0, len),
                    Some(n) => n.clamp(0, len),
                }
            };
            let begin = norm(*start, if step > 0 { 0 } else { len - 1 });
            let end = norm(*stop, if step > 0 { len } else { -1 });
            let mut picked = Vec::new();
            let mut i = begin;
            while (step > 0 && i < end) || (step < 0 && i > end) {
                if let Some(v) = items.get(usize::try_from(i).unwrap_or(usize::MAX)) {
                    picked.push(v.clone());
                }
                i += step;
                if picked.len() > items.len() {
                    break;
                }
            }
            walk(rest, &Value::Array(picked), depth + 1)
        }
        Link::Wildcard | Link::Flatten | Link::Filter(_) => {
            let collected = match first {
                Link::Wildcard => match current {
                    Value::Array(_) => current.clone(),
                    Value::Object(map) => Value::Array(map.values().cloned().collect()),
                    _ => return Ok(Value::Null),
                },
                Link::Flatten => {
                    let Value::Array(items) = current else {
                        return Ok(Value::Null);
                    };
                    let mut flat = Vec::new();
                    for item in items {
                        match item {
                            Value::Array(inner) => flat.extend(inner.clone()),
                            other => flat.push(other.clone()),
                        }
                    }
                    Value::Array(flat)
                }
                Link::Filter(cond) => {
                    let Value::Array(items) = current else {
                        return Ok(Value::Null);
                    };
                    let mut kept = Vec::new();
                    for item in items {
                        if !is_false(&eval(cond, item)?) {
                            kept.push(item.clone());
                        }
                    }
                    Value::Array(kept)
                }
                _ => unreachable!(),
            };
            let Value::Array(items) = collected else {
                return Ok(Value::Null);
            };
            // JMESPath: a flatten anywhere in the projection tail splices the
            // per-item arrays into the parent result instead of nesting them.
            let splice = rest.iter().any(|l| matches!(l, Link::Flatten));
            let mut out = Vec::new();
            for item in &items {
                let value = walk(rest, item, depth + 1)?;
                if value.is_null() {
                    continue;
                }
                match (splice, value) {
                    (true, Value::Array(inner)) => out.extend(inner),
                    (_, value) => out.push(value),
                }
            }
            if rest.is_empty() {
                Ok(Value::Array(items))
            } else {
                Ok(Value::Array(out))
            }
        }
    }
}

fn call(name: &str, args: &[Expr], current: &Value) -> Result<Value, String> {
    let arity = |min: usize, max: usize| -> Result<(), String> {
        if args.len() < min || args.len() > max {
            Err(format!(
                "$jmespath {name}() takes {min}..={max} arguments, got {}",
                args.len()
            ))
        } else {
            Ok(())
        }
    };
    Ok(match name {
        "length" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            match &v {
                Value::Array(a) => json!(a.len()),
                Value::Object(o) => json!(o.len()),
                Value::String(s) => json!(s.chars().count()),
                _ => return Err("$jmespath length() needs an array, object or string".into()),
            }
        }
        "keys" | "values" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            match v {
                Value::Object(map) if name == "keys" => {
                    Value::Array(map.keys().map(|k| json!(k)).collect())
                }
                Value::Object(map) => Value::Array(map.into_values().collect()),
                _ => return Err(format!("$jmespath {name}() needs an object")),
            }
        }
        "type" => {
            arity(1, 1)?;
            json!(match eval(&args[0], current)? {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            })
        }
        "sort" | "reverse" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            match v {
                Value::Array(mut items) => {
                    if name == "sort" {
                        sort_values(&mut items)?;
                    } else {
                        items.reverse();
                    }
                    Value::Array(items)
                }
                Value::String(s) if name == "reverse" => Value::String(s.chars().rev().collect()),
                _ => return Err(format!("$jmespath {name}() needs an array")),
            }
        }
        "max" | "min" | "sum" | "avg" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            let Value::Array(items) = v else {
                return Err(format!("$jmespath {name}() needs an array"));
            };
            if name == "sum" || name == "avg" {
                let mut total = 0.0;
                for item in &items {
                    total += item
                        .as_f64()
                        .ok_or_else(|| format!("$jmespath {name}() needs numbers"))?;
                }
                if name == "sum" {
                    number(total)?
                } else if items.is_empty() {
                    Value::Null
                } else {
                    number(total / items.len() as f64)?
                }
            } else if items.is_empty() {
                Value::Null
            } else {
                let mut sorted = items.clone();
                sort_values(&mut sorted)?;
                if name == "max" {
                    sorted.pop().unwrap_or(Value::Null)
                } else {
                    sorted.into_iter().next().unwrap_or(Value::Null)
                }
            }
        }
        "contains" => {
            arity(2, 2)?;
            let haystack = eval(&args[0], current)?;
            let needle = eval(&args[1], current)?;
            match haystack {
                Value::String(s) => {
                    let Some(needle) = needle.as_str() else {
                        return Err("$jmespath contains() needs a string needle".into());
                    };
                    Value::Bool(s.contains(needle))
                }
                Value::Array(items) => Value::Bool(items.contains(&needle)),
                _ => return Err("$jmespath contains() needs a string or array".into()),
            }
        }
        "starts_with" | "ends_with" => {
            arity(2, 2)?;
            let haystack = eval(&args[0], current)?;
            let needle = eval(&args[1], current)?;
            let (Some(haystack), Some(needle)) = (haystack.as_str(), needle.as_str()) else {
                return Err(format!("$jmespath {name}() needs two strings"));
            };
            Value::Bool(if name == "starts_with" {
                haystack.starts_with(needle)
            } else {
                haystack.ends_with(needle)
            })
        }
        "to_string" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            json!(match v {
                Value::String(s) => s,
                other => other.to_string(),
            })
        }
        "to_number" => {
            arity(1, 1)?;
            let v = eval(&args[0], current)?;
            match v {
                Value::Number(n) => Value::Number(n),
                Value::String(s) => match s.trim().parse::<f64>() {
                    Ok(n) => number(n)?,
                    Err(_) => Value::Null,
                },
                _ => Value::Null,
            }
        }
        "join" => {
            arity(2, 2)?;
            let sep = eval(&args[0], current)?;
            let Some(sep) = sep.as_str() else {
                return Err("$jmespath join() needs a string separator".into());
            };
            let list = eval(&args[1], current)?;
            let Value::Array(items) = list else {
                return Err("$jmespath join() needs an array".into());
            };
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) => parts.push(s),
                    other => return Err(format!("$jmespath join() needs strings, got {other}")),
                }
            }
            json!(parts.join(sep))
        }
        "merge" => {
            arity(1, 8)?;
            let mut merged = Map::new();
            for arg in args {
                let v = eval(arg, current)?;
                let Value::Object(map) = v else {
                    return Err("$jmespath merge() needs objects".into());
                };
                merged.extend(map);
            }
            Value::Object(merged)
        }
        "not_null" => {
            arity(1, 8)?;
            let mut result = Value::Null;
            for arg in args {
                let v = eval(arg, current)?;
                if !v.is_null() {
                    result = v;
                    break;
                }
            }
            result
        }
        other => return Err(format!("$jmespath: unknown function '{other}'")),
    })
}

fn number(n: f64) -> Result<Value, String> {
    if !n.is_finite() {
        return Err("$jmespath: numeric result is not finite".into());
    }
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Ok(json!(n as i64))
    } else {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .ok_or_else(|| "$jmespath: invalid number".to_string())
    }
}

fn sort_values(items: &mut [Value]) -> Result<(), String> {
    if items.iter().all(Value::is_string) {
        items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        return Ok(());
    }
    if items.iter().all(Value::is_number) {
        items.sort_by(|a, b| {
            a.as_f64()
                .unwrap_or(f64::NAN)
                .partial_cmp(&b.as_f64().unwrap_or(f64::NAN))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        return Ok(());
    }
    Err("$jmespath sort() needs all strings or all numbers".into())
}

#[cfg(test)]
mod tests {
    use super::query;
    use serde_json::json;

    fn q(data: serde_json::Value, expr: &str) -> serde_json::Value {
        query(&data, expr).unwrap()
    }

    #[test]
    fn fields_indexes_and_slices() {
        let data = json!({"a":{"b":[10,20,30,40]},"k-1":"v"});
        assert_eq!(q(data.clone(), "a.b[0]"), json!(10));
        assert_eq!(q(data.clone(), "a.b[-1]"), json!(40));
        assert_eq!(q(data.clone(), "a.b[1:3]"), json!([20, 30]));
        assert_eq!(q(data.clone(), "a.b[::-1]"), json!([40, 30, 20, 10]));
        assert_eq!(q(data.clone(), "\"k-1\""), json!("v"));
        assert_eq!(q(data.clone(), "missing.deep"), json!(null));
    }

    #[test]
    fn projections_filters_and_pipes() {
        let data = json!({"items":[
            {"sku":"a","qty":2,"tags":["x","y"]},
            {"sku":"b","qty":0,"tags":["z"]},
            {"sku":"c","qty":5,"tags":[]}
        ]});
        assert_eq!(q(data.clone(), "items[*].sku"), json!(["a", "b", "c"]));
        assert_eq!(q(data.clone(), "items[?qty > `1`].sku"), json!(["a", "c"]));
        assert_eq!(q(data.clone(), "items[].tags[]"), json!(["x", "y", "z"]));
        assert_eq!(q(data.clone(), "items[*].tags | [0]"), json!(["x", "y"]));
        assert_eq!(q(data.clone(), "length(items)"), json!(3));
        assert_eq!(q(data.clone(), "sum(items[*].qty)"), json!(7));
        assert_eq!(q(data.clone(), "avg(items[*].qty)"), json!(7.0 / 3.0));
        assert_eq!(q(data.clone(), "max(items[*].qty)"), json!(5));
        assert_eq!(
            q(data.clone(), "items[?qty > `1` && sku != 'b'] | length(@)"),
            json!(2)
        );
        assert_eq!(
            q(data.clone(), "keys(items[0])"),
            json!(["qty", "sku", "tags"])
        );
        assert_eq!(q(data.clone(), "join('-', items[*].sku)"), json!("a-b-c"));
        assert_eq!(q(data.clone(), "contains(items[*].sku, 'b')"), json!(true));
    }

    #[test]
    fn literals_functions_and_errors() {
        let data = json!({"a":{"x":1},"b":{"y":2},"s":"hello"});
        assert_eq!(q(data.clone(), "merge(a, b)"), json!({"x":1,"y":2}));
        assert_eq!(q(data.clone(), "not_null(a.zz, b.y)"), json!(2));
        assert_eq!(q(data.clone(), "type(s)"), json!("string"));
        assert_eq!(q(data.clone(), "starts_with(s, 'he')"), json!(true));
        assert_eq!(q(data.clone(), "to_number('42')"), json!(42));
        assert_eq!(q(data.clone(), "sort(`[3,1,2]`)"), json!([1, 2, 3]));
        assert!(query(&data, "sort_by(a, &x)").is_err());
        assert!(query(&data, "unknown_fn(1)").is_err());
        assert!(query(&data, "a[").is_err());
        assert!(query(&data, "a.b.c(").is_err());
    }
}
