//! n8n Transform family: filter, sort, aggregate, limit, removeDuplicates, splitOut.
//! Single-input, single-output JSON transforms; parameters follow the n8n v1/v2
//! shapes so exported workflows import without rewriting.

use super::condition::RuleSet;
use super::*;

/// Dot/bracket path lookup on JSON values, e.g. `a.b[0].c` or `a.["b c"]`.
pub(super) fn get_path<'a>(mut v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut rest = path.trim();
    if rest.is_empty() || rest.len() > 256 || rest.matches('.').count() > 32 {
        return None;
    }
    loop {
        rest = rest.trim_start_matches(['.', '[']);
        if rest.is_empty() {
            return Some(v);
        }
        let (key, tail) = match rest.find(['.', '[']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let key = key.trim_matches(['"', '\'', ']']);
        if key.is_empty() {
            return None;
        }
        v = v.get(key)?;
        rest = tail;
    }
}

/// JSON total order: null < false < true < number < string < array < object.
fn type_rank(v: &Value) -> u8 {
    match v {
        Value::Null => 0,
        Value::Bool(b) => u8::from(*b) + 1,
        Value::Number(_) => 4,
        Value::String(_) => 5,
        Value::Array(_) => 6,
        Value::Object(_) => 7,
    }
}

fn cmp_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    let (ra, rb) = (type_rank(a), type_rank(b));
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .unwrap_or(0.)
            .total_cmp(&y.as_f64().unwrap_or(0.)),
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => ra.cmp(&rb),
    }
}

pub(super) fn filter_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.filter",
        build_filter,
        json!({
            "title":"过滤","caption":"Filter","desc":"按条件保留或剔除数据项","version":2.2,"group":"transform",
            "defaults":{"conditions":{"options":{"caseSensitive":true,"typeValidation":"strict","version":2},"conditions":[{"id":"$uuid","leftValue":"={{ $json.value }}","operator":{"type":"number","operation":"gt"},"rightValue":0}],"combinator":"and"},"options":{}},
            "properties":[{"name":"conditions.conditions","label":"过滤条件","type":"conditions","required":true},{"name":"conditions.combinator","label":"匹配方式","type":"select","options":[["and","全部符合"],["or","任意符合"]]}]
        }),
    )
}

struct FilterOp(RuleSet);

fn build_filter(raw: &Value) -> Compiled<'_> {
    Ok(Box::new(FilterOp(RuleSet::parse(&raw["parameters"])?)))
}

impl Node for FilterOp {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let kept = self.0.eval(ctx, input)?;
            let mut out = vec![];
            for (i, v) in input.iter().enumerate() {
                if kept[i] {
                    out.push(paired(v, i));
                }
            }
            Ok(vec![out])
        })
    }
}

pub(super) fn aggregate_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.aggregate",
        build_aggregate,
        json!({
            "title":"聚合","caption":"Aggregate","desc":"把多条数据合并成一条","version":1,"group":"transform",
            "defaults":{"aggregate":"aggregateAllItemData","destinationFieldName":"data","fieldsToAggregate":{"fieldToAggregate":[{"fieldToAggregate":""}]},"options":{}},
            "properties":[
                {"name":"aggregate","label":"聚合方式","type":"select","options":[["aggregateAllItemData","全部合并为一条"],["aggregateIndividualFields","按字段聚合"]]},
                {"name":"destinationFieldName","label":"输出字段名","type":"string","show":{"aggregate":"aggregateAllItemData"}},
                {"name":"fieldsToAggregate.fieldToAggregate","label":"聚合字段","type":"assignments","show":{"aggregate":"aggregateIndividualFields"}}
            ]
        }),
    )
}

struct Aggregate {
    all_items: bool,
    fields: Vec<(String, String)>, // (source path, output name)
    destination: String,
}

fn build_aggregate(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let mode = p["aggregate"].as_str().unwrap_or("aggregateAllItemData");
    if !matches!(mode, "aggregateAllItemData" | "aggregateIndividualFields") {
        return Err("unsupported aggregate mode".into());
    }
    let destination = p["destinationFieldName"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .unwrap_or("data")
        .trim()
        .to_owned();
    let mut fields = vec![];
    if mode == "aggregateIndividualFields" {
        let list = p["fieldsToAggregate"]["fieldToAggregate"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 128)
            .ok_or("expected 1..128 aggregate fields")?;
        for f in list {
            let src = f["fieldToAggregate"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("expected a fieldToAggregate path")?;
            let out = f["outputFieldName"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(src);
            fields.push((src.trim().to_owned(), out.trim().to_owned()));
        }
    }
    Ok(Box::new(Aggregate {
        all_items: mode == "aggregateAllItemData",
        fields,
        destination,
    }))
}

impl Node for Aggregate {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut item = serde_json::Map::new();
            if self.all_items {
                item.insert(
                    self.destination.clone(),
                    Value::Array(input.iter().map(|v| (*v).clone()).collect()),
                );
            } else {
                for (src, out) in &self.fields {
                    let values: Vec<Value> = input
                        .iter()
                        .filter_map(|v| get_path(v, src).cloned())
                        .collect();
                    item.insert(out.clone(), Value::Array(values));
                }
            }
            Ok(vec![vec![
                json!({"json":Value::Object(item),"pairedItem":{"item":0}}),
            ]])
        })
    }
}

