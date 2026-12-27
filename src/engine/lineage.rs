use super::Context;
use serde_json::{Map, Value};
use std::collections::HashSet;

const MAX_TRACE_STATES: usize = 100_000;

pub(super) struct Lineage<'a> {
    pub(super) runs: &'a Map<String, Value>,
    pub(super) prev: Option<(&'a str, usize, usize)>,
    pub(super) run: usize,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct State<'a> {
    node: &'a str,
    run: usize,
    port: usize,
    item: usize,
}

struct PairedParent {
    item: usize,
    input: Option<usize>,
}

impl<'a> Context<'a> {
    pub(super) fn run_index(&self) -> usize {
        self.lineage
            .as_ref()
            .map(|lineage| lineage.run)
            .unwrap_or(0)
    }

    pub(super) fn linked(&self, name: &str, index: usize) -> Result<&Value, String> {
        let lineage = self
            .lineage
            .as_ref()
            .ok_or_else(|| "lineage is unavailable".to_string())?;
        let prev = lineage
            .prev
            .ok_or_else(|| "lineage has no previous run".to_string())?;

        let start = State {
            node: prev.0,
            run: prev.1,
            port: prev.2,
            item: index,
        };

        let targets = trace_targets(lineage.runs, start, name)?;
        if targets.len() > 1 {
            return Err(format!(
                "ambiguous lineage for {name}: {} possible items（这一行合并了多条记录，\
                 `$('{name}').item` 指向不唯一；改用 `$('{name}').all()` 或先按记录拆开）",
                targets.len()
            ));
        }

        let state = &targets[0];
        let (run, task) = run_task(lineage.runs, state.node, Some(state.run))?;
        output_row(state.node, run, task, state.port, state.item)?
            .get("json")
            .ok_or_else(|| format!("{name} lineage record has no json field"))
    }

    pub(super) fn node_items(
        &self,
        name: &str,
        port: usize,
        run: Option<usize>,
    ) -> Result<&[Value], String> {
        let lineage = self
            .lineage
            .as_ref()
            .ok_or_else(|| "lineage is unavailable".to_string())?;
        let (actual_run, task) = run_task(lineage.runs, name, run)?;
        output_rows(name, actual_run, task, port)
    }

    pub(super) fn origins(
        result: &Value,
        last: &str,
        run: usize,
        index: usize,
        trigger: &str,
    ) -> Result<Vec<usize>, String> {
        let runs = result
            .get("runData")
            .and_then(Value::as_object)
            .ok_or_else(|| "result.runData is missing or invalid".to_string())?;

        let start = State {
            node: last,
            run,
            port: 0,
            item: index,
        };

        let states = trace_targets(runs, start, trigger)?;
        let mut indices = states
            .into_iter()
            .map(|state| state.item)
            .collect::<Vec<_>>();
        indices.sort_unstable();
        indices.dedup();
        Ok(indices)
    }
}

fn run_task<'a>(
    runs: &'a Map<String, Value>,
    node: &str,
    run: Option<usize>,
) -> Result<(usize, &'a Value), String> {
    let tasks = runs
        .get(node)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("node {node} has no run array"))?;

    let run = match run {
        Some(run) => run,
        None => tasks
            .len()
            .checked_sub(1)
            .ok_or_else(|| format!("node {node} has no runs"))?,
    };

    let task = tasks
        .get(run)
        .ok_or_else(|| format!("node {node} run {run} is out of bounds"))?;

    Ok((run, task))
}

fn port_array<'a>(
    node: &str,
    run: usize,
    task: &'a Value,
    port: usize,
) -> Result<&'a Vec<Value>, String> {
    let main = task
        .get("data")
        .and_then(|data| data.get("main"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{node} run {run} has no data.main array"))?;

    main.get(port)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{node} run {run} output port {port} is missing or invalid"))
}

fn output_rows<'a>(
    node: &str,
    run: usize,
    task: &'a Value,
    port: usize,
) -> Result<&'a [Value], String> {
    let rows = port_array(node, run, task, port)?;
    for row in rows {
        if !row.is_object() || row.get("json").is_none() {
            return Err(format!(
                "{node} run {run} port {port} contains a record without json"
            ));
        }
    }
    Ok(rows.as_slice())
}

fn output_row<'a>(
    node: &str,
    run: usize,
    task: &'a Value,
    port: usize,
    item: usize,
) -> Result<&'a Value, String> {
    let rows = port_array(node, run, task, port)?;
    let row = rows
        .get(item)
        .ok_or_else(|| format!("{node} run {run} port {port} item {item} is out of bounds"))?;

    if !row.is_object() || row.get("json").is_none() {
        return Err(format!(
            "{node} run {run} port {port} item {item} has no json field"
        ));
    }

    Ok(row)
}

