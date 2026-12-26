use super::*;
use crate::engine::params::Parameters;

pub(super) fn spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.set",
        build,
        json!({
            "title":"编辑字段","caption":"Edit Fields (Set)","desc":"映射、转换或新增字段","version":3.4,"group":"transform",
            "defaults":{"mode":"manual","assignments":{"assignments":[{"id":"$uuid","name":"value","value":"={{ $json.value }}","type":"string"}]},"includeOtherFields":false,"options":{}},
            "properties":[{"name":"mode","type":"select","label":"编辑方式","options":[["manual","逐个字段"],["raw","JSON 对象"]]},
            {"name":"assignments.assignments","label":"字段映射","type":"assignments","required":true,"show":{"mode":"manual"}},
            {"name":"jsonOutput","type":"code","label":"输出对象","show":{"mode":"raw"},"default":"{}","help":"填写 JSON 对象或 ={{ $json }}。"},
            {"name":"includeOtherFields","type":"boolean","label":"保留其他输入字段"}]
        }),
    )
}
struct Fields {
    names: Vec<(String, String)>,
    values: Parameters,
    keep: bool,
    dots: bool,
}
fn build(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    if p["mode"] == "raw" {
        let v = match p["jsonOutput"].as_str() {
            Some(s) if !s.trim_start().starts_with('=') => {
                serde_json::from_str(s).map_err(|_| "expected a JSON object or expression")?
            }
            _ => p["jsonOutput"].clone(),
        };
        if !v.is_object() && !v.is_string() {
            return Err("expected jsonOutput object".into());
        }
        return Ok(Box::new(Fields {
            names: vec![],
            values: Parameters::fields(&[v])?,
            keep: p["includeOtherFields"] == true,
            dots: false,
        }));
    }
    if p.get("mode").is_some_and(|m| m != "manual") {
        return Err("expected manual or raw mapping".into());
    }
    // n8n < 1.0 导出的「编辑字段」是 `fields.values[]` + `stringValue` 这类带类型后缀的键。
    // n8n 自己靠节点版本迁移在加载时转换；这里直接认，老模板才能原样导入。
    if p.get("assignments").is_none() && p["fields"]["values"].is_array() {
        return legacy_set(p);
    }
    let flat = p["assignments"].is_array();
    let list = if flat {
        &p["assignments"]
    } else {
        &p["assignments"]["assignments"]
    };
    let list = list
        .as_array()
        .filter(|l| !l.is_empty() && l.len() <= 128)
        .ok_or("expected 1..128 assignments")?;
    let mut names = Vec::new();
    let mut values = vec![];
    for item in list {
        let name = item["name"]
            .as_str()
            .filter(|s| {
                !s.trim().is_empty()
                    && s.len() <= 256
                    && s.split('.').count() <= 32
                    && !s.contains("{{")
            })
            .ok_or("expected a static field name")?;
        let kind = item["type"].as_str().unwrap_or("string");
        if !matches!(
            kind,
            "string" | "number" | "boolean" | "array" | "object" | "auto" | "json"
        ) {
            return Err(format!("unsupported field type {kind}"));
        }
        if names.iter().any(|(n, _): &(String, String)| n == name) {
            return Err(format!("duplicate field {name}"));
        }
        names.push((name.into(), kind.into()));
        values.push(item["value"].clone());
    }
    Ok(Box::new(Fields {
        names,
        values: Parameters::fields(&values)?,
        keep: p["includeOtherFields"].as_bool().unwrap_or(flat),
        dots: p["options"]["dotNotation"] != false,
    }))
}
/// 老版「编辑字段」：`fields.values[]`，值放在 `stringValue` / `numberValue` /
/// `booleanValue` / `arrayValue` / `objectValue`，`keepOnlySet` 控制是否丢弃其他字段。
fn legacy_set(p: &Value) -> Compiled<'_> {
    let list = p["fields"]["values"]
        .as_array()
        .filter(|l| !l.is_empty() && l.len() <= 128)
        .ok_or("expected 1..128 fields")?;
    let mut names = Vec::new();
    let mut values = Vec::new();
    for item in list {
        let name = item["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.contains("{{"))
            .ok_or("expected a static field name")?;
        // v2 风格 {name,type,value} 与 v1 风格 {name,stringValue} 都认
        let (kind, value) = match (item.get("value"), item.get("type").and_then(Value::as_str)) {
            (Some(value), Some(kind)) => (kind.to_owned(), value.clone()),
            _ => [
                ("string", "stringValue"),
                ("number", "numberValue"),
                ("boolean", "booleanValue"),
                ("array", "arrayValue"),
                ("object", "objectValue"),
            ]
            .iter()
            .find_map(|(kind, key)| item.get(*key).map(|v| ((*kind).to_owned(), v.clone())))
            .ok_or_else(|| format!("field {name}: unsupported legacy value"))?,
        };
        if !matches!(
            kind.as_str(),
            "string" | "number" | "boolean" | "array" | "object"
        ) {
            return Err(format!("field {name}: unsupported field type {kind}"));
        }
        if names.iter().any(|(n, _): &(String, String)| n == name) {
            return Err(format!("duplicate field {name}"));
        }
        names.push((name.to_owned(), kind));
        values.push(value);
    }
    Ok(Box::new(Fields {
        names,
        values: Parameters::fields(&values)?,
        keep: p["keepOnlySet"] != true,
        dots: p["options"]["dotNotation"] != false,
    }))
}

pub(super) fn cast(v: Value, kind: &str) -> Result<Value, String> {
    if v.is_null() {
        return Ok(v);
    }
    match kind {
        "string" => Ok(if v.is_string() {
            v
        } else {
            json!(v.to_string())
        }),
        "number" => {
            if v.is_number() {
                Ok(v)
            } else {
                v.as_str()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
                    .map(|n| json!(n))
                    .ok_or("expected a number".into())
            }
        }
        "boolean" => match v.as_str() {
            Some("true" | "1") => Ok(json!(true)),
            Some("false" | "0") => Ok(json!(false)),
            _ if v.is_boolean() => Ok(v),
            _ => Err("expected a boolean".into()),
        },
        "array" | "object" | "json" => {
            let v = if let Some(s) = v.as_str() {
                serde_json::from_str(s).map_err(|_| "invalid JSON field")?
            } else {
                v
            };
            if (kind == "array" && !v.is_array()) || (kind == "object" && !v.is_object()) {
                return Err(format!("expected {kind}"));
            }
            Ok(v)
        }
        _ => Ok(v),
    }
}
impl Node for Fields {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut rows = vec![];
            for (i, values) in self.values.bind(ctx, input, false)?.into_iter().enumerate() {
                let mut out = if self.keep {
                    input[i].clone()
                } else {
                    json!({})
                };
                if self.names.is_empty() {
                    let object = values[0]
                        .as_object()
                        .ok_or("jsonOutput must resolve to an object")?;
                    out.as_object_mut()
                        .ok_or("expected input object")?
                        .extend(object.clone());
                }
                for ((path, kind), value) in self.names.iter().zip(values) {
                    let mut target = &mut out;
                    for key in path.splitn(if self.dots { usize::MAX } else { 1 }, '.') {
                        if !target.is_object() && !target.is_null() {
                            return Err(format!("conflicting field path {path}"));
                        }
                        target = &mut target[key];
                    }
                    *target = cast(value, kind).map_err(|e| format!("{path}: {e}"))?;
                }
                rows.push(paired(out, i));
            }
            Ok(vec![rows])
        })
    }
}
