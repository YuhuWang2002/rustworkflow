//! `n8n-nodes-base.executeWorkflow` and its paired trigger.
//!
//! n8n runs the child as a separate execution and waits for it; we run it
//! inline in the same worker (see `docs/engine.md` for the difference). What is
//! preserved is the contract that matters for portability: the child starts at
//! its `executeWorkflowTrigger`, receives the mapped items, and its last node's
//! `main[0]` becomes this node's output; `mode` selects one call for all items
//! or one call per item, and `workflowInputs.value` expressions are evaluated
//! per item exactly like the parent's other bindings.
use super::*;
use crate::engine::{MAX_SUBFLOW_DEPTH, params::Parameters};

const KIND: &str = "n8n-nodes-base.executeWorkflow";
const TRIGGER: &str = "n8n-nodes-base.executeWorkflowTrigger";

pub(super) fn execute_spec() -> NodeSpec {
    NodeSpec::new(
        KIND,
        build,
        json!({
            "title":"执行子工作流","caption":"Execute Sub-workflow","desc":"把另一个工作流当成一个节点复用","version":1.2,"group":"transform",
            "defaults":{"source":"database","mode":"once","options":{"waitForSubWorkflow":true}},
            "properties":[
                {"name":"source","label":"来源","type":"select","options":[["database","按 ID 选择工作流"],["parameter","内嵌工作流 JSON"]]},
                {"name":"workflowId","label":"工作流 ID","type":"string","required":true,"show":{"source":"database"},"help":"子工作流按最新保存的版本执行。ID 必须是静态值。"},
                {"name":"workflowJson","label":"工作流 JSON","type":"code","rows":8,"show":{"source":"parameter"},"help":"完整的工作流 JSON 对象。"},
                {"name":"workflowInputs.value","label":"输入映射（JSON 对象）","type":"mapping","rows":4,"placeholder":"{\"amount\":\"={{ $json.price }}\"}","help":"键是子工作流声明的字段名，值可以写 ={{ $json.x }}。"},
                {"name":"mode","label":"调用方式","type":"select","options":[["once","所有数据调用一次"],["each","每条数据各调用一次"]]},
                {"name":"options.waitForSubWorkflow","label":"返回子工作流的结果","type":"boolean","default":true,"help":"当前版本同步执行。关闭后仍会等待完成，但返回原始输入。"}
            ]
        }),
    )
}

pub(super) fn trigger_spec() -> NodeSpec {
    NodeSpec::trigger(
        TRIGGER,
        json!({
            "title":"被子工作流调用","caption":"Execute Workflow Trigger","desc":"由「执行子工作流」节点启动，输出调用方传入的数据","group":"trigger","version":1.1,
            "defaults":{"inputSource":"passthrough"},
            "properties":[
                {"name":"inputSource","label":"输入模式","type":"select","options":[["passthrough","接受所有数据"],["workflowInputs","按字段声明"],["jsonExample","按 JSON 示例"]]},
                {"name":"workflowInputs.values","label":"输入字段","type":"assignments","show":{"inputSource":"workflowInputs"},"help":"只声明字段名，类型仅用于编辑器提示。"},
                {"name":"jsonExample","label":"JSON 示例","type":"code","rows":5,"show":{"inputSource":"jsonExample"}}
            ]
        }),
    )
}

struct Execute {
    /// Database id, when `source=database`.
    id: Option<String>,
    /// Inline workflow, when `source=parameter`.
    doc: Option<Value>,
    /// `mode=each`: one child run per input item.
    each: bool,
    /// Parent asked for pass-through (`workflowInputs.mappingMode=passThrough`).
    passthrough: bool,
    names: Vec<String>,
    values: Option<Parameters>,
    wait: bool,
}