fn index_value(value: Option<&Value>, field: &str) -> Result<usize, String> {
    let value = value.ok_or_else(|| format!("{field} is missing"))?;
    if value.is_null() {
        return Err(format!("{field} is null"));
    }

    value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| format!("{field} is not a valid unsigned integer"))
}

fn optional_index(value: Option<&Value>, field: &str) -> Result<usize, String> {
    match value {
        None | Some(Value::Null) => Ok(0),
        Some(value) => index_value(Some(value), field),
    }
}

fn paired_parents(row: &Value) -> Result<Vec<PairedParent>, String> {
    let paired = row
        .get("pairedItem")
        .ok_or_else(|| "pairedItem is missing".to_string())?;

    fn parse(value: &Value) -> Result<PairedParent, String> {
        match value {
            Value::Number(_) => Ok(PairedParent {
                item: index_value(Some(value), "pairedItem.item")?,
                input: None,
            }),
            Value::Object(object) => {
                let item = index_value(object.get("item"), "pairedItem.item")?;
                let input = match object.get("input") {
                    None | Some(Value::Null) => None,
                    Some(input) => Some(index_value(Some(input), "pairedItem.input")?),
                };
                Ok(PairedParent { item, input })
            }
            _ => Err("pairedItem must be a number, object, or array".to_string()),
        }
    }

    match paired {
        Value::Array(items) if items.is_empty() => Err("pairedItem array is empty".to_string()),
        Value::Array(items) => items.iter().map(parse).collect(),
        _ => Ok(vec![parse(paired)?]),
    }
}

/// Resolve one `pairedItem` entry to the concrete predecessor record.
///
/// `pairedItem.item` normally indexes the predecessor's output, so the port's
/// `source` entry is enough. A join node is different: one input port can carry
/// rows from several batches, so the engine records a `rows` list of per-row
/// provenance — then `item` indexes that list and the row names its own origin
/// and its index inside that origin's output.
fn source_for(task: &Value, input: Option<usize>, item: usize) -> Result<(&Value, usize), String> {
    let source = task
        .get("source")
        .ok_or_else(|| "source is missing".to_string())?;

    let entry = if let Some(sources) = source.as_array() {
        let port = input.unwrap_or(0);
        sources
            .get(port)
            .filter(|value| !value.is_null())
            .ok_or_else(|| format!("source[{port}] is missing"))?
    } else if source.is_object() {
        source
    } else {
        return Err("source must be an object or array".to_string());
    };

    match entry.get("rows").and_then(Value::as_array) {
        Some(rows) => {
            let row = rows.get(item).ok_or_else(|| {
                format!(
                    "source[{port}] has no record for item {item}",
                    port = input.unwrap_or(0)
                )
            })?;
            let at = match row.get("item") {
                Some(value) => index_value(Some(value), "source.rows[].item")?,
                None => item,
            };
            Ok((row, at))
        }
        None => Ok((entry, item)),
    }
}

