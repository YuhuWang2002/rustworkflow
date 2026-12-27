//! Compile n8n workflow JSON on admission and again from the worker's immutable snapshot.
mod graph;
mod lineage;
mod nodes;
pub use nodes::catalog;
pub fn credential_type(node: &Value) -> Option<&'static str> {
    nodes::spec(node["type"].as_str()?)
        .ok()?
        .credential_type(node)
}
mod params;
mod postgres;
#[cfg(test)]
mod tests;

use chrono::Utc;
use futures_util::future::BoxFuture;
use graph::Plan;
pub use postgres::credential_ref;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

pub type Credentials = HashMap<(&'static str, String, bool), Value>;

/// 一个 join 节点攒的输入：带 `inputPort` 标记的行、每个输入端口已到达的批次数、
/// 每个输入端口的 `source` 记录（供 `$('上游节点').item` 顺着 `pairedItem.input` 追溯）。
/// A join node's accumulated input: the tagged rows in arrival order, how many
/// times each input port has been delivered, and — per port — the provenance of
/// **each individual row**. A port can receive several batches from different
/// nodes or the same node run twice; keeping only "the last source of the port"
/// is what made a merged row resolve to a different record than the one it came
/// from (see `docs/fixes-0.8.2.md`).
type JoinBuffer = (Vec<Value>, Vec<usize>, Vec<Vec<Value>>);

/// How deep a workflow may call other workflows. n8n has no limit because the
/// recursion would be a queue round trip; ours runs inline, so the depth is the
/// only thing standing between a cycle and a worker that never returns.
pub(super) const MAX_SUBFLOW_DEPTH: u8 = 5;

/// Resolution of `EXECUTE_WORKFLOW` targets. The engine never touches the
/// database itself: the worker supplies this so credentials are resolved by the
/// same code path as the parent workflow and never enter the engine's snapshot.
pub trait Workflows: Send + Sync {
    fn resolve<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(Value, Credentials), String>>;
}

#[cfg(test)]
pub(super) struct NoWorkflows;
#[cfg(test)]
impl Workflows for NoWorkflows {
    fn resolve<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(Value, Credentials), String>> {
        let message = format!("sub-workflow {id} cannot be resolved here");
        Box::pin(async move { Err(message) })
    }
}

pub(super) struct Context<'a> {
    workflow: &'a Value,
    credentials: &'a Credentials,
    execution_id: &'a str,
    broker: &'a crate::tasks::Broker,
    workflows: &'a dyn Workflows,
    depth: u8,
    lineage: Option<lineage::Lineage<'a>>,
}

pub fn validate(workflow: &Value) -> Result<(), String> {
    Plan::parse(workflow).map(|_| ())
}

/// The caller supplies raw JSON objects and receives the n8n resultData object.
/// Secrets live only in Context. Neither the graph nor the trace is enriched with them.
#[cfg(test)]
async fn run(
    workflow: &Value,
    start: &str,
    items: &[Value],
    credentials: &Credentials,
    execution_id: &str,
) -> Value {
    run_with(
        workflow,
        start,
        items,
        credentials,
        execution_id,
        &crate::tasks::Broker::for_tests(),
        &NoWorkflows,
    )
    .await
}

pub async fn run_with(
    workflow: &Value,
    start: &str,
    items: &[Value],
    credentials: &Credentials,
    execution_id: &str,
    broker: &crate::tasks::Broker,
    workflows: &dyn Workflows,
) -> Value {
    let ctx = Context {
        workflow,
        credentials,
        execution_id,
        broker,
        workflows,
        depth: 0,
        lineage: None,
    };
    match execute(&ctx, start, items).await {
        Ok(result) => result,
        Err(message) => json!({"runData": {}, "error": {
            "name": "WorkflowOperationError", "message": message
        }}),
    }
}