fn build(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let source = p["source"].as_str().unwrap_or("database");
    let each = match p["mode"].as_str().unwrap_or("once") {
        "once" => false,
        "each" => true,
        _ => return Err("unknown sub-workflow mode".into()),
    };
    let wait = p["options"]["waitForSubWorkflow"] != json!(false);
    let (id, doc) = match source {
        "database" => {
            // v1 exports a plain string, v1.1+ a resource locator object.
            let id = match &p["workflowId"] {
                Value::String(s) => s.trim().to_owned(),
                Value::Object(m) => m
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                _ => String::new(),
            };
            // An empty id is n8n's UI default, so it is rejected at run time
            // rather than at admission; only an expression is a hard error.
            if id.contains("{{") {
                return Err(
                    "workflowId must be a static id; expressions cannot select a sub-workflow"
                        .into(),
                );
            }
            (Some(id), None)
        }
        "parameter" => {
            let doc = match &p["workflowJson"] {
                Value::Object(_) => p["workflowJson"].clone(),
                Value::String(text) => serde_json::from_str(text.trim())
                    .map_err(|_| "workflowJson must be a workflow object or JSON text")?,
                _ => return Err("workflowJson is required when source=parameter".into()),
            };
            if doc["nodes"].as_array().is_none_or(Vec::is_empty) {
                return Err("workflowJson has no nodes".into());
            }
            (None, Some(doc))
        }
        other => return Err(format!("unsupported source: {other}")),
    };
    let mapping = &p["workflowInputs"];
    let passthrough = mapping["mappingMode"].as_str() == Some("passThrough");
    if !mapping["value"].is_null() && !mapping["value"].is_object() {
        return Err("workflowInputs.value must be an object containing named fields".into());
    }
    let mut names = Vec::new();
    let mut values = None;
    if let Some(map) = mapping["value"].as_object().filter(|m| !m.is_empty()) {
        let mut expressions = Vec::with_capacity(map.len());
        for (name, expression) in map {
            names.push(name.clone());
            expressions.push(expression.clone());
        }
        values = Some(Parameters::fields(&expressions)?);
    }
    Ok(Box::new(Execute {
        id,
        doc,
        each,
        passthrough,
        names,
        values,
        wait,
    }))
}

impl Node for Execute {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            // n8n skips the node entirely when nothing arrives.
            if input.is_empty() {
                return Ok(vec![Vec::new()]);
            }
            if ctx.depth >= MAX_SUBFLOW_DEPTH {
                return Err(format!(
                    "sub-workflow nesting deeper than {MAX_SUBFLOW_DEPTH} levels"
                ));
            }
            let (child, credentials) = self.resolve(ctx).await?;
            let (start, declared, passthrough) = trigger_of(&child)?;
            let passthrough = self.passthrough || (passthrough && self.values.is_none());
            // Bind against the full parent batch once, keeping the real $itemIndex.
            let call = self.child_items(ctx, &declared, passthrough, input)?;
            let label = self.id.as_deref().unwrap_or("inline");
            let mut lines = Vec::new();
            if self.each {
                let mut remaining = 16 * 1024 * 1024_usize;
                for (index, item) in call.iter().enumerate() {
                    let result = run_child(
                        ctx,
                        &child,
                        &credentials,
                        &start,
                        std::slice::from_ref(item),
                    )
                    .await
                    .map_err(|e| {
                        format!("Error executing workflow with item at index {index}: {e}")
                    })?;
                    let output = last_output(&result)?;
                    let output = if self.wait {
                        output
                    } else {
                        vec![json!({"json":input[index]})]
                    };
                    for mut value in output {
                        value["pairedItem"] = json!({"item": index});
                        tag(&mut value, label);
                        remaining = remaining
                            .checked_sub(value.to_string().len())
                            .ok_or("sub-workflow output exceeds 16 MiB")?;
                        if lines.len() >= 100_000 {
                            return Err("sub-workflow output exceeds 100000 items".into());
                        }
                        lines.push(value);
                    }
                }
            } else {
                let result = run_child(ctx, &child, &credentials, &start, &call).await?;
                let mut produced = last_output(&result)?;
                if self.wait {
                    let last = result["lastNodeExecuted"]
                        .as_str()
                        .ok_or("missing child output node")?;
                    let run = result["runData"][last]
                        .as_array()
                        .and_then(|v| v.len().checked_sub(1))
                        .ok_or("missing child run")?;
                    for (index, value) in produced.iter_mut().enumerate() {
                        // Each child run owns its own indexes, never expose those as parent indexes.
                        let origins = Context::origins(&result, last, run, index, &start)?;
                        value["pairedItem"] = match origins.as_slice() {
                            [i] => json!({"item": i}),
                            _ => Value::Array(
                                origins.into_iter().map(|i| json!({"item":i})).collect(),
                            ),
                        };
                        tag(value, label);
                    }
                    lines = produced;
                } else {
                    // n8n hands the input items straight back and lets the child
                    // finish on its own. We cannot defer work without a queue
                    // round trip, so the child has already completed above and
                    // the caller still gets its own items, as n8n returns them.
                    lines = input
                        .iter()
                        .enumerate()
                        .map(|(index, value)| {
                            let mut item = json!({"json": value});
                            item["pairedItem"] = json!({"item": index});
                            tag(&mut item, label);
                            item
                        })
                        .collect();
                }
            }
            Ok(vec![lines])
        })
    }
}