pub(super) fn limit_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.limit",
        build_limit,
        json!({
            "title":"限量","caption":"Limit","desc":"只保留前几条或后几条数据","version":1,"group":"transform",
            "defaults":{"maxItems":1,"keep":"firstItems","options":{}},
            "properties":[
                {"name":"maxItems","label":"保留条数","type":"number","required":true},
                {"name":"keep","label":"保留哪一段","type":"select","options":[["firstItems","前面"],["lastItems","后面"]]}
            ]
        }),
    )
}

struct Limit {
    max: usize,
    last: bool,
}

fn build_limit(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let max = p["maxItems"]
        .as_u64()
        .filter(|n| (1..=100_000).contains(n))
        .ok_or("maxItems must be 1 to 100000")? as usize;
    let keep = p["keep"].as_str().unwrap_or("firstItems");
    if !matches!(keep, "firstItems" | "lastItems") {
        return Err("unsupported keep mode".into());
    }
    Ok(Box::new(Limit {
        max,
        last: keep == "lastItems",
    }))
}

impl Node for Limit {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let chosen: Vec<(usize, &Value)> = if self.last {
                let start = input.len().saturating_sub(self.max);
                input[start..]
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (start + i, *v))
                    .collect()
            } else {
                input[..self.max.min(input.len())]
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i, *v))
                    .collect()
            };
            Ok(vec![
                chosen.into_iter().map(|(i, v)| paired(v, i)).collect(),
            ])
        })
    }
}

pub(super) fn remove_duplicates_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.removeDuplicates",
        build_duplicates,
        json!({
            "title":"去重","caption":"Remove Duplicates","desc":"按字段或整体内容剔除重复数据项","version":2,"group":"transform",
            "defaults":{"operation":"removeDuplicates","compare":"allFields","options":{}},
            "properties":[
                {"name":"operation","label":"操作","type":"select","options":[["removeDuplicates","去重"],["removeConsecutiveDuplicates","连续去重"]]},
                {"name":"compare","label":"比较方式","type":"select","options":[["allFields","全部字段"],["specifiedFields","指定字段"]]},
                {"name":"fieldsUi.values","label":"比较字段","type":"assignments","show":{"compare":"specifiedFields"}}
            ]
        }),
    )
}

struct Dedupe {
    consecutive: bool,
    all_fields: bool,
    fields: Vec<String>,
}

fn build_duplicates(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let op = p["operation"].as_str().unwrap_or("removeDuplicates");
    if !matches!(op, "removeDuplicates" | "removeConsecutiveDuplicates") {
        return Err("unsupported removeDuplicates operation".into());
    }
    let all_fields = p["compare"].as_str().unwrap_or("allFields") != "specifiedFields";
    let mut fields = vec![];
    if !all_fields {
        let list = p["fieldsUi"]["values"]
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 64)
            .ok_or("expected 1..64 dedupe fields")?;
        for f in list {
            let name = f["fieldName"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("expected a dedupe fieldName")?;
            fields.push(name.trim().to_owned());
        }
    }
    Ok(Box::new(Dedupe {
        consecutive: op == "removeConsecutiveDuplicates",
        all_fields,
        fields,
    }))
}

impl Dedupe {
    fn key(&self, v: &Value) -> Value {
        if self.all_fields {
            v.clone()
        } else {
            Value::Array(
                self.fields
                    .iter()
                    .map(|f| get_path(v, f).cloned().unwrap_or(Value::Null))
                    .collect(),
            )
        }
    }
}

impl Node for Dedupe {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut seen = std::collections::HashSet::new();
            let mut prev: Option<String> = None;
            let mut out = vec![];
            for (i, v) in input.iter().enumerate() {
                let key = self.key(v).to_string();
                let keep = if self.consecutive {
                    prev.as_deref() != Some(key.as_str())
                } else {
                    seen.insert(key.clone())
                };
                if keep {
                    out.push(paired(v, i));
                }
                prev = Some(key);
            }
            Ok(vec![out])
        })
    }
}

