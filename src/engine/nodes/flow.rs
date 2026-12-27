//! Flow-control family: switch, merge, wait, stopAndError.
//!
//! `switch` uses dynamic output ports (one per rule plus an optional fallback),
//! and `merge` joins several input ports — both rely on engine support driven by
//! `NodeSpec::outputs_of` / `NodeSpec::inputs_of` (`join_inputs`).

use super::condition::RuleSet;
use super::data::get_path;
use super::*;
use crate::engine::params::Parameters;

pub(super) fn switch_spec() -> NodeSpec {
    NodeSpec {
        outputs: &["rule"],
        outputs_of: Some(switch_outputs),
        ..NodeSpec::new(
            "n8n-nodes-base.switch",
            build_switch,
            json!({
                "title":"多路分支","caption":"Switch","desc":"按规则把数据项路由到多个输出端口","version":3.4,"group":"flow",
                "defaults":{"mode":"rules","rules":{"values":[{"conditions":{"options":{"caseSensitive":true,"typeValidation":"strict","version":2},"conditions":[{"id":"$uuid","leftValue":"={{ $json.value }}","operator":{"type":"number","operation":"gt"},"rightValue":0}],"combinator":"and"},"renameOutput":false,"outputKey":"big"}]},"options":{}},
                // 画布照这个规则算输出端口数，和 switch_outputs 保持一致。
                "ports":{"outputs":{"count":"rules.values","min":1,"max":16,"default":1,"extraWhen":{"options.fallbackOutput":"extra"}}},
                "properties":[
                    {"name":"mode","label":"路由方式","type":"select","options":[["rules","按规则"],["expression","按表达式"]]},
                    {"name":"rules.values","label":"路由规则","type":"switchRules","required":true,"show":{"mode":"rules"}},
                    {"name":"options.fallbackOutput","label":"无匹配时","type":"select","options":[["none","丢弃"],["extra","走额外端口"]]},
                    {"name":"options.allMatchingOutputs","label":"发往所有匹配端口","type":"boolean"}
                ]
            }),
        )
    }
}

/// One port per rule; `extra` adds a fallback port after all rule ports.
fn switch_outputs(raw: &Value) -> usize {
    let rules = raw["parameters"]["rules"]["values"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0)
        .clamp(1, 16);
    let fallback = raw["parameters"]["options"]["fallbackOutput"].as_str() == Some("extra");
    rules + usize::from(fallback)
}

struct Switch {
    routes: Vec<RuleSet>,
    fallback: bool,
    all_matches: bool,
}

fn build_switch(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    if p["mode"].as_str().is_some_and(|m| m != "rules") {
        return Err("switch mode `expression` is not supported, use rules".into());
    }
    let values = p["rules"]["values"]
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 16)
        .ok_or("expected 1..16 switch rules")?;
    let routes: Vec<RuleSet> = values
        .iter()
        .map(RuleSet::parse)
        .collect::<Result<_, _>>()?;
    let fallback = p["options"]["fallbackOutput"].as_str() == Some("extra");
    let all_matches = p["options"]["allMatchingOutputs"] == true;
    Ok(Box::new(Switch {
        routes,
        fallback,
        all_matches,
    }))
}

impl Node for Switch {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let evals: Vec<Vec<bool>> = self
                .routes
                .iter()
                .map(|r| r.eval(ctx, input))
                .collect::<Result<_, _>>()?;
            let mut rows: Outputs =
                vec![Vec::new(); self.routes.len() + usize::from(self.fallback)];
            for (i, v) in input.iter().enumerate() {
                let mut matched = false;
                for (port, hits) in evals.iter().enumerate() {
                    if hits[i] && (!matched || self.all_matches) {
                        rows[port].push(paired(v, i));
                        matched = true;
                    }
                }
                if !matched && self.fallback {
                    rows[self.routes.len()].push(paired(v, i));
                }
            }
            Ok(rows)
        })
    }
}