fn trace_targets<'a>(
    runs: &'a Map<String, Value>,
    start: State<'a>,
    target: &str,
) -> Result<Vec<State<'a>>, String> {
    let mut visited = HashSet::new();
    let mut stack = vec![start];
    let mut found = Vec::new();

    while let Some(state) = stack.pop() {
        if !visited.insert(state.clone()) {
            continue;
        }

        if visited.len() + stack.len() > MAX_TRACE_STATES {
            return Err("lineage trace complexity limit exceeded".to_string());
        }

        let (run, task) = run_task(runs, state.node, Some(state.run))?;
        let row = output_row(state.node, run, task, state.port, state.item)?;

        if state.node == target {
            found.push(state);
            continue;
        }

        for parent in {
            // 没有 pairedItem 的行是溯源终点（例如手写 code 节点返回的裸 item），
            // 不是执行错误：少一条可追的路径而已。
            match paired_parents(row) {
                Ok(parents) => parents,
                Err(e) if e == "pairedItem is missing" => continue,
                Err(e) => return Err(e),
            }
        } {
            let (source, item) = source_for(task, parent.input, parent.item)?;
            let node = source
                .get("previousNode")
                .and_then(Value::as_str)
                .ok_or_else(|| "source.previousNode is missing".to_string())?;

            let next = State {
                node,
                run: optional_index(source.get("previousNodeRun"), "source.previousNodeRun")?,
                port: optional_index(
                    source.get("previousNodeOutput"),
                    "source.previousNodeOutput",
                )?,
                item,
            };

            if !visited.contains(&next) {
                stack.push(next);
            }
        }
    }

    if found.is_empty() {
        Err(format!("no paired lineage path reached {target}"))
    } else {
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, Lineage};
    use serde_json::{Map, Value, json};

    fn make_ctx<'a>(
        workflow: &'a Value,
        credentials: &'a super::super::Credentials,
        broker: &'a crate::tasks::Broker,
        workflows: &'a super::super::NoWorkflows,
        lineage: Option<Lineage<'a>>,
    ) -> Context<'a> {
        Context {
            workflow,
            credentials,
            execution_id: "lineage-test",
            broker,
            workflows,
            depth: 0,
            lineage,
        }
    }

    fn runs_fixture() -> Map<String, Value> {
        json!({
            "trig": [{
                "data": {
                    "main": [
                        [{"json": {"id": "t0"}}, {"json": {"id": "t1"}}],
                        [{"json": {"id": "alt-port"}}]
                    ]
                }
            }],
            "mid": [{
                "data": {"main": [[{"json": {"id": "m0"}, "pairedItem": 1}]]},
                "source": [{
                    "previousNode": "trig",
                    "previousNodeRun": 0,
                    "previousNodeOutput": 0
                }]
            }],
            "loop": [
                {
                    "data": {"main": [[{"json": {"id": "l0"}, "pairedItem": 0}]]},
                    "source": [{
                        "previousNode": "trig",
                        "previousNodeRun": 0,
                        "previousNodeOutput": 0
                    }]
                },
                {
                    "data": {"main": [[{"json": {"id": "l1"}, "pairedItem": 0}]]},
                    "source": [{
                        "previousNode": "loop",
                        "previousNodeRun": 0,
                        "previousNodeOutput": 0
                    }]
                }
            ],
            "b": [{
                "data": {"main": [[], [], [{"json": {"id": "b2"}}]]}
            }],
            "merge": [{
                "data": {"main": [[{
                    "json": {"id": "x"},
                    "pairedItem": {"item": 0, "input": 1}
                }]]},
                "source": [
                    {"previousNode": "a", "previousNodeRun": 0, "previousNodeOutput": 0},
                    {"previousNode": "b", "previousNodeRun": 0, "previousNodeOutput": 2}
                ]
            }],
            "fan": [{
                "data": {"main": [[{
                    "json": {"id": "f0"},
                    "pairedItem": [{"item": 0}, {"item": 1}]
                }]]},
                "source": [{
                    "previousNode": "trig",
                    "previousNodeRun": 0,
                    "previousNodeOutput": 0
                }]
            }],
            "dup": [{
                "data": {"main": [[{
                    "json": {"id": "d0"},
                    "pairedItem": [{"item": 0}, {"item": 0}]
                }]]},
                "source": [{
                    "previousNode": "trig",
                    "previousNodeRun": 0,
                    "previousNodeOutput": 0
                }]
            }],
            "end": [{
                "data": {"main": [[{"json": {"id": "e0"}, "pairedItem": 0}]]},
                "source": [{
                    "previousNode": "fan",
                    "previousNodeRun": 0,
                    "previousNodeOutput": 0
                }]
            }]
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn test_dependencies() -> (
        Value,
        super::super::Credentials,
        crate::tasks::Broker,
        super::super::NoWorkflows,
    ) {
        (
            json!({}),
            super::super::Credentials::new(),
            crate::tasks::Broker::for_tests(),
            super::super::NoWorkflows,
        )
    }

    #[test]
    fn linked_follows_runs_ports_and_pair_shapes() {
        let runs = runs_fixture();
        let (workflow, credentials, broker, workflows) = test_dependencies();

        let lineage = Lineage {
            runs: &runs,
            prev: Some(("mid", 0, 0)),
            run: 1,
        };
        let ctx = make_ctx(&workflow, &credentials, &broker, &workflows, Some(lineage));
        assert_eq!(ctx.linked("trig", 0).unwrap(), &json!({"id": "t1"}));

        let lineage = Lineage {
            runs: &runs,
            prev: Some(("loop", 1, 0)),
            run: 2,
        };
        let ctx = make_ctx(&workflow, &credentials, &broker, &workflows, Some(lineage));
        assert_eq!(ctx.linked("trig", 0).unwrap(), &json!({"id": "t0"}));

        let lineage = Lineage {
            runs: &runs,
            prev: Some(("merge", 0, 0)),
            run: 1,
        };
        let ctx = make_ctx(&workflow, &credentials, &broker, &workflows, Some(lineage));
        assert_eq!(ctx.linked("b", 0).unwrap(), &json!({"id": "b2"}));
    }

    #[test]
    fn linked_rejects_ambiguous_paths() {
        let runs = runs_fixture();
        let (workflow, credentials, broker, workflows) = test_dependencies();
        let lineage = Lineage {
            runs: &runs,
            prev: Some(("fan", 0, 0)),
            run: 1,
        };
        let ctx = make_ctx(&workflow, &credentials, &broker, &workflows, Some(lineage));

        let error = ctx.linked("trig", 0).unwrap_err();
        assert!(error.contains("ambiguous"));
    }
}
