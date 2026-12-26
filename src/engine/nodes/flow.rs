//! Flow-control family: switch, merge, wait, stopAndError.
//!
//! `switch` uses dynamic output ports (one per rule plus an optional fallback),
//! and `merge` joins several input ports — both rely on engine support driven by
//! `NodeSpec::outputs_of` / `NodeSpec::inputs_of` (`join_inputs`).

use super::condition::RuleSet;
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
                "properties":[
                    {"name":"mode","label":"合并方式","type":"select","options":[["append","追加"],["chooseBranch","选一条分支"],["combineByFields","按字段合并"],["combineByPosition","按位置合并"],["combineAll","笛卡尔组合"]]},
                    {"name":"numberInputs","label":"输入数量","type":"number","show":{"mode":"append"}},
                    {"name":"fieldsToMatchString","label":"匹配字段","type":"string","show":{"mode":"combineByFields"},"help":"逗号分隔的字段名，如 id,code"}
                ]
            }),
        )
    }
}

/// `append` allows 2..=4 inputs; every other mode uses exactly 2.
fn merge_inputs(raw: &Value) -> usize {
    if raw["parameters"]["mode"].as_str() == Some("append") {
        raw["parameters"]["numberInputs"]
            .as_u64()
            .map(|n| (n as usize).clamp(2, 4))
            .unwrap_or(2)
    } else {
        2
    }
}

struct Merge {
    mode: String,
    fields: Vec<String>,
    port_count: usize,
}

