//! A small, parsed expression language for bind values. No SQL interpolation or JS runtime.

mod expr;
mod jmespath;

use expr::Expr;
use serde_json::Value;
use std::borrow::Cow;

use super::Context;

const MAX_PARAMETERS: usize = 256;
const MAX_EXPRESSIONS: usize = 1024;
const MAX_TEMPLATE_EXPRESSIONS: usize = 64;
const MAX_EXPRESSION_DEPTH: usize = 64;
const MAX_BATCH_VALUES: usize = 100_000;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;

enum Parameter {
    Literal(Value),
    Expression(Expr),
    Template(Vec<TemplatePart>),
}

enum TemplatePart {
    Text(String),
    Expression(Expr),
}

enum TemplateToken<'a> {
    Text(&'a str),
    Expression(&'a str),
}

pub(super) struct Parameters(Vec<Parameter>);

impl Parameters {
    // A node property resolves to exactly one value. Syntactic SQL-list expansion
    // and runtime array flattening must not move values into later fields.
    pub fn fields(values: &[Value]) -> Result<Self, String> {
        let mut fields = Vec::with_capacity(values.len());
        let mut expression_count = 0;

        for value in values {
            // n8n 里一个值只要以 `=` 开头就是表达式，`{{ }}` 是可选的：
            // `=$json.name` 与 `={{ $json.name }}` 等价。只认 `{{ }}` 会把
            // 纯前缀写法当字面量原样输出，属于静默数据错误。
            if let Some(text) = value
                .as_str()
                .filter(|s| s.contains("{{") || s.trim().starts_with('='))
            {
                let trimmed = text.trim();
                let has_equals = trimmed.starts_with('=');
                let expression_text = trimmed.trim_start_matches('=').trim();

                parse_parameter_text(
                    expression_text,
                    has_equals,
                    &mut fields,
                    &mut expression_count,
                    false,
                )?;
            } else {
                fields.push(Parameter::Literal(value.clone()));
            }
        }

        Ok(Self(fields))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn parse(value: &Value) -> Result<Self, String> {
        let mut params = Vec::new();
        let mut expression_count = 0;

        match value {
            Value::Null => {}
            Value::String(raw) => {
                let trimmed = raw.trim();
                let text = trimmed.trim_start_matches('=').trim();

                if !text.is_empty() {
                    if let Ok(values) = serde_json::from_str::<Vec<Value>>(text) {
                        for item in &values {
                            parse_value(item, &mut params, &mut expression_count)?;
                        }
                    } else {
                        for part in split_list(text)? {
                            let part = part.trim();
                            let has_equals = trimmed.starts_with('=') || part.starts_with('=');
                            let expression_text = part.trim_start_matches('=').trim();

                            parse_parameter_text(
                                expression_text,
                                has_equals,
                                &mut params,
                                &mut expression_count,
                                true,
                            )?;
                        }
                    }
                }
            }
            Value::Array(values) => {
                for item in values {
                    parse_value(item, &mut params, &mut expression_count)?;
                }
            }
            Value::Number(_) | Value::Bool(_) => {
                params.push(Parameter::Literal(value.clone()));
            }
            Value::Object(_) => {
                return Err("queryReplacement must be a string or an array".into());
            }
        }

        if params.len() > MAX_PARAMETERS {
            return Err("more than 256 SQL parameters".into());
        }

        Ok(Self(params))
    }

    pub fn bind(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        empty_as_null: bool,
    ) -> Result<Vec<Vec<Value>>, String> {
        self.bind_with(ctx, input, empty_as_null, false)
    }

    /// SQL 参数位置：缺失字段绑定成 `null` 而不是报错。n8n 把 `undefined` 交给
    /// 驱动、驱动发 NULL，`alwaysOutputData` 补出来的空 item 就是这么用的。
    pub fn bind_lenient(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        empty_as_null: bool,
    ) -> Result<Vec<Vec<Value>>, String> {
        self.bind_with(ctx, input, empty_as_null, true)
    }

    fn bind_with(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        empty_as_null: bool,
        lenient: bool,
    ) -> Result<Vec<Vec<Value>>, String> {
        if input.len().saturating_mul(self.0.len()) > MAX_BATCH_VALUES {
            return Err("more than 100000 parameter values in a batch".into());
        }

        let mut remaining = MAX_RESULT_BYTES;
        let mut batch = Vec::with_capacity(input.len());

        for index in 0..input.len() {
            let mut row = Vec::with_capacity(self.0.len());

            for parameter in &self.0 {
                let value: Cow<'_, Value> = match parameter {
                    Parameter::Literal(value) => Cow::Borrowed(value),
                    Parameter::Expression(expression) => Cow::Owned(if lenient {
                        expression.eval_lenient(ctx, input, index)?
                    } else {
                        expression.eval(ctx, input, index)?
                    }),
                    Parameter::Template(parts) => {
                        let mut rendered = String::new();

                        for part in parts {
                            match part {
                                TemplatePart::Text(text) => rendered.push_str(text),
                                TemplatePart::Expression(expression) => {
                                    append_template_value(
                                        &mut rendered,
                                        &expression.eval(ctx, input, index)?,
                                    );
                                }
                            }
                            if rendered.len() > remaining {
                                return Err("parameter batch exceeds 8 MiB".into());
                            }
                        }
                        Cow::Owned(Value::String(rendered))
                    }
                };

                let encoded_len = value.to_string().len();
                remaining = remaining
                    .checked_sub(encoded_len)
                    .ok_or("parameter batch exceeds 8 MiB")?;

                let bound = if empty_as_null && value.as_str() == Some("") {
                    Value::Null
                } else {
                    value.into_owned()
                };

                row.push(bound);
            }

            batch.push(row);
        }

        Ok(batch)
    }
}

/// A property that must resolve to exactly one `={{ }}` expression. Used by the
/// HTTP node's pagination fields, which take one expression and never a template.
pub(super) struct Single(Expr);

impl Single {
    pub(super) fn parse(value: &Value, field: &str) -> Result<Self, String> {
        let text = value
            .as_str()
            .ok_or_else(|| format!("{field} must be an ={{{{ }}}} expression"))?;
        let mut parameters = Parameters::fields(&[Value::String(text.to_owned())])?;
        if parameters.len() != 1 {
            return Err(format!("{field} must be a single expression"));
        }
        match parameters.0.pop() {
            Some(Parameter::Expression(expression)) => Ok(Self(expression)),
            _ => Err(format!("{field} must be an ={{{{ }}}} expression")),
        }
    }

    pub(super) fn eval(
        &self,
        ctx: &Context<'_>,
        input: &[&Value],
        index: usize,
        extras: &[(&'static str, Value)],
    ) -> Result<Value, String> {
        self.0.eval_with(ctx, input, index, extras)
    }
}

fn parse_value(
    value: &Value,
    params: &mut Vec<Parameter>,
    expression_count: &mut usize,
) -> Result<(), String> {
    if let Some(text) = value.as_str().filter(|s| s.contains("{{")) {
        let trimmed = text.trim();
        let has_equals = trimmed.starts_with('=');
        let expression_text = trimmed.trim_start_matches('=').trim();

        parse_parameter_text(expression_text, has_equals, params, expression_count, true)
    } else {
        params.push(Parameter::Literal(value.clone()));
        Ok(())
    }
}

fn parse_parameter_text(
    text: &str,
    has_equals: bool,
    params: &mut Vec<Parameter>,
    expression_count: &mut usize,
    expand_list_syntax: bool,
) -> Result<(), String> {
    let tokens = scan_template(text)?;
    let count = tokens
        .iter()
        .filter(|token| matches!(token, TemplateToken::Expression(_)))
        .count();

    if count == 0 {
        if text.contains("{{") || text.contains("}}") {
            return Err("use one expression per query parameter".into());
        }

        // 以 `=` 开头、没有 `{{ }}`：整段就是一个表达式（n8n 的纯前缀写法）。
        if has_equals {
            count_expression(expression_count)?;
            check_expression_depth(text)?;
            let parsed = Expr::parse(text).map_err(|e| {
                format!("'=' 前缀按表达式解析，但这不像是表达式：{e}（要字面量 '=' 请写成 ={{{{ '=...' }}}}）")
            })?;
            params.push(Parameter::Expression(parsed));
            return Ok(());
        }

        params.push(Parameter::Literal(Value::String(text.to_owned())));
        return Ok(());
    }

    let single_expression = count == 1
        && tokens.iter().all(|token| match token {
            TemplateToken::Text(text) => text.trim().is_empty(),
            TemplateToken::Expression(_) => true,
        });

    if single_expression {
        let expression = tokens
            .iter()
            .find_map(|token| match token {
                TemplateToken::Expression(expression) => Some(expression.trim()),
                TemplateToken::Text(_) => None,
            })
            .unwrap();

        if expand_list_syntax
            && let Some(list) = expression
                .strip_prefix('[')
                .and_then(|list| list.strip_suffix(']'))
        {
            for item in split_list(list)? {
                count_expression(expression_count)?;
                check_expression_depth(item)?;
                let parsed = Expr::parse(item.trim())
                    .map_err(|e| format!("unsupported query parameter expression: {e}"))?;
                params.push(Parameter::Expression(parsed));
            }
            return Ok(());
        }

        count_expression(expression_count)?;
        check_expression_depth(expression)?;
        let parsed = Expr::parse(expression)
            .map_err(|e| format!("unsupported query parameter expression: {e}"))?;
        params.push(Parameter::Expression(parsed));
        return Ok(());
    }

    if !has_equals {
        return Err("use one expression per query parameter".into());
    }

    if count > MAX_TEMPLATE_EXPRESSIONS {
        return Err("more than 64 expressions in one template".into());
    }

    let mut template = Vec::with_capacity(tokens.len());

    for token in tokens {
        match token {
            TemplateToken::Text(text) if !text.is_empty() => {
                template.push(TemplatePart::Text(text.to_owned()));
            }
            TemplateToken::Text(_) => {}
            TemplateToken::Expression(expression) => {
                count_expression(expression_count)?;
                check_expression_depth(expression)?;
                let parsed = Expr::parse(expression.trim())
                    .map_err(|e| format!("unsupported query parameter expression: {e}"))?;
                template.push(TemplatePart::Expression(parsed));
            }
        }
    }

    params.push(Parameter::Template(template));
    Ok(())
}

fn count_expression(expression_count: &mut usize) -> Result<(), String> {
    *expression_count += 1;
    if *expression_count > MAX_EXPRESSIONS {
        return Err("more than 1024 query expressions".into());
    }
    Ok(())
}

fn check_expression_depth(expression: &str) -> Result<(), String> {
    let mut bracket_depth = 0usize;
    let mut access_depth = 0usize;
    let mut quote = None;
    let mut escaped = false;

    for c in expression.chars() {
        if let Some(quote_char) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == quote_char {
                quote = None;
            }
            continue;
        }

        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => {
                bracket_depth += 1;
                if bracket_depth > MAX_EXPRESSION_DEPTH {
                    return Err("expression nesting is too deep".into());
                }
            }
            ')' | ']' | '}' => bracket_depth = bracket_depth.saturating_sub(1),
            '.' => {
                access_depth += 1;
                if access_depth > MAX_EXPRESSION_DEPTH {
                    return Err("expression path is too deep".into());
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn scan_template(text: &str) -> Result<Vec<TemplateToken<'_>>, String> {
    let mut tokens = Vec::new();
    let mut text_start = 0;
    let mut index = 0;

    while index < text.len() {
        if text[index..].starts_with("{{") {
            if text_start < index {
                tokens.push(TemplateToken::Text(&text[text_start..index]));
            }

            index += 2;
            let expression_start = index;
            let mut brace_depth = 0usize;
            let mut quote = None;
            let mut escaped = false;
            let mut closed = false;

            while index < text.len() {
                let c = text[index..].chars().next().unwrap();

                if let Some(quote_char) = quote {
                    if escaped {
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == quote_char {
                        quote = None;
                    }

                    index += c.len_utf8();
                    continue;
                }

                match c {
                    '"' | '\'' => quote = Some(c),
                    '{' => brace_depth += 1,
                    '}' => {
                        if brace_depth > 0 {
                            brace_depth -= 1;
                        } else if text[index..].starts_with("}}") {
                            tokens.push(TemplateToken::Expression(
                                text[expression_start..index].trim(),
                            ));
                            index += 2;
                            text_start = index;
                            closed = true;
                            break;
                        }
                    }
                    _ => {}
                }

                index += c.len_utf8();
            }

            if !closed {
                return Err("unbalanced query parameters".into());
            }
        } else if text[index..].starts_with("}}") {
            return Err("use one expression per query parameter".into());
        } else {
            index += text[index..].chars().next().unwrap().len_utf8();
        }
    }

    if text_start < text.len() {
        tokens.push(TemplateToken::Text(&text[text_start..]));
    }

    Ok(tokens)
}

fn append_template_value(output: &mut String, value: &Value) {
    match value {
        Value::String(text) => output.push_str(text),
        Value::Null => {}
        other => output.push_str(&other.to_string()),
    }
}

// Split the template itself, never evaluated data. Commas in inputs are ordinary data.
fn split_list(text: &str) -> Result<Vec<&str>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut brackets = Vec::new();
    let mut leading_space = true;
    for (index, c) in text.char_indices() {
        if let Some(quote_char) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == quote_char {
                quote = None;
            }
            continue;
        }

        match c {
            '"' | '\'' if !brackets.is_empty() || leading_space => quote = Some(c),
            '(' => brackets.push(')'),
            '[' => brackets.push(']'),
            '{' => brackets.push('}'),
            ')' | ']' | '}' => {
                if brackets.pop() != Some(c) {
                    return Err("unbalanced query parameters".into());
                }
            }
            ',' if brackets.is_empty() => {
                if parts.len() == MAX_PARAMETERS - 1 {
                    return Err("more than 256 SQL parameters".into());
                }

                parts.push(text[start..index].trim());
                start = index + 1;
                leading_space = true;
                continue;
            }
            _ => {}
        }

        leading_space &= c.is_whitespace();
    }

    if quote.is_some() || !brackets.is_empty() {
        return Err("unbalanced query parameters".into());
    }

    parts.push(text[start..].trim());
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mixed_equals_template_is_one_parameter() {
        let parameters =
            Parameters::parse(&json!("=prefix-{{ $json.id }}-{{ $json.name }}")).unwrap();

        assert_eq!(parameters.len(), 1);
        assert!(matches!(parameters.0[0], Parameter::Template(_)));
    }

    #[test]
    fn bare_mixed_template_suffix_is_rejected() {
        assert!(Parameters::parse(&json!("prefix-{{ $json.id }}")).is_err());
        assert!(Parameters::parse(&json!("{{ $json.id }}-suffix")).is_err());
    }

    #[test]
    fn pure_expression_remains_one_typed_parameter() {
        let parameters = Parameters::parse(&json!("={{ $json.id }}")).unwrap();

        assert_eq!(parameters.len(), 1);
        assert!(matches!(parameters.0[0], Parameter::Expression(_)));
    }

    #[test]
    fn plain_equals_prefix_without_braces_is_an_expression() {
        for text in ["=$json.name", "=$json.price * $json.qty", "= $json.name"] {
            let parameters = Parameters::fields(&[json!(text)]).unwrap();
            assert_eq!(parameters.len(), 1, "{text}");
            assert!(
                matches!(parameters.0[0], Parameter::Expression(_)),
                "{text} 应按表达式解析"
            );
        }

        // 前面没有 `=` 的纯文本仍是字面量
        let literal = Parameters::fields(&[json!("plain text")]).unwrap();
        assert!(matches!(literal.0[0], Parameter::Literal(_)));

        // `=` 后面不是表达式就报错，而不是把 `=` 悄悄删掉当文本
        let bad = match Parameters::fields(&[json!("=hello")]) {
            Ok(_) => panic!("=hello 不该被当成字面量"),
            Err(e) => e,
        };
        assert!(bad.contains("表达式"), "{bad}");
    }

    #[test]
    fn sql_list_syntax_expands_in_query_mode() {
        let parameters = Parameters::parse(&json!("={{ [$json.a, $json.b] }}")).unwrap();

        assert_eq!(parameters.len(), 2);
        assert!(matches!(parameters.0[0], Parameter::Expression(_)));
        assert!(matches!(parameters.0[1], Parameter::Expression(_)));
    }

    #[test]
    fn field_mode_does_not_expand_syntactic_list() {
        let parameters = Parameters::fields(&[json!("={{ [1, 2, 3] }}")]).unwrap();

        assert_eq!(parameters.len(), 1);
        assert!(matches!(parameters.0[0], Parameter::Expression(_)));
    }

    #[test]
    fn commas_inside_nested_quotes_do_not_split() {
        let parameters = Parameters::parse(&json!(r#"={{ $json["a,b"] }},{{ $json.c }}"#)).unwrap();

        assert_eq!(parameters.len(), 2);
    }

    #[test]
    fn commas_inside_nested_brackets_do_not_split() {
        let parameters = Parameters::parse(&json!("={{ [$json.a, {\"b\": $json.c}] }}")).unwrap();

        assert_eq!(parameters.len(), 2);
    }

    #[test]
    fn multiple_top_level_templates_are_separate_parameters() {
        let parameters =
            Parameters::parse(&json!("={{ $json.a }},=prefix-{{ $json.b }}-suffix")).unwrap();

        assert_eq!(parameters.len(), 2);
        assert!(matches!(parameters.0[1], Parameter::Template(_)));
    }
}