pub(super) async fn execute(
    ctx: &Context<'_>,
    start: &str,
    items: &[Value],
) -> Result<Value, String> {
    let plan = Plan::parse(ctx.workflow)?;
    let first = plan
        .nodes
        .iter()
        .position(|node| node.name == start)
        .ok_or("unknown start node")?;
    if items.is_empty() || items.len() > 5000 || !items.iter().all(Value::is_object) {
        return Err("expected 1 to 5000 input objects".into());
    }
    let mut result = json!({"runData": {}});
    let mut runs = serde_json::Map::new();
    let no_rows: Vec<Value> = Vec::new();
    // Store only references to completed runs on the work list, even on wide fan-out.
    // Arrivals carry (upstream name, run, output port, input port) plus the
    // "this branch ended without rows" flag used for join propagation.
    let mut pending = VecDeque::from([(first, None::<(&str, usize, usize, usize)>, false)]);
    // Join-style nodes buffer every arrival until all declared inputs delivered.
    // Per input port we keep the arrival count and its `source` entry, because the
    // recorded provenance must name *each* predecessor: `$('node').item` resolves
    // through `pairedItem.input -> source[input]`.
    let mut joins: HashMap<usize, JoinBuffer> = HashMap::new();
    // Hoisted so the join input borrow survives to the end of the loop body.
    #[allow(unused_assignments)]
    let mut join_input: Vec<Value> = Vec::new();
    // 同样的借用原因：join 节点的 source 也要活到循环体结束
    #[allow(unused_assignments)]
    let mut join_source: Value = json!([]);
    let mut remaining = 16 * 1024 * 1024_usize;
    let mut remaining_rows = 100_000_usize;
    let mut index = 0;
    // 空分支传播的跳数上限：一路 token 会在每个分叉处复制，必须封顶。
    let mut empty_hops = 0_usize;
    while let Some((id, previous, empty)) = pending.pop_front() {
        // Pass-through chains have no I/O but must still yield to lease and timeout checks.
        tokio::task::yield_now().await;
        let node = &plan.nodes[id];
        if empty && node.join.is_none() {
            // 这条分支没有数据。n8n 会让下游节点带着空输入各跑一次；我们跳过没有
            // 意义的执行，但必须把「这一路到此为止」继续传下去——否则合流点永远
            // 等不到这一路，整个下游会被静默跳过，而执行还报 success。
            let Some((name, run, port, _)) = previous else {
                continue;
            };
            empty_hops += 1;
            if empty_hops > 100_000 {
                return Err("empty branch propagation exceeds 100000 hops".into());
            }
            for (out_port, targets) in node.next.iter().enumerate() {
                for (&next, &in_port) in targets.iter().zip(&node.next_in[out_port]) {
                    pending.push_back((next, Some((name, run, port, in_port)), true));
                }
            }
            continue;
        }
        let (mut input, source): (Vec<&Value>, Value) = match previous {
            None => (items.iter().collect(), json!([])),
            Some((name, run, port, in_port)) => {
                let rows = &runs[name][run]["data"]["main"][port];
                let rows = rows.as_array().unwrap_or(&no_rows);
                if node.join.is_some() {
                    // Join nodes collect every arrival tagged with its input
                    // port and only run once all declared inputs delivered.
                    let expected = node.join.as_deref().unwrap_or(&[]);
                    let (mut buffer, mut received, mut sources) =
                        joins.remove(&id).unwrap_or_else(|| {
                            (
                                Vec::new(),
                                vec![0; expected.len()],
                                vec![Vec::new(); expected.len()],
                            )
                        });
                    let first_row = buffer.len();
                    for row in rows {
                        if buffer.len() >= 100_000 {
                            return Err("merge input exceeds 100000 items".into());
                        }
                        let mut tagged = row.clone();
                        tagged["inputPort"] = json!(in_port);
                        buffer.push(tagged);
                    }
                    // 每一行单独记来源：同一个端口可能来好几批（多个上游、或同一
                    // 上游跑多次），只记「最后一次」会让合流后的配对指向别人的记录。
                    // `item` 是这一行在**上游那个输出端口里**的下标，溯源时直接用它。
                    if let Some(slot) = sources.get_mut(in_port) {
                        for offset in 0..buffer.len() - first_row {
                            slot.push(json!({
                                "previousNode": name, "previousNodeRun": run,
                                "previousNodeOutput": port, "item": offset
                            }));
                        }
                    }
                    received[in_port] += 1;
                    if !expected
                        .iter()
                        .zip(&received)
                        .all(|(want, got)| got >= want)
                    {
                        joins.insert(id, (buffer, received, sources));
                        continue;
                    }
                    join_input = buffer;
                    // 空端口保留 null 槽位：`pairedItem.input` 是端口号，压缩数组
                    // 会让输入 1 的来源跑到下标 0 上（`source[1] is missing`）。
                    join_source = Value::Array(
                        sources
                            .iter()
                            .map(|rows| match rows.first() {
                                Some(first) => json!({
                                    "previousNode": first["previousNode"],
                                    "previousNodeRun": first["previousNodeRun"],
                                    "previousNodeOutput": first["previousNodeOutput"],
                                    "rows": rows
                                }),
                                None => Value::Null,
                            })
                            .collect(),
                    );
                    (
                        join_input.iter().collect(),
                        std::mem::take(&mut join_source),
                    )
                } else {
                    let input = rows.iter().map(|row| &row["json"]).collect();
                    (
                        input,
                        json!([{"previousNode":name, "previousNodeOutput":port, "previousNodeRun":run}]),
                    )
                }
            }
        };
        if node.execute_once {
            input.truncate(1);
        }
        // The borrowed view is confined to this invocation. A retry sees the same lineage.
        let local = Context {
            lineage: Some(lineage::Lineage {
                runs: &runs,
                prev: previous.map(|(name, run, port, _in)| (name, run, port)),
                run: runs
                    .get(node.name)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
            }),
            ..*ctx
        };
        let start_time = Utc::now().timestamp_millis();
        let timer = Instant::now();
        let mut tries = 0_u32;
        let mut failure: Option<String> = None;
        let mut produced: Option<nodes::Outputs> = None;
        while tries < node.max_tries {
            tries += 1;
            let attempt = if node.disabled && node.spec.trigger {
                Err("trigger is disabled".to_string())
            } else {
                node.op.execute(&local, &input).await
            };
            match attempt {
                Ok(mut rows) => {
                    if node.disabled {
                        rows.resize_with(node.out_count, Vec::new);
                    }
                    if rows.len() != node.out_count {
                        // Structural, not transient: retrying cannot fix it.
                        failure = Some("node returned invalid output count".into());
                        break;
                    }
                    produced = Some(rows);
                    break;
                }
                Err(e) => {
                    failure = Some(e);
                    if tries < node.max_tries {
                        tokio::time::sleep(Duration::from_millis(node.wait_between_tries)).await;
                    }
                }
            }
        }
        let mut task = json!({
            "startTime":start_time,"executionTime":timer.elapsed().as_millis(),
            "executionIndex":index, "source":source,"hints":[],"tries":tries
        });
        index += 1;
        result["lastNodeExecuted"] = json!(node.name);
        let succeeded = produced.is_some();
        let rows = if let Some(mut rows) = produced {
            if node.always_output && rows.iter().all(Vec::is_empty) {
                rows[0].push(json!({"json":{}}));
            }
            task["executionStatus"] = json!("success");
            // The error output exists on successful runs too, but is empty.
            rows.resize_with(node.next.len(), Vec::new);
            rows
        } else {
            let message = failure.unwrap_or_else(|| "node produced no output".into());
            let error = json!({"name":"NodeOperationError","node":node.raw,"message":message});
            task["executionStatus"] = json!("error");
            task["error"] = error.clone();
            let Some(port) = node.error_port else {
                crate::metrics::node(node.spec.kind, timer.elapsed(), false);
                result["error"] = error;
                runs.entry(node.name)
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .ok_or("invalid internal run history")?
                    .push(task);
                break;
            };
            let mut rows = vec![Vec::new(); node.next.len()];
            if port == 0 {
                // Continue with the last valid input, keeping item pairing intact.
                rows[port] = input
                    .iter()
                    .enumerate()
                    .map(|(i, item)| json!({"json":item,"pairedItem":{"item":i}}))
                    .collect();
            } else {
                rows[port].push(json!({"json":{"error":{"name":"NodeOperationError","message":message}},"pairedItem":{"item":0}}));
            }
            rows
        };
        let node_runs = runs
            .entry(node.name)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or("invalid internal run history")?;
        let len = serde_json::to_vec(&rows).map_err(|e| e.to_string())?.len();
        let count = rows.iter().map(Vec::len).sum::<usize>();
        if len > remaining || count > remaining_rows {
            let message = if len > remaining {
                "execution output exceeds 16 MiB"
            } else {
                "execution output exceeds 100000 items"
            };
            let error = json!({"name":"NodeOperationError","node":node.raw,"message":message});
            task["executionStatus"] = json!("error");
            task["error"] = error.clone();
            result["error"] = error;
            node_runs.push(task);
            crate::metrics::node(node.spec.kind, timer.elapsed(), false);
            break;
        }
        remaining_rows -= count;
        remaining -= len;
        crate::metrics::node(node.spec.kind, timer.elapsed(), succeeded);
        let run = node_runs.len();
        let downstream = node
            .next
            .iter()
            .enumerate()
            .zip(&node.next_in)
            .zip(&rows)
            .flat_map(|(((port, targets), in_ports), items)| {
                let has_rows = !items.is_empty();
                targets
                    .iter()
                    .zip(in_ports.iter())
                    .map(move |(&next, &in_port)| {
                        // Every port of every target is notified. An empty one carries
                        // the "branch ended" flag: join nodes count it as an arrival,
                        // anything else passes it further down instead of dropping the
                        // whole subtree.
                        (next, Some((node.name, run, port, in_port)), !has_rows)
                    })
            });
        if plan.v1 {
            for task in downstream.rev() {
                pending.push_front(task);
            }
        } else {
            pending.extend(downstream);
        }
        task["data"]["main"] = Value::Array(rows.into_iter().map(Value::Array).collect());
        node_runs.push(task);
    }
    // 走到这里还没有触发过的合流点，说明它的输入端口没凑齐。以前这种情况直接
    // 当 success 返回，下游写库节点根本不会执行——必须报出来。
    if let Some((&id, (_, received, _))) = joins.iter().next() {
        let waiting = &plan.nodes[id];
        let expected = waiting.join.as_deref().unwrap_or(&[]);
        let missing: Vec<String> = expected
            .iter()
            .zip(received.iter())
            .enumerate()
            .filter(|(_, (want, got))| got < want)
            .map(|(port, (want, got))| format!("input {port} ({got}/{want} arrivals)"))
            .collect();
        return Err(format!(
            "{} never ran: {} did not deliver every input",
            waiting.name,
            missing.join(", ")
        ));
    }
    result["runData"] = Value::Object(runs);
    Ok(result)
}
