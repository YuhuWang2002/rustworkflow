use super::*;
use crate::engine::params::Parameters;

pub(super) fn spec() -> NodeSpec {
    NodeSpec {
        outputs: &["true", "false"],
        ..NodeSpec::new(
            "n8n-nodes-base.if",
            build,
            json!({
                "title":"条件分支","caption":"If","desc":"按条件分流到 True 和 False","version":2.2,"group":"flow",
                "defaults":{"conditions":{"options":{"caseSensitive":true,"typeValidation":"strict","version":2},"conditions":[{"id":"$uuid","leftValue":"={{ $json.value }}","operator":{"type":"number","operation":"gt"},"rightValue":0}],"combinator":"and"},"options":{}},
                "properties":[{"name":"conditions.conditions","label":"判断条件","type":"conditions","required":true},{"name":"conditions.combinator","label":"匹配方式","type":"select","options":[["and","全部符合"],["or","任意符合"]]}]
            }),
        )
    }
}

/// Shared n8n v2 condition grammar, used by `if` and `filter`.
pub(super) struct RuleSet {
    params: Parameters,
    operators: Vec<(String, String)>,
    all: bool,
    case: bool,
    loose: bool,
}

impl RuleSet {
    /// `raw` is the node's `parameters` object (reads `conditions` and legacy flags).
    pub(super) fn parse(raw: &Value) -> Result<Self, String> {
        let c = &raw["conditions"];
        let conditions = c["conditions"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 64)
            .ok_or("expected 1..64 conditions")?;
        let mut values = vec![];
        let mut operators = vec![];
        for rule in conditions {
            let op = rule["operator"]["operation"]
                .as_str()
                .ok_or("missing operation")?;
            let kind = rule["operator"]["type"].as_str().unwrap_or("string");
            if !matches!(kind, "string" | "number" | "boolean" | "array" | "object")
                || !matches!(
                    op,
                    "equals"
                        | "notEquals"
                        | "exists"
                        | "notExists"
                        | "empty"
                        | "notEmpty"
                        | "contains"
                        | "notContains"
                        | "startsWith"
                        | "endsWith"
                        | "true"
                        | "false"
                        | "gt"
                        | "gte"
                        | "lt"
                        | "lte"
                )
            {
                return Err(format!("unsupported condition {kind}.{op}"));
            }
            operators.push((kind.into(), op.into()));
            values.extend([rule["leftValue"].clone(), rule["rightValue"].clone()]);
        }
        let all = match c["combinator"].as_str().unwrap_or("and") {
            "and" => true,
            "or" => false,
            _ => return Err("expected and/or".into()),
        };
        Ok(Self {
            params: Parameters::fields(&values)?,
            operators,
            all,
            case: c["options"]["caseSensitive"] != false,
            loose: c["options"]["typeValidation"] == "loose" || raw["looseTypeValidation"] == true,
        })
    }

    /// One boolean per input item.
    pub(super) fn eval(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Vec<bool>, String> {
        let bound = self.params.bind(ctx, input, false)?;
        let mut result = Vec::with_capacity(input.len());
        for v in bound.iter() {
            let mut yes = self.all;
            for ((kind, op), pair) in self.operators.iter().zip(v.chunks_exact(2)) {
                yes = self.matches(kind, op, &pair[0], &pair[1])?;
                if yes != self.all {
                    break;
                }
            }
            result.push(yes);
        }
        Ok(result)
    }

    fn matches(&self, kind: &str, op: &str, a: &Value, b: &Value) -> Result<bool, String> {
        let empty = a.is_null()
            || a == ""
            || a.as_array().is_some_and(Vec::is_empty)
            || a.as_object().is_some_and(serde_json::Map::is_empty);
        match op {
            "exists" => return Ok(!a.is_null()),
            "notExists" => return Ok(a.is_null()),
            "empty" => return Ok(empty),
            "notEmpty" => return Ok(!empty),
            _ => (),
        }
        let convert = |v: &Value| -> Result<Value, String> {
            let v = if self.loose {
                super::fields::cast(v.clone(), kind)?
            } else {
                v.clone()
            };
            if let Some(s) = v.as_str()
                && !self.case
            {
                return Ok(json!(s.to_lowercase()));
            }
            Ok(v)
        };
        let a = convert(a)?;
        if op == "true" || op == "false" {
            return Ok(a.as_bool().ok_or("expected boolean")? == (op == "true"));
        }
        let b = convert(b)?;
        Ok(match op {
            "equals" => a == b || a.as_f64().is_some_and(|n| Some(n) == b.as_f64()),
            "notEquals" => !(a == b || a.as_f64().is_some_and(|n| Some(n) == b.as_f64())),
            "gt" | "gte" | "lt" | "lte" => {
                let (x, y) = (
                    a.as_f64().ok_or("expected numeric left value")?,
                    b.as_f64().ok_or("expected numeric right value")?,
                );
                match op {
                    "gt" => x > y,
                    "gte" => x >= y,
                    "lt" => x < y,
                    _ => x <= y,
                }
            }
            "contains" | "notContains" if a.is_array() => {
                a.as_array().unwrap().contains(&b) == (op == "contains")
            }
            _ => {
                let (x, y) = (
                    a.as_str().ok_or("expected string")?,
                    b.as_str().ok_or("expected string")?,
                );
                match op {
                    "contains" => x.contains(y),
                    "notContains" => !x.contains(y),
                    "startsWith" => x.starts_with(y),
                    "endsWith" => x.ends_with(y),
                    _ => return Err("unsupported comparison".into()),
                }
            }
        })
    }
}

struct Branch(RuleSet);

fn build(raw: &Value) -> Compiled<'_> {
    Ok(Box::new(Branch(RuleSet::parse(&raw["parameters"])?)))
}

impl Node for Branch {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut rows = vec![vec![], vec![]];
            for (i, yes) in self.0.eval(ctx, input)?.into_iter().enumerate() {
                rows[usize::from(!yes)].push(paired(input[i], i));
            }
            Ok(rows)
        })
    }
}