impl Execute {
    fn resolve<'a>(
        &'a self,
        ctx: &'a Context<'_>,
    ) -> BoxFuture<'a, Result<(Value, crate::engine::Credentials), String>> {
        Box::pin(async move {
            if let Some(doc) = &self.doc {
                return Ok((doc.clone(), ctx.credentials.clone()));
            }
            let id = self.id.as_deref().unwrap_or_default();
            if id.is_empty() {
                return Err("workflowId is required when source=database".into());
            }
            ctx.workflows.resolve(id).await
        })
    }

    /// Turn parent input into the child's input items. Falls back to pass-through
    /// whenever neither side declared fields, so an exported workflow that left
    /// `workflowInputs` at its UI initialisation state still runs.
    fn child_items(
        &self,
        ctx: &Context<'_>,
        declared: &[String],
        passthrough: bool,
        input: &[&Value],
    ) -> Result<Vec<Value>, String> {
        if passthrough || (self.names.is_empty() && declared.is_empty()) {
            return Ok(input.iter().map(|item| (*item).clone()).collect());
        }
        let names: &[String] = if self.names.is_empty() {
            declared
        } else {
            &self.names
        };
        let Some(values) = &self.values else {
            return Ok(input
                .iter()
                .map(|item| {
                    let mut out = serde_json::Map::new();
                    for name in names {
                        if let Some(value) = item.get(name) {
                            out.insert(name.clone(), value.clone());
                        }
                    }
                    Value::Object(out)
                })
                .collect());
        };
        if values.len() != names.len() {
            return Err("workflowInputs names and values disagree".into());
        }
        Ok(values
            .bind(ctx, input, false)?
            .into_iter()
            .map(|row| {
                let out: serde_json::Map<String, Value> = names.iter().cloned().zip(row).collect();
                Value::Object(out)
            })
            .collect())
    }
}

/// Locate the child's entry point and learn its declared inputs.
fn trigger_of(child: &Value) -> Result<(String, Vec<String>, bool), String> {
    let nodes = child["nodes"]
        .as_array()
        .filter(|nodes| !nodes.is_empty())
        .ok_or("sub-workflow has no nodes")?;
    let mut found = nodes.iter().filter(|node| node["type"] == TRIGGER);
    let trigger = found
        .next()
        .ok_or("sub-workflow has no executeWorkflowTrigger node")?;
    if found.next().is_some() {
        return Err("sub-workflow has more than one executeWorkflowTrigger".into());
    }
    let name = trigger["name"]
        .as_str()
        .ok_or("executeWorkflowTrigger has no name")?
        .to_owned();
    let p = &trigger["parameters"];
    let passthrough = p["inputSource"].as_str() == Some("passthrough");
    let mut declared = Vec::new();
    if !passthrough {
        if let Some(values) = p["workflowInputs"]["values"].as_array() {
            declared.extend(
                values
                    .iter()
                    .filter_map(|v| v["name"].as_str().map(str::to_owned)),
            );
        }
        if declared.is_empty()
            && let Some(example) = p["jsonExample"].as_str()
            && let Ok(Value::Object(map)) = serde_json::from_str(example)
        {
            declared.extend(map.keys().cloned());
        }
    }
    Ok((name, declared, passthrough))
}

async fn run_child(
    ctx: &Context<'_>,
    child: &Value,
    credentials: &crate::engine::Credentials,
    start: &str,
    items: &[Value],
) -> Result<Value, String> {
    let nested = Context {
        workflow: child,
        credentials,
        execution_id: ctx.execution_id,
        broker: ctx.broker,
        workflows: ctx.workflows,
        depth: ctx.depth + 1,
        lineage: None,
    };
    super::super::execute(&nested, start, items).await
}

/// The child's last node, port 0. Extra ports of an `if`/`switch` tail are
/// dropped because n8n's node declares a single main output.
fn last_output(result: &Value) -> Result<Vec<Value>, String> {
    if let Some(error) = result.get("error") {
        return Err(error["message"]
            .as_str()
            .unwrap_or("sub-workflow failed")
            .to_owned());
    }
    let last = result["lastNodeExecuted"]
        .as_str()
        .ok_or("sub-workflow produced no output")?;
    Ok(result["runData"][last]
        .as_array()
        .and_then(|runs| runs.last())
        .and_then(|run| run["data"]["main"][0].as_array())
        .cloned()
        .unwrap_or_default())
}

fn tag(item: &mut Value, workflow: &str) {
    if workflow.is_empty() {
        return;
    }
    item["metadata"]["subExecution"]["workflowId"] = json!(workflow);
}
