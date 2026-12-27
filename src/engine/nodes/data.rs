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

/// Parse a n8n "field list" parameter: comma-separated string, or a string array.
/// Dotted paths are rejected because n8n would build nested objects for them and
/// this engine only ever writes flat keys — a silent shape change is worse.
fn field_list(raw: &Value, max: usize, what: &str) -> Result<Vec<String>, String> {
    let list: Vec<String> = match raw {
        Value::String(s) => s.split(',').map(str::to_owned).collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Value::Null => Vec::new(),
        _ => return Err(format!("{what} must be a comma-separated string")),
    };
    let mut out = Vec::new();
    for field in list {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        if field.contains('.') || field.contains('[') {
            return Err(format!(
                "{what}: nested path `{field}` is not supported, use a top-level field"
            ));
        }
        out.push(field.to_owned());
    }
    if out.len() > max {
        return Err(format!("{what}: at most {max} fields"));
    }
    Ok(out)
}

/// `include` as n8n models it on Aggregate: which fields of each item survive.
enum Keep {
    All,
    Selected(Vec<String>),
    Except(Vec<String>),
}

impl Keep {
    fn parse(include: &Value, selected: &Value, excluded: &Value) -> Result<Keep, String> {
        let mode = include.as_str().unwrap_or("allFields");
        match mode {
            "allFields" => Ok(Keep::All),
            "specifiedFields" => {
                let fields = field_list(selected, 64, "fieldsToInclude")?;
                if fields.is_empty() {
                    return Err("include=specifiedFields needs fieldsToInclude".into());
                }
                Ok(Keep::Selected(fields))
            }
            "allFieldsExcept" => {
                let fields = field_list(excluded, 64, "fieldsToExclude")?;
                if fields.is_empty() {
                    return Err("include=allFieldsExcept needs fieldsToExclude".into());
                }
                Ok(Keep::Except(fields))
            }
            other => Err(format!("unsupported include mode {other}")),
        }
    }

    fn apply(&self, item: &Value) -> Value {
        match self {
            Keep::All => item.clone(),
            Keep::Selected(fields) => {
                let mut out = serde_json::Map::new();
                for field in fields {
                    if let Some(value) = get_path(item, field) {
                        out.insert(field.clone(), value.clone());
                    }
                }
                Value::Object(out)
            }
            Keep::Except(fields) => {
                let mut out = match item.as_object() {
                    Some(map) => map.clone(),
                    None => serde_json::Map::new(),
                };
                for field in fields {
                    out.remove(field);
                }
                Value::Object(out)
            }
        }
    }
}

