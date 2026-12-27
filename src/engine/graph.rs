use super::nodes;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) struct Node<'a> {
    pub name: &'a str,
    pub raw: &'a Value,
    pub op: Box<dyn nodes::Node + 'a>,
    pub spec: &'static nodes::NodeSpec,
    pub next: Vec<Vec<usize>>,
    pub next_in: Vec<Vec<usize>>,
    pub join: Option<Vec<usize>>,
    pub out_count: usize,
    pub in_count: usize,
    pub disabled: bool,
    pub execute_once: bool,
    pub always_output: bool,
    /// None stops, Some(0) continues on the main port, otherwise use a dedicated port.
    pub error_port: Option<usize>,
    /// `retryOnFail` policy. Distinct from `rf_executions.attempts`, which is
    /// the queue's lease generation and must never be reused for node retries.
    pub max_tries: u32,
    pub wait_between_tries: u64,
}

impl<'a> Node<'a> {
    fn parse(raw: &'a Value, name: &'a str) -> Result<Self, String> {
        let flag = |key: &str| match raw.get(key) {
            None => Ok(false),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| format!("{key} must be boolean")),
        };
        let disabled = flag("disabled")?;
        let legacy = flag("continueOnFail")?;
        let retry = flag("retryOnFail")?;
        let max_tries = match (retry, raw.get("maxTries")) {
            (false, _) => 1,
            (true, None | Some(Value::Null)) => 3,
            (true, Some(v)) => v
                .as_u64()
                .filter(|n| (1..=10).contains(n))
                .ok_or("maxTries must be 1 to 10")? as u32,
        };
        let wait_between_tries = match (retry, raw.get("waitBetweenTries")) {
            (false, _) => 0,
            (true, None | Some(Value::Null)) => 1000,
            (true, Some(v)) => v
                .as_u64()
                .filter(|n| *n <= 60_000)
                .ok_or("waitBetweenTries must be 0 to 60000")?,
        };
        let kind = raw["type"].as_str().ok_or("missing node type")?;
        let spec = nodes::spec(kind)?;
        let out_count = spec
            .outputs_of
            .map(|f| f(raw))
            .unwrap_or(spec.outputs.len());
        let input_count = spec.inputs_of.map(|f| f(raw)).unwrap_or(1);
        let error_port = match raw.get("onError") {
            None if legacy => Some(0),
            None => None,
            Some(v) if v == "stopWorkflow" => None,
            Some(v) if v == "continueRegularOutput" => Some(0),
            Some(v) if v == "continueErrorOutput" => Some(out_count),
            _ => return Err("invalid onError policy".into()),
        };
        let op = if disabled {
            Box::new(nodes::Pass(false)) as Box<dyn nodes::Node>
        } else {
            (spec.build)(raw)?
        };
        Ok(Node {
            name,
            raw,
            op,
            spec,
            next: vec![Vec::new(); out_count + usize::from(error_port == Some(out_count))],
            next_in: vec![Vec::new(); out_count + usize::from(error_port == Some(out_count))],
            join: None,
            out_count,
            in_count: input_count,
            disabled,
            execute_once: !disabled && flag("executeOnce")?,
            always_output: !disabled && flag("alwaysOutputData")?,
            error_port,
            max_tries,
            wait_between_tries,
        })
    }
}

pub(super) struct Plan<'a> {
    pub nodes: Vec<Node<'a>>,
    pub v1: bool,
}