fn build_merge(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let mode = p["mode"].as_str().unwrap_or("append").to_owned();
    if !matches!(
        mode.as_str(),
        "append"
            | "chooseBranch"
            | "combineByFields"
            | "combineByPosition"
            | "combineAll"
            | "combine" // legacy alias for combineByFields
    ) {
        return Err(format!("unsupported merge mode {mode}"));
    }
    let mode = if mode == "combine" {
        "combineByFields".to_owned()
    } else {
        mode
    };
    if mode == "append" {
        let inputs = p["numberInputs"].as_u64().unwrap_or(2);
        if !(2..=4).contains(&inputs) {
            return Err("numberInputs must be 2 to 4".into());
        }
    }
    let mut fields = vec![];
    if mode == "combineByFields" {
        let spec = p["fieldsToMatchString"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("expected fieldsToMatchString for combineByFields")?;
        fields = spec
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .take(8)
            .collect();
        if fields.is_empty() {
            return Err("expected at least one match field".into());
        }
    }
    Ok(Box::new(Merge {
        mode,
        fields,
        port_count: merge_inputs(raw),
    }))
}

/// Join-node input contract: each element is `{"json":…, "pairedItem":…, "inputPort":p}`.
impl Merge {
    fn port_items(&self, input: &[&Value], port: usize) -> Vec<(Value, Option<Value>)> {
        input
            .iter()
            .filter(|v| v.get("inputPort").and_then(Value::as_u64) == Some(port as u64))
            .map(|v| (v["json"].clone(), v.get("pairedItem").cloned()))
            .collect()
    }

    fn wrap(&self, json: Value, paired_item: Option<&Value>) -> Value {
        match paired_item {
            Some(p) if p.is_object() => json!({"json":json,"pairedItem":p}),
            _ => json!({"json":json,"pairedItem":{"item":0}}),
        }
    }

    fn merge_object(a: &Value, b: &Value) -> Value {
        let mut out = match a {
            Value::Object(o) => o.clone(),
            _ => serde_json::Map::new(),
        };
        if let Value::Object(o) = b {
            for (k, v) in o {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Object(out)
    }

    fn match_key(&self, v: &Value) -> String {
        self.fields
            .iter()
            .map(|f| v.get(f).unwrap_or(&Value::Null).to_string())
            .collect::<Vec<_>>()
            .join("\u{1}")
    }
}

impl Node for Merge {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let ports: Vec<Vec<(Value, Option<Value>)>> = (0..self.port_count.max(2))
                .map(|p| self.port_items(input, p))
                .collect();
            let out = match self.mode.as_str() {
                "append" => ports
                    .iter()
                    .flatten()
                    .map(|(json, paired)| self.wrap(json.clone(), paired.as_ref()))
                    .collect::<Vec<_>>(),
                "chooseBranch" => ports[0]
                    .iter()
                    .map(|(json, paired)| self.wrap(json.clone(), paired.as_ref()))
                    .collect(),
                "combineByPosition" => ports[0]
                    .iter()
                    .zip(ports[1].iter())
                    .map(|((x, px), (y, _))| self.wrap(Self::merge_object(x, y), px.as_ref()))
                    .collect(),
                "combineAll" => ports[0]
                    .iter()
                    .flat_map(|(x, px)| {
                        ports[1]
                            .iter()
                            .map(move |(y, _)| self.wrap(Self::merge_object(x, y), px.as_ref()))
                    })
                    .take(100_000)
                    .collect(),
                _ => {
                    // combineByFields: hash input 1 by match fields, look up input 0 items.
                    let index: std::collections::HashMap<String, Vec<(Value, Option<Value>)>> = {
                        let mut m = std::collections::HashMap::new();
                        for item in &ports[1] {
                            let key = self.match_key(&item.0);
                            m.entry(key).or_insert_with(Vec::new).push(item.clone());
                        }
                        m
                    };
                    ports[0]
                        .iter()
                        .filter_map(|(x, px)| {
                            let key = self.match_key(x);
                            index.get(&key).map(|hits| {
                                let (y, _) = &hits[0];
                                self.wrap(Self::merge_object(x, y), px.as_ref())
                            })
                        })
                        .collect()
                }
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
            "defaults":{"resume":"timeInterval","amount":5,"unit":"seconds","options":{}},
            "properties":[
                {"name":"resume","label":"恢复方式","type":"select","options":[["timeInterval","指定间隔后"],["specificTime","到指定时间"]]},
                {"name":"amount","label":"等待数量","type":"number","show":{"resume":"timeInterval"}},
                {"name":"unit","label":"单位","type":"select","show":{"resume":"timeInterval"},"options":[["seconds","秒"],["minutes","分钟"],["hours","小时"],["days","天"]]},
                {"name":"dateTime","label":"恢复时间","type":"string","show":{"resume":"specificTime"},"help":"ISO 8601 时间或表达式"}
            ]
        }),
    )
}

struct Wait {
    millis: u64,
}

fn build_wait(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    const CAP: u64 = 30_000;
    let millis = match p["resume"].as_str().unwrap_or("timeInterval") {
        "timeInterval" => {
            let amount = p["amount"].as_f64().unwrap_or(1.).max(0.);
            let factor = match p["unit"].as_str().unwrap_or("hours") {
                "seconds" => 1_000.,
                "minutes" => 60_000.,
                "hours" => 3_600_000.,
                "days" => 86_400_000.,
                _ => return Err("unsupported wait unit".into()),
            };
            (amount * factor) as u64
        }
        "specificTime" => {
            let text = p["dateTime"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("expected a dateTime for resume: specificTime")?;
            let text = text.trim().trim_start_matches('=');
            let target = chrono::DateTime::parse_from_rfc3339(text)
                .map_err(|_| "expected an ISO 8601 dateTime")?
                .with_timezone(&chrono::Utc);
            let now = chrono::Utc::now();
            if target <= now {
                0
            } else {
                (target - now).num_milliseconds().max(0) as u64
            }
        }
        _ => return Err("only timeInterval and specificTime resume modes are supported".into()),
    };
    if millis > CAP {
        return Err(format!(
            "wait exceeds the 30s blocking cap ({millis}ms); longer waits need scheduler wakeup"
        ));
    }
    Ok(Box::new(Wait { millis }))
}

impl Node for Wait {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            if self.millis > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.millis)).await;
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
            "defaults":{"errorMessage":"This execution was stopped!"},
            "properties":[{"name":"errorMessage","label":"错误信息","type":"string","required":true}]
        }),
    )
}

struct Stop(Parameters);

fn build_stop(raw: &Value) -> Compiled<'_> {
    let message = raw["parameters"]["errorMessage"].clone();
    Ok(Box::new(Stop(Parameters::fields(&[message])?)))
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