pub(super) fn split_out_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.splitOut",
        build_split_out,
        json!({
            "title":"拆分字段","caption":"Split Out","desc":"把数组字段拆成多条数据项","version":1,"group":"transform",
            "defaults":{"fieldToSplitOut":"data","include":"noOtherFields","destinationFieldName":"value","options":{}},
            "properties":[
                {"name":"fieldToSplitOut","label":"拆分字段","type":"string","required":true},
                {"name":"include","label":"携带其他字段","type":"select","options":[["noOtherFields","不携带"],["allOtherFields","全部携带"]]},
                {"name":"destinationFieldName","label":"输出字段名","type":"string"}
            ]
        }),
    )
}

struct SplitOut {
    field: String,
    include_all: bool,
    destination: String,
}

fn build_split_out(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let field = p["fieldToSplitOut"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or("expected a fieldToSplitOut path")?
        .trim()
        .to_owned();
    let include = p["include"].as_str().unwrap_or("noOtherFields");
    if !matches!(include, "noOtherFields" | "allOtherFields") {
        return Err("unsupported splitOut include mode".into());
    }
    let destination = p["destinationFieldName"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("value")
        .trim()
        .to_owned();
    Ok(Box::new(SplitOut {
        field,
        include_all: include == "allOtherFields",
        destination,
    }))
}

impl Node for SplitOut {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut out = vec![];
            for (i, v) in input.iter().enumerate() {
                let part = get_path(v, &self.field)
                    .cloned()
                    .ok_or(format!("fieldToSplitOut `{}` not found", self.field))?;
                let others: serde_json::Map<String, Value> = match v.as_object() {
                    Some(o) if self.include_all => o
                        .iter()
                        .filter(|(k, _)| k.as_str() != self.field)
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    _ => serde_json::Map::new(),
                };
                let pieces: Vec<Value> = match part {
                    // Object entries expand to top-level `key`/`value` fields.
                    Value::Object(entries) => entries
                        .into_iter()
                        .map(|(k, value)| json!({"__entry_key":k,"__entry_value":value}))
                        .collect(),
                    Value::Array(items) => items,
                    _ => vec![part],
                };
                for piece in pieces {
                    let mut item = others.clone();
                    if piece.get("__entry_key").is_some() {
                        item.insert("key".into(), piece["__entry_key"].clone());
                        item.insert("value".into(), piece["__entry_value"].clone());
                    } else {
                        item.insert(self.destination.clone(), piece);
                    }
                    out.push(json!({"json":Value::Object(item),"pairedItem":{"item":i}}));
                }
                if out.len() > 100_000 {
                    return Err("splitOut exceeds 100000 items".into());
                }
            }
            Ok(vec![out])
        })
    }
}

pub(super) fn sort_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.sort",
        build_sort,
        json!({
            "title":"排序","caption":"Sort","desc":"按一个或多个字段给数据项排序","version":1,"group":"transform",
            "defaults":{"type":"simple","sortFieldsUi":{"sortField":[{"fieldName":"name","order":"ascending"}]}},
            "properties":[
                {"name":"sortFieldsUi.sortField","label":"排序字段","type":"assignments","required":true},
                {"name":"type","label":"排序方式","type":"select","options":[["simple","按字段"],["random","随机"]]}
            ]
        }),
    )
}

struct Sort {
    keys: Vec<(String, bool)>, // (field path, descending)
}

fn build_sort(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    if p["type"].as_str().is_some_and(|t| t != "simple") {
        return Err("sort type `random` is not supported, use simple".into());
    }
    let list = p["sortFieldsUi"]["sortField"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 16)
        .ok_or("expected 1..16 sort fields")?;
    let mut keys = vec![];
    for f in list {
        let name = f["fieldName"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("expected a sort fieldName")?;
        let descending = f["order"].as_str().unwrap_or("ascending") == "descending";
        keys.push((name.trim().to_owned(), descending));
    }
    Ok(Box::new(Sort { keys }))
}

impl Node for Sort {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let mut indexed: Vec<(usize, &Value)> = input.iter().copied().enumerate().collect();
            indexed.sort_by(|a, b| {
                for (field, descending) in &self.keys {
                    let av = get_path(a.1, field).cloned().unwrap_or(Value::Null);
                    let bv = get_path(b.1, field).cloned().unwrap_or(Value::Null);
                    let ord = cmp_values(&av, &bv);
                    let ord = if *descending { ord.reverse() } else { ord };
                    if ord != std::cmp::Ordering::Equal {
                        return ord;
                    }
                }
                // Stable tie-break keeps the original order for equal keys.
                a.0.cmp(&b.0)
            });
            Ok(vec![
                indexed.into_iter().map(|(i, v)| paired(v, i)).collect(),
            ])
        })
    }
}