impl<'a> Plan<'a> {
    pub fn parse(workflow: &'a Value) -> Result<Self, String> {
        let raw = workflow["nodes"]
            .as_array()
            .ok_or("nodes must be an array")?;
        if !(1..=128).contains(&raw.len()) {
            return Err("expected 1 to 128 nodes".into());
        }
        let v1 = match workflow["settings"].get("executionOrder") {
            None => true,
            Some(v) if v == "v1" => true,
            Some(v) if v == "v0" => false,
            _ => return Err("executionOrder must be v0 or v1".into()),
        };

        let mut nodes = Vec::new();
        let mut names = HashMap::new();
        let mut ids = HashSet::new();
        // (target, input port, source) — resolved into join arrival budgets below.
        let mut join_edits: Vec<(usize, usize, usize)> = Vec::new();
        for node in raw {
            let name = node["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                .ok_or("node name must contain 1 to 256 bytes")?;
            if names.insert(name, nodes.len()).is_some() {
                return Err(format!("duplicate node name: {name}"));
            }
            if let Some(id) = node.get("id") {
                let id = id
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("invalid node id")?;
                if !ids.insert(id) {
                    return Err(format!("duplicate node id: {id}"));
                }
            }
            nodes.push(Node::parse(node, name).map_err(|e| format!("{name}: {e}"))?);
        }

        let connections = workflow["connections"]
            .as_object()
            .ok_or("connections must be an object")?;
        for (source, ports) in connections {
            let &from = names
                .get(source.as_str())
                .ok_or_else(|| format!("unknown source: {source}"))?;
            let ports = ports
                .as_object()
                .ok_or("node connections must be an object")?;
            if ports.is_empty() {
                continue;
            }
            let outputs = ports
                .get("main")
                .and_then(Value::as_array)
                .filter(|arr| arr.len() <= nodes[from].next.len() && ports.len() == 1)
                .ok_or_else(|| {
                    format!(
                        "{source}: unsupported output port (declare onError: continueErrorOutput for an error branch)"
                    )
                })?;
            for (port, edges) in outputs.iter().enumerate() {
                if edges.is_null() {
                    continue;
                }
                for edge in edges
                    .as_array()
                    .ok_or("expected an array of main connections")?
                {
                    if edge["type"] != "main" {
                        return Err("only main connections are supported".into());
                    }
                    let target = edge["node"].as_str().ok_or("missing destination node")?;
                    let &to = names
                        .get(target)
                        .ok_or_else(|| format!("unknown destination: {target}"))?;
                    if nodes[to].spec.trigger {
                        return Err(format!("trigger {target} cannot have an input"));
                    }
                    let in_port = edge["index"].as_u64().unwrap_or(0) as usize;
                    // Join-style nodes receive one input per declared port; every
                    // other node type only reads input 0.
                    let allowed = if nodes[to].spec.join_inputs {
                        nodes[to].in_count
                    } else {
                        1
                    };
                    if in_port >= allowed {
                        return Err(format!(
                            "{target}: only main inputs 0..{} are supported",
                            allowed.saturating_sub(1)
                        ));
                    }
                    // 连线的身份是 (源, 输出端口, 目标, 输入端口)。同一个输出接
                    // 到同一个 Merge 的两个输入端口是合法拓扑（n8n 也允许），只有
                    // 完全重复的连线才拒绝。
                    if nodes[from].next[port]
                        .iter()
                        .zip(&nodes[from].next_in[port])
                        .any(|(&t, &p)| t == to && p == in_port)
                    {
                        return Err(format!(
                            "duplicate connection: {source} -> {target} input {in_port}"
                        ));
                    }
                    nodes[from].next[port].push(to);
                    nodes[from].next_in[port].push(in_port);
                    if nodes[to].spec.join_inputs {
                        join_edits.push((to, in_port, from));
                    }
                }
                if v1 {
                    // Keep (target, input port) pairs aligned while ordering by position.
                    let mut pairs: Vec<(usize, usize)> = nodes[from].next[port]
                        .iter()
                        .zip(&nodes[from].next_in[port])
                        .map(|(&t, &p)| (t, p))
                        .collect();
                    pairs.sort_by(|&(a, _), &(b, _)| {
                        let pos = |idx: usize, axis: usize| {
                            raw[idx]["position"][axis].as_f64().unwrap_or(0.)
                        };
                        pos(a, 1)
                            .total_cmp(&pos(b, 1))
                            .then_with(|| pos(a, 0).total_cmp(&pos(b, 0)))
                    });
                    let (targets, inputs): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
                    nodes[from].next[port] = targets;
                    nodes[from].next_in[port] = inputs;
                }
            }
        }
        let mut costs = vec![None; nodes.len()];
        for i in 0..nodes.len() {
            visits(&nodes, &mut costs, i)?;
        }
        // A join node runs once every declared input has delivered the number of
        // arrivals its upstreams will produce. That budget is each upstream's own
        // execution count, not the subtree total `visits` reports.
        let mut parents: Vec<Vec<(usize, usize)>> = vec![Vec::new(); nodes.len()];
        for (from, node) in nodes.iter().enumerate() {
            for (port, targets) in node.next.iter().enumerate() {
                for (&to, &in_port) in targets.iter().zip(&node.next_in[port]) {
                    parents[to].push((from, in_port));
                }
            }
        }
        let mut own = vec![None; nodes.len()];
        for (to, in_port, from) in join_edits {
            let arrivals = own_runs(&nodes, &parents, &mut own, from).min(512);
            let ports = nodes[to].in_count;
            let join = nodes[to].join.get_or_insert_with(|| vec![0; ports]);
            if let Some(slot) = join.get_mut(in_port) {
                *slot += arrivals;
            }
        }
        Ok(Plan { nodes, v1 })
    }
}

// A converging node runs for each upstream arrival. Count paths before any SQL
// executes so a compact diamond chain cannot cause exponentially many writes.
fn visits(nodes: &[Node<'_>], costs: &mut [Option<usize>], i: usize) -> Result<usize, String> {
    match costs[i] {
        Some(0) => return Err(format!("cycle at node {}", nodes[i].name)),
        Some(n) => return Ok(n),
        None => costs[i] = Some(0),
    }
    let mut count = 1;
    for &child in nodes[i].next.iter().flatten() {
        count += visits(nodes, costs, child)?;
        if count > 512 {
            return Err("a single start may cause more than 512 node executions".into());
        }
    }
    costs[i] = Some(count);
    Ok(count)
}

/// How many times a node itself runs: triggers run once; join-style nodes fire
/// once per completed input set; anything else runs once per incoming arrival.
/// Memoized with a zero sentinel so cycles collapse pessimistically (the
/// `visits` budget still rejects real cycles outright).
fn own_runs(
    nodes: &[Node<'_>],
    parents: &[Vec<(usize, usize)>],
    memo: &mut [Option<usize>],
    i: usize,
) -> usize {
    if let Some(n) = memo[i] {
        return n;
    }
    memo[i] = Some(0);
    let count = if nodes[i].spec.trigger {
        1
    } else {
        let arrivals: usize = parents[i]
            .iter()
            .map(|&(p, _)| own_runs(nodes, parents, memo, p))
            .sum();
        if nodes[i].spec.join_inputs {
            usize::from(arrivals > 0)
        } else {
            arrivals
        }
    };
    memo[i] = Some(count);
    count
}