pub(super) fn aggregate_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.aggregate",
        build_aggregate,
        json!({
            "title":"聚合","caption":"Aggregate","desc":"把多条数据合并成一条","version":1,"group":"transform",
            "defaults":{"aggregate":"aggregateIndividualFields","destinationFieldName":"data","fieldsToAggregate":{"fieldToAggregate":[{"fieldToAggregate":"id","renameField":false}]},"options":{}},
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
    keep: Keep,
}

fn build_aggregate(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    // n8n 的默认是 aggregateIndividualFields（fieldsToAggregate 里逐字段聚合）
    let mode = p["aggregate"]
        .as_str()
        .unwrap_or("aggregateIndividualFields");
    if !matches!(mode, "aggregateAllItemData" | "aggregateIndividualFields") {
        return Err("unsupported aggregate mode".into());
    }
    // Binary handling is out of scope for this engine; say so instead of dropping it.
    if p["options"]["includeBinaries"] == true || p["options"]["keepOnlyUnique"] == true {
        return Err("aggregate options.includeBinaries / keepOnlyUnique are not supported".into());
    }
    if p["options"]["mergeLists"] == true || p["options"]["keepMissing"] == true {
        return Err("aggregate options.mergeLists / keepMissing are not supported".into());
    }
    if p["options"]["disableDotNotation"] == true {
        return Err("aggregate options.disableDotNotation is not supported".into());
    }
    let destination = p["destinationFieldName"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .unwrap_or("data")
        .trim()
        .to_owned();
    let keep = Keep::parse(&p["include"], &p["fieldsToInclude"], &p["fieldsToExclude"])?;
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
            // n8n only reads outputFieldName when "Rename Field" is on.
            let rename = f["renameField"] == true;
            let out = match f["outputFieldName"].as_str() {
                Some(name) if rename && !name.trim().is_empty() => name.trim(),
                _ => src,
            };
            fields.push((src.trim().to_owned(), out.trim().to_owned()));
        }
    }
    Ok(Box::new(Aggregate {
        all_items: mode == "aggregateAllItemData",
        fields,
        destination,
        keep,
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
                let kept: Vec<Value> = input.iter().map(|v| self.keep.apply(v)).collect();
                item.insert(self.destination.clone(), Value::Array(kept));
            } else {
                for (src, out) in &self.fields {
                    let values: Vec<Value> = input
                        .iter()
                        .filter_map(|v| get_path(v, src).cloned())
                        .collect();
                    item.insert(out.clone(), Value::Array(values));
                }
            }
            // n8n 的 Aggregate 把**每一个**参与汇总的输入项都写进 pairedItem
            // （`Aggregate.node.ts` 两个分支都是 `Array.from({length}, …)`）。
            // 汇总后一行代表多行，若只写 item 0，下游 `$('X').item` 会安静地拿到
            // 第一行——正是「数据库写错记录」的入口。写全量后，引用哪个源就交给
            // 溯源判定：唯一就解析，多解就报歧义错误。
            let paired: Vec<Value> = (0..input.len()).map(|i| json!({"item":i})).collect();
            let paired_item = match paired.len() {
                1 => paired
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| json!({"item":0})),
                _ => Value::Array(paired),
            };
            Ok(vec![vec![
                json!({"json":Value::Object(item),"pairedItem":paired_item}),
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
            "defaults":{"operation":"removeDuplicateInputItems","compare":"allFields","options":{}},
            "properties":[
                {"name":"operation","label":"操作","type":"select","options":[["removeDuplicateInputItems","去重"],["removeConsecutiveDuplicates","连续去重"]]},
                {"name":"compare","label":"比较方式","type":"select","options":[["allFields","全部字段"],["selectedFields","指定字段"],["allFieldsExcept","排除字段"]]},
                {"name":"fieldsToCompare","label":"比较字段","type":"string","show":{"compare":"selectedFields"},"help":"逗号分隔的字段名，如 id,code"},
                {"name":"fieldsToExclude","label":"排除字段","type":"string","show":{"compare":"allFieldsExcept"},"help":"逗号分隔的字段名"}
            ]
        }),
    )
}

struct Dedupe {
    consecutive: bool,
    compare: Keep,
    /// Drop every field that was not compared (n8n `options.removeOtherFields`).
    remove_other_fields: bool,
}

fn build_duplicates(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    // n8n v2 默认 `removeDuplicateInputItems`；v1 没有 operation 字段，
    // 老导出里也有 `removeDuplicates` 这种写法，三个都认。
    let op = p["operation"]
        .as_str()
        .unwrap_or("removeDuplicateInputItems");
    let consecutive = match op {
        "removeDuplicateInputItems" | "removeDuplicates" => false,
        "removeConsecutiveDuplicates" => true,
        other => {
            return Err(format!(
                "unsupported removeDuplicates operation {other}（跨执行去重需要历史存储，本引擎不做）"
            ));
        }
    };
    if p["options"]["disableDotNotation"] == true {
        return Err("removeDuplicates options.disableDotNotation is not supported".into());
    }
    let compare = p["compare"].as_str().unwrap_or("allFields");
    let compare = match compare {
        // 0.8.0 自己的写法，保留兼容
        "specifiedFields" => "selectedFields",
        other => other,
    };
    let fields = match compare {
        "allFields" => Keep::All,
        "selectedFields" => {
            let list = field_list(&p["fieldsToCompare"], 64, "fieldsToCompare")?;
            if list.is_empty() {
                return Err("compare=selectedFields needs fieldsToCompare".into());
            }
            Keep::Selected(list)
        }
        "allFieldsExcept" => {
            let list = field_list(&p["fieldsToExclude"], 64, "fieldsToExclude")?;
            if list.is_empty() {
                return Err("compare=allFieldsExcept needs fieldsToExclude".into());
            }
            Keep::Except(list)
        }
        other => return Err(format!("unsupported removeDuplicates compare mode {other}")),
    };
    Ok(Box::new(Dedupe {
        consecutive,
        compare: fields,
        remove_other_fields: p["options"]["removeOtherFields"] == true,
    }))
}

impl Dedupe {
    /// Comparison key: the whole item, or the kept projection of it.
    fn key(&self, v: &Value) -> String {
        match &self.compare {
            Keep::All => v.to_string(),
            keep => keep.apply(v).to_string(),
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
                let key = self.key(v);
                let keep = if self.consecutive {
                    prev.as_deref() != Some(key.as_str())
                } else {
                    seen.insert(key.clone())
                };
                if keep {
                    let json = if self.remove_other_fields {
                        self.compare.apply(v)
                    } else {
                        (*v).clone()
                    };
                    out.push(json!({"json":json,"pairedItem":{"item":i}}));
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
            "title":"拆分字段","caption":"Split Out","desc":"把数组/对象字段拆成多条数据项","version":1,"group":"transform",
            "defaults":{"fieldToSplitOut":"data","include":"noOtherFields","options":{}},
            "properties":[
                {"name":"fieldToSplitOut","label":"拆分字段","type":"string","required":true},
                {"name":"include","label":"携带其他字段","type":"select","options":[["noOtherFields","不携带"],["allOtherFields","全部携带"],["selectedOtherFields","指定字段"]]},
                {"name":"fieldsToInclude","label":"携带哪些字段","type":"string","show":{"include":"selectedOtherFields"}},
                {"name":"options.destinationFieldName","label":"输出字段名","type":"string","help":"留空时对外层对象元素做字段并进；否则用 fieldToSplitOut 作字段名"}
            ]
        }),
    )
}

const SPLIT_CAP: usize = 100_000;

enum Carried {
    None,
    All,
    Selected(Vec<String>),
}

struct SplitOut {
    field: String,
    carried: Carried,
    /// `None` means n8n's `destinationFieldName: ''`.
    destination: Option<String>,
}

fn build_split_out(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let field = p["fieldToSplitOut"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or("expected a fieldToSplitOut path")?
        .trim()
        .to_owned();
    if p["options"]["disableDotNotation"] == true {
        return Err("splitOut options.disableDotNotation is not supported".into());
    }
    let include = p["include"].as_str().unwrap_or("noOtherFields");
    let carried = match include {
        "noOtherFields" => Carried::None,
        "allOtherFields" => Carried::All,
        "selectedOtherFields" => {
            let fields = field_list(&p["fieldsToInclude"], 32, "fieldsToInclude")?;
            if fields.is_empty() {
                return Err("include=selectedOtherFields needs fieldsToInclude".into());
            }
            Carried::Selected(fields)
        }
        other => return Err(format!("unsupported splitOut include mode {other}")),
    };
    // 新版 n8n 把 destinationFieldName 放进 options，旧导出在顶层；两处都认。
    let destination = p["options"]["destinationFieldName"]
        .as_str()
        .or_else(|| p["destinationFieldName"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(name) = &destination
        && (name.contains('.') || name.len() > 256)
    {
        return Err("destinationFieldName must be a single top-level field".into());
    }
    Ok(Box::new(SplitOut {
        field,
        carried,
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
                // n8n：字段缺失或为 null 时该 item 不产出任何输出，也不报错。
                let pieces: Vec<Value> = match get_path(v, &self.field) {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(items)) => items.clone(),
                    Some(Value::Object(map)) => map.values().cloned().collect(),
                    Some(scalar) => vec![scalar.clone()],
                };
                for piece in pieces {
                    let mut item: serde_json::Map<String, Value> = match &self.carried {
                        Carried::None => serde_json::Map::new(),
                        Carried::All => match v.as_object() {
                            Some(map) => map
                                .iter()
                                .filter(|(k, _)| k.as_str() != self.field.as_str())
                                .map(|(k, val)| (k.clone(), val.clone()))
                                .collect(),
                            None => serde_json::Map::new(),
                        },
                        Carried::Selected(fields) => fields
                            .iter()
                            .filter_map(|f| get_path(v, f).map(|val| (f.clone(), val.clone())))
                            .collect(),
                    };
                    match &self.destination {
                        Some(name) => {
                            item.insert(name.clone(), piece);
                        }
                        // 没有目标字段名且元素是对象：n8n 把它的字段并进 item。
                        None if piece.is_object() => {
                            if let Value::Object(map) = piece {
                                for (k, val) in map {
                                    item.insert(k, val);
                                }
                            }
                        }
                        None => {
                            item.insert(self.field.clone(), piece);
                        }
                    }
                    out.push(json!({"json":Value::Object(item),"pairedItem":{"item":i}}));
                    if out.len() > SPLIT_CAP {
                        return Err("splitOut exceeds 100000 items".into());
                    }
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