pub(super) fn merge_spec() -> NodeSpec {
    NodeSpec {
        join_inputs: true,
        inputs_of: Some(merge_inputs),
        ..NodeSpec::new(
            "n8n-nodes-base.merge",
            build_merge,
            json!({
                "title":"合并","caption":"Merge","desc":"汇聚多个分支的数据","version":3.2,"group":"flow",
                "defaults":{"mode":"append","numberInputs":2,"options":{}},
                // 端口是动态的：画布照这个规则算输入端口，和 merge_inputs 保持一致。
                // 只有 append 用 numberInputs，其余组合方式固定两个输入。
                "ports":{"inputs":{"count":"numberInputs","min":2,"max":10,"default":2,
                    "when":{"mode":"append"},"otherwise":2}},
                "properties":[
                    {"name":"mode","label":"合并方式","type":"select","options":[["append","追加"],["combine","组合"],["chooseBranch","选一条分支"]]},
                    {"name":"combinationMode","label":"组合方式","type":"select","show":{"mode":"combine"},"options":[["mergeByFields","按字段"],["mergeByPosition","按位置"],["multiplex","笛卡尔组合"]]},
                    {"name":"mergeByFields.values","label":"匹配字段","type":"assignments","show":{"mode":"combine","combinationMode":"mergeByFields"},"help":"每行一对 field1/field2"},
                    {"name":"joinMode","label":"输出类型","type":"select","show":{"mode":"combine","combinationMode":"mergeByFields"},"options":[["keepMatches","只留匹配"],["keepNonMatches","只留不匹配"],["keepEverything","全都留"],["enrichInput1","补齐输入 1"],["enrichInput2","补齐输入 2"]]},
                    {"name":"outputDataFrom","label":"输出哪一侧","type":"select","show":{"mode":"combine","combinationMode":"mergeByFields"},"options":[["both","两侧合并"],["input1","输入 1"],["input2","输入 2"]]},
                    {"name":"numberInputs","label":"输入数量","type":"number","show":{"mode":"append"}},
                    {"name":"fieldsToMatchString","label":"匹配字段（旧版）","type":"string","show":{"mode":"combine"},"help":"逗号分隔，两侧同名字段"}
                ]
            }),
        )
    }
}

/// `append` allows 2..=10 inputs (n8n v1 的 numberInputs)；其余模式固定 2 个。
fn merge_inputs(raw: &Value) -> usize {
    match raw["parameters"]["mode"].as_str() {
        Some("append") | None => raw["parameters"]["numberInputs"]
            .as_u64()
            .map(|n| (n as usize).clamp(2, 10))
            .unwrap_or(2),
        _ => 2,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Join {
    KeepMatches,
    KeepNonMatches,
    KeepEverything,
    Enrich1,
    Enrich2,
}

#[derive(Clone, Copy, PartialEq)]
enum From {
    Both,
    Input1,
    Input2,
}

#[derive(Clone, Copy)]
enum Choose {
    Input1,
    Input2,
    Empty,
}

enum Plan {
    Append,
    Choose(Choose),
    ByPosition {
        include_unpaired: bool,
    },
    Multiplex,
    ByFields {
        pairs: Vec<(String, String)>,
        join: Join,
        from: From,
        all_matches: bool,
    },
}

struct Merge {
    plan: Plan,
    ports: usize,
    prefer_input1: bool,
    deep: bool,
    override_empty: bool,
}

/// n8n `options.clashHandling.values.resolveClash`；`addSuffix` 会改写字段名，不支持。
fn clash_prefers_input1(raw: &Value, join: Join) -> Result<bool, String> {
    let values = &raw["parameters"]["options"]["clashHandling"]["values"];
    match values["resolveClash"].as_str() {
        Some("preferInput2") => Ok(false),
        Some("preferInput1") => Ok(true),
        Some("addSuffix") => {
            Err("merge clashHandling resolveClash=addSuffix is not supported".into())
        }
        Some(other) => Err(format!("unsupported merge resolveClash {other}")),
        // n8n：enrichInput2 未显式指定时偏向输入 1，其余偏向输入 2。
        None => Ok(join == Join::Enrich2),
    }
}

fn merge_pairs(p: &Value) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    if let Some(list) = p["mergeByFields"]["values"].as_array() {
        for row in list {
            let a = row["field1"].as_str().unwrap_or("").trim();
            let b = row["field2"].as_str().unwrap_or("").trim();
            if a.is_empty() || b.is_empty() {
                return Err("mergeByFields needs field1 and field2 on every row".into());
            }
            pairs.push((a.to_owned(), b.to_owned()));
        }
    }
    if pairs.is_empty()
        && let Some(spec) = p["fieldsToMatchString"].as_str()
    {
        for name in spec.split(',') {
            let name = name.trim();
            if !name.is_empty() {
                pairs.push((name.to_owned(), name.to_owned()));
            }
        }
    }
    if pairs.is_empty() {
        return Err("expected mergeByFields.values or fieldsToMatchString for mode combine".into());
    }
    if pairs.len() > 8 {
        return Err("at most 8 match field pairs".into());
    }
    Ok(pairs)
}

fn build_merge(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    if p["options"]["disableDotNotation"] == true {
        return Err("merge options.disableDotNotation is not supported".into());
    }
    let deep = match p["options"]["clashHandling"]["values"]["mergeMode"].as_str() {
        Some("shallowMerge") => false,
        Some("deepMerge") | None => true,
        Some(other) => return Err(format!("unsupported merge mergeMode {other}")),
    };
    let override_empty = p["options"]["clashHandling"]["values"]["overrideEmpty"] == true;
    let mode = p["mode"].as_str().unwrap_or("append");
    let (plan, join) = match mode {
        "append" => {
            let inputs = p["numberInputs"].as_u64().unwrap_or(2);
            if !(2..=10).contains(&inputs) {
                return Err("numberInputs must be 2 to 10".into());
            }
            (Plan::Append, Join::KeepMatches)
        }
        "chooseBranch" => {
            let out = match p["output"].as_str().unwrap_or("input1") {
                "input1" => Choose::Input1,
                "input2" => Choose::Input2,
                "empty" => Choose::Empty,
                other => return Err(format!("unsupported merge chooseBranch output {other}")),
            };
            (Plan::Choose(out), Join::KeepMatches)
        }
        // combineByFields / combineByPosition / combineAll 是 0.8.0 自造的名字，保留兼容
        "combine" | "combineByFields" | "combineByPosition" | "combineAll" => {
            let combination = match mode {
                "combineByFields" => "mergeByFields",
                "combineByPosition" => "mergeByPosition",
                "combineAll" => "multiplex",
                _ => p["combinationMode"].as_str().unwrap_or("mergeByFields"),
            };
            match combination {
                "mergeByFields" => {
                    let join_mode = match p["joinMode"].as_str().unwrap_or("keepMatches") {
                        "keepMatches" => Join::KeepMatches,
                        "keepNonMatches" => Join::KeepNonMatches,
                        "keepEverything" => Join::KeepEverything,
                        "enrichInput1" => Join::Enrich1,
                        "enrichInput2" => Join::Enrich2,
                        other => return Err(format!("unsupported merge joinMode {other}")),
                    };
                    let from = match p["outputDataFrom"].as_str().unwrap_or("both") {
                        "both" => From::Both,
                        "input1" => From::Input1,
                        "input2" => From::Input2,
                        other => return Err(format!("unsupported merge outputDataFrom {other}")),
                    };
                    let all_matches = match p["options"]["multipleMatches"].as_str() {
                        Some("first") => false,
                        Some("all") | None => true,
                        Some(other) => {
                            return Err(format!("unsupported merge multipleMatches {other}"));
                        }
                    };
                    (
                        Plan::ByFields {
                            pairs: merge_pairs(p)?,
                            join: join_mode,
                            from,
                            all_matches,
                        },
                        join_mode,
                    )
                }
                "mergeByPosition" => (
                    Plan::ByPosition {
                        include_unpaired: p["options"]["includeUnpaired"] == true,
                    },
                    Join::KeepMatches,
                ),
                "multiplex" => (Plan::Multiplex, Join::KeepMatches),
                other => return Err(format!("unsupported merge combinationMode {other}")),
            }
        }
        other => return Err(format!("unsupported merge mode {other}")),
    };
    let prefer_input1 = clash_prefers_input1(raw, join)?;
    Ok(Box::new(Merge {
        plan,
        ports: merge_inputs(raw),
        prefer_input1,
        deep,
        override_empty,
    }))
}

/// One item as it arrived on a concrete input port, with its index **inside that
/// port**. n8n stamps every input item with `pairedItem: {item, input}` before a
/// node runs, so a joining node must rebuild pairing from `(port, index-in-port)`.
/// Copying the upstream row's `pairedItem` instead is what made every merged row
/// resolve back to row 0 of the shared ancestor.
struct PortItem {
    idx: usize,
    json: Value,
}

fn stamp(port: usize, idx: usize) -> Value {
    json!({"item": idx, "input": port})
}

/// One source stays an object, several sources become an array — the shape n8n
/// allows for `IPairedItemData | IPairedItemData[]`.
fn row(json: Value, paired: Vec<Value>) -> Value {
    let paired_item = match paired.len() {
        1 => paired
            .into_iter()
            .next()
            .unwrap_or_else(|| json!({"item":0})),
        _ => Value::Array(paired),
    };
    json!({"json":json,"pairedItem":paired_item})
}

impl Merge {
    fn port_items(&self, input: &[&Value], port: usize) -> Vec<PortItem> {
        input
            .iter()
            .filter(|v| v.get("inputPort").and_then(Value::as_u64) == Some(port as u64))
            .enumerate()
            .map(|(idx, v)| PortItem {
                idx,
                json: v["json"].clone(),
            })
            .collect()
    }

    fn combine(&self, a: &Value, b: &Value) -> Value {
        let (target, source) = if self.prefer_input1 { (b, a) } else { (a, b) };
        merge_json(target, source, self.deep, self.override_empty, 0)
    }

    fn by_fields(
        &self,
        pairs: &[(String, String)],
        join: Join,
        from: From,
        all_matches: bool,
        one: &[PortItem],
        two: &[PortItem],
    ) -> Vec<Value> {
        if one.is_empty() || two.is_empty() {
            // n8n 的早退：要的那一侧整条为空时没有输出；其余把有数据那侧原样吐出
            // （原样 = 不合并、也不加 `_source`，与 n8n `return [[...input1, ...input2]]` 一致）
            let nothing = match join {
                Join::KeepMatches => true,
                Join::KeepNonMatches => match from {
                    From::Input1 => one.is_empty(),
                    From::Input2 => two.is_empty(),
                    From::Both => false,
                },
                Join::Enrich1 => one.is_empty(),
                Join::Enrich2 => two.is_empty(),
                Join::KeepEverything => false,
            };
            if nothing {
                return Vec::new();
            }
            return one
                .iter()
                .map(|p| row(p.json.clone(), vec![stamp(0, p.idx)]))
                .chain(
                    two.iter()
                        .map(|p| row(p.json.clone(), vec![stamp(1, p.idx)])),
                )
                .collect();
        }
        let left: Vec<&str> = pairs.iter().map(|(a, _)| a.as_str()).collect();
        let right: Vec<&str> = pairs.iter().map(|(_, b)| b.as_str()).collect();
        let keys = |items: &[PortItem], fields: &[&str]| -> Vec<Option<String>> {
            items
                .iter()
                .map(|item| {
                    let mut parts = Vec::with_capacity(fields.len());
                    for field in fields {
                        match get_path(&item.json, field) {
                            Some(v) => parts.push(v.to_string()),
                            // n8n：匹配字段缺失的那条直接算“不匹配”
                            None => return None,
                        }
                    }
                    Some(parts.join("\u{1}"))
                })
                .collect()
        };
        let left_keys = keys(one, &left);
        let right_keys = keys(two, &right);
        let mut index: std::collections::HashMap<&str, Vec<usize>> =
            std::collections::HashMap::new();
        for (i, key) in right_keys.iter().enumerate() {
            if let Some(key) = key {
                index.entry(key.as_str()).or_default().push(i);
            }
        }
        let mut matched: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut unmatched1: Vec<usize> = Vec::new();
        let mut used2 = vec![false; two.len()];
        for (i, key) in left_keys.iter().enumerate() {
            let mut hits: Vec<usize> = key
                .as_ref()
                .and_then(|k| index.get(k.as_str()))
                .cloned()
                .unwrap_or_default();
            if !all_matches {
                hits.truncate(1);
            }
            if hits.is_empty() {
                unmatched1.push(i);
            } else {
                for hit in &hits {
                    used2[*hit] = true;
                }
                matched.push((i, hits));
            }
        }
        let unmatched2: Vec<usize> = (0..two.len()).filter(|i| !used2[*i]).collect();

        let mut out: Vec<Value> = Vec::new();
        // 合并出来的行同时来自两侧：n8n 按 resolveClash 的偏向决定先后，
        // 两条来源都记进 `pairedItem`，下游两个上游都能各自回查。
        let merged_pair = |one: &PortItem, two: &PortItem| -> Vec<Value> {
            if self.prefer_input1 {
                vec![stamp(1, two.idx), stamp(0, one.idx)]
            } else {
                vec![stamp(0, one.idx), stamp(1, two.idx)]
            }
        };
        let matched_rows = |out: &mut Vec<Value>| {
            for (i1, hits) in &matched {
                for i2 in hits {
                    let one = &one[*i1];
                    let two = &two[*i2];
                    match from {
                        From::Both => out.push(row(
                            self.combine(&one.json, &two.json),
                            merged_pair(one, two),
                        )),
                        // n8n 这两支返回的是 `match.entry` / `matches.matched2` 原对象，
                        // 只带自己那一侧的配对。
                        From::Input1 => out.push(row(one.json.clone(), vec![stamp(0, one.idx)])),
                        From::Input2 => out.push(row(two.json.clone(), vec![stamp(1, two.idx)])),
                    }
                }
            }
        };
        match join {
            Join::KeepMatches => matched_rows(&mut out),
            Join::KeepEverything => {
                matched_rows(&mut out);
                for i in &unmatched1 {
                    out.push(row(one[*i].json.clone(), vec![stamp(0, one[*i].idx)]));
                }
                for i in &unmatched2 {
                    out.push(row(two[*i].json.clone(), vec![stamp(1, two[*i].idx)]));
                }
            }
            Join::KeepNonMatches => match from {
                From::Input1 => {
                    for i in &unmatched1 {
                        out.push(row(one[*i].json.clone(), vec![stamp(0, one[*i].idx)]));
                    }
                }
                From::Input2 => {
                    for i in &unmatched2 {
                        out.push(row(two[*i].json.clone(), vec![stamp(1, two[*i].idx)]));
                    }
                }
                From::Both => {
                    for i in &unmatched1 {
                        let mut json = one[*i].json.clone();
                        if let Value::Object(map) = &mut json {
                            map.insert("_source".into(), json!("input1"));
                        }
                        out.push(row(json, vec![stamp(0, one[*i].idx)]));
                    }
                    for i in &unmatched2 {
                        let mut json = two[*i].json.clone();
                        if let Value::Object(map) = &mut json {
                            map.insert("_source".into(), json!("input2"));
                        }
                        out.push(row(json, vec![stamp(1, two[*i].idx)]));
                    }
                }
            },
            Join::Enrich1 => {
                matched_rows(&mut out);
                for i in &unmatched1 {
                    out.push(row(one[*i].json.clone(), vec![stamp(0, one[*i].idx)]));
                }
            }
            Join::Enrich2 => {
                matched_rows(&mut out);
                for i in &unmatched2 {
                    out.push(row(two[*i].json.clone(), vec![stamp(1, two[*i].idx)]));
                }
            }
        }
        out
    }
}

/// lodash-like merge: objects recurse, arrays align by index, otherwise the
/// source wins. `override_empty` keeps the target when the source is
/// null/undefined/"" (n8n's "Minimize Empty Fields").
fn merge_json(
    target: &Value,
    source: &Value,
    deep: bool,
    override_empty: bool,
    depth: usize,
) -> Value {
    if depth > 32 {
        return source.clone();
    }
    match (target, source) {
        (Value::Object(base), Value::Object(over)) => {
            let mut out = base.clone();
            for (key, value) in over {
                if override_empty && (value.is_null() || value.as_str() == Some("")) {
                    continue;
                }
                let merged = match out.get(key) {
                    Some(existing) if deep => {
                        merge_json(existing, value, deep, override_empty, depth + 1)
                    }
                    _ => value.clone(),
                };
                out.insert(key.clone(), merged);
            }
            Value::Object(out)
        }
        (Value::Array(base), Value::Array(over)) if deep => {
            let mut out = base.clone();
            for (i, value) in over.iter().enumerate() {
                match out.get_mut(i) {
                    Some(existing) => {
                        *existing = merge_json(existing, value, deep, override_empty, depth + 1);
                    }
                    None => out.push(value.clone()),
                }
            }
            Value::Array(out)
        }
        _ => source.clone(),
    }
}

impl Node for Merge {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let ports: Vec<Vec<PortItem>> = (0..self.ports.max(2))
                .map(|p| self.port_items(input, p))
                .collect();
            let out = match &self.plan {
                Plan::Append => ports
                    .iter()
                    .enumerate()
                    .flat_map(|(port, items)| {
                        items
                            .iter()
                            .map(move |p| row(p.json.clone(), vec![stamp(port, p.idx)]))
                    })
                    .collect::<Vec<_>>(),
                Plan::Choose(which) => match which {
                    Choose::Input1 => ports[0]
                        .iter()
                        .map(|p| row(p.json.clone(), vec![stamp(0, p.idx)]))
                        .collect(),
                    Choose::Input2 => ports[1]
                        .iter()
                        .map(|p| row(p.json.clone(), vec![stamp(1, p.idx)]))
                        .collect(),
                    // n8n 在这里输出一条空 item，但把两侧所有 item 的 pairedItem 全部挂上，
                    // `$('上游节点').item` 才能继续解析；我们额外带上 `input` 端口号。
                    Choose::Empty => {
                        let mut paired_items = Vec::new();
                        for (port, items) in ports.iter().enumerate().take(2) {
                            for item in items {
                                paired_items.push(stamp(port, item.idx));
                            }
                        }
                        if paired_items.is_empty() {
                            paired_items.push(json!({"item":0}));
                        }
                        vec![json!({"json":{},"pairedItem":paired_items})]
                    }
                },
                Plan::ByPosition { include_unpaired } => {
                    let (one, two) = (&ports[0], &ports[1]);
                    if one.is_empty() || two.is_empty() {
                        // n8n：一侧完全没有数据时，把有数据的那侧原样返回。
                        one.iter()
                            .map(|p| row(p.json.clone(), vec![stamp(0, p.idx)]))
                            .chain(
                                two.iter()
                                    .map(|p| row(p.json.clone(), vec![stamp(1, p.idx)])),
                            )
                            .collect()
                    } else {
                        let count = if *include_unpaired {
                            one.len().max(two.len())
                        } else {
                            one.len().min(two.len())
                        };
                        let mut rows = Vec::with_capacity(count);
                        for i in 0..count {
                            let paired = |a: &PortItem, b: &PortItem| -> Vec<Value> {
                                if self.prefer_input1 {
                                    vec![stamp(1, b.idx), stamp(0, a.idx)]
                                } else {
                                    vec![stamp(0, a.idx), stamp(1, b.idx)]
                                }
                            };
                            match (one.get(i), two.get(i)) {
                                (Some(a), Some(b)) => {
                                    rows.push(row(self.combine(&a.json, &b.json), paired(a, b)));
                                }
                                (Some(a), None) => {
                                    rows.push(row(a.json.clone(), vec![stamp(0, a.idx)]));
                                }
                                (None, Some(b)) => {
                                    rows.push(row(b.json.clone(), vec![stamp(1, b.idx)]));
                                }
                                (None, None) => {}
                            }
                        }
                        rows
                    }
                }
                Plan::Multiplex => {
                    // n8n 在 preferInput1 时把两个输入整体换位，再套「外层输入 1、内层输入 2」
                    // 的双重循环，所以输出顺序也跟着换——这里照抄，别自作聪明保持原顺序。
                    let (outer_port, inner_port) = if self.prefer_input1 { (1, 0) } else { (0, 1) };
                    let (outer, inner) = (&ports[outer_port], &ports[inner_port]);
                    let mut rows = Vec::new();
                    // 换位后 outer 是输入 2、inner 是输入 1，所以合并时参数顺序也要换回来
                    for a in outer {
                        for b in inner {
                            let merged = if self.prefer_input1 {
                                self.combine(&b.json, &a.json)
                            } else {
                                self.combine(&a.json, &b.json)
                            };
                            rows.push(row(
                                merged,
                                vec![stamp(outer_port, a.idx), stamp(inner_port, b.idx)],
                            ));
                            if rows.len() > 100_000 {
                                return Err("merge multiplex exceeds 100000 items".into());
                            }
                        }
                    }
                    rows
                }
                Plan::ByFields {
                    pairs,
                    join,
                    from,
                    all_matches,
                } => self.by_fields(pairs, *join, *from, *all_matches, &ports[0], &ports[1]),
            };
            Ok(vec![out])
        })
    }
}

pub(super) fn wait_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.wait",
        build_wait,
        json!({
            "title":"等待","caption":"Wait","desc":"暂停执行指定时长后继续（阻塞上限 30 秒）","version":2.1,"group":"flow",
            "defaults":{"resume":"timeInterval","amount":1,"unit":"seconds","options":{}},
            "properties":[
                {"name":"resume","label":"恢复方式","type":"select","options":[["timeInterval","指定间隔后"],["specificTime","到指定时间"]]},
                {"name":"amount","label":"等待数量","type":"number","show":{"resume":"timeInterval"}},
                {"name":"unit","label":"单位","type":"select","show":{"resume":"timeInterval"},"options":[["seconds","秒"],["minutes","分钟"],["hours","小时"],["days","天"]]},
                {"name":"dateTime","label":"恢复时间","type":"string","show":{"resume":"specificTime"},"help":"ISO 8601 时间或表达式"}
            ]
        }),
    )
}

const WAIT_CAP_MS: u64 = 30_000;

enum Resume {
    Interval {
        amount: Parameters,
        unit: Parameters,
    },
    At(Parameters),
}

struct Wait {
    resume: Resume,
}

fn unit_millis(unit: &str) -> Result<f64, String> {
    match unit {
        "seconds" => Ok(1_000.),
        "minutes" => Ok(60_000.),
        "hours" => Ok(3_600_000.),
        "days" => Ok(86_400_000.),
        other => Err(format!("unsupported wait unit {other}")),
    }
}

fn until(target: &str) -> Result<u64, String> {
    let target = chrono::DateTime::parse_from_rfc3339(target.trim())
        .map_err(|_| "expected an ISO 8601 dateTime")?
        .with_timezone(&chrono::Utc);
    let now = chrono::Utc::now();
    Ok(if target <= now {
        0
    } else {
        (target - now).num_milliseconds().max(0) as u64
    })
}

fn build_wait(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let resume = match p["resume"].as_str().unwrap_or("timeInterval") {
        "timeInterval" => {
            let amount = Parameters::fields(&[p["amount"].clone()])?;
            let unit = Parameters::fields(&[p.get("unit").cloned().unwrap_or(json!("hours"))])?;
            // 字面量在准入期就能算出超限，别等执行时才 sleep 30 秒再报错
            if let (Some(amount), Some(unit)) =
                (p["amount"].as_f64(), p["unit"].as_str().or(Some("hours")))
            {
                let millis = (amount.max(0.) * unit_millis(unit)?) as u64;
                if millis > WAIT_CAP_MS {
                    return Err(format!(
                        "wait exceeds the 30s blocking cap ({millis}ms); longer waits need scheduler wakeup"
                    ));
                }
            }
            Resume::Interval { amount, unit }
        }
        "specificTime" => {
            let text = p["dateTime"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("expected a dateTime for resume: specificTime")?;
            if text.starts_with('=') && text.contains("{{") {
                Resume::At(Parameters::fields(&[json!(text)])?)
            } else {
                let literal = text.trim().trim_start_matches('=');
                let millis = until(literal)?;
                if millis > WAIT_CAP_MS {
                    return Err(format!(
                        "wait exceeds the 30s blocking cap ({millis}ms); longer waits need scheduler wakeup"
                    ));
                }
                Resume::At(Parameters::fields(&[json!(literal)])?)
            }
        }
        other => {
            return Err(format!(
                "wait resume `{other}` is not supported（webhook / form 恢复需要持久化唤醒）"
            ));
        }
    };
    Ok(Box::new(Wait { resume }))
}

fn first_bound(bound: &[Vec<Value>]) -> Value {
    bound
        .first()
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or(Value::Null)
}

impl Node for Wait {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let millis = match &self.resume {
                Resume::Interval { amount, unit } => {
                    let amount = first_bound(&amount.bind(ctx, input, false)?);
                    let unit = first_bound(&unit.bind(ctx, input, false)?);
                    let amount = amount
                        .as_f64()
                        .ok_or_else(|| format!("wait amount must be a number, got {amount}"))?
                        .max(0.);
                    let unit = unit
                        .as_str()
                        .ok_or_else(|| format!("wait unit must be a string, got {unit}"))?;
                    (amount * unit_millis(unit)?) as u64
                }
                Resume::At(date) => {
                    let date = first_bound(&date.bind(ctx, input, false)?);
                    let text = date
                        .as_str()
                        .ok_or_else(|| "wait dateTime must be an ISO 8601 string".to_owned())?;
                    until(text)?
                }
            };
            if millis > WAIT_CAP_MS {
                return Err(format!(
                    "wait exceeds the 30s blocking cap ({millis}ms); longer waits need scheduler wakeup"
                ));
            }
            if millis > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            }
            Ok(vec![
                input
                    .iter()
                    .enumerate()
                    .map(|(i, v)| paired(v, i))
                    .collect(),
            ])
        })
    }
}

pub(super) fn stop_and_error_spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.stopAndError",
        build_stop,
        json!({
            "title":"报错终止","caption":"Stop and Error","desc":"以指定错误信息终止执行","version":1,"group":"flow",
            "defaults":{"errorType":"errorMessage","errorMessage":"This execution was stopped!","options":{}},
            "properties":[
                {"name":"errorType","label":"错误类型","type":"select","options":[["errorMessage","错误信息"]]},
                {"name":"errorMessage","label":"错误信息","type":"string","required":true}
            ]
        }),
    )
}

struct Stop(Parameters);

fn build_stop(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    match p["errorType"].as_str().unwrap_or("errorMessage") {
        "errorMessage" => {}
        "errorObject" => {
            return Err(
                "stopAndError errorType=errorObject is not supported（本引擎的错误是字符串，不能携带任意对象）"
                    .into(),
            );
        }
        other => return Err(format!("unsupported stopAndError errorType {other}")),
    }
    Ok(Box::new(Stop(Parameters::fields(&[
        p["errorMessage"].clone()
    ])?)))
}

impl Node for Stop {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let bound = self.0.bind(ctx, input, false)?;
            let message = match bound.first().and_then(|v| v.first()) {
                Some(Value::String(s)) => s.clone(),
                Some(v) if !v.is_null() => v.to_string(),
                _ => "This execution was stopped!".to_owned(),
            };
            Err(message)
        })
    }
}
