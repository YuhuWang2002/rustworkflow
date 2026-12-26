//! Rhai execution for task-runner nodes.
//!
//! Isolation comes from the process boundary, not from an in-process sandbox:
//! the runner has no database URL, no encryption key and no broker admin rights.
//! Inside the process the engine is additionally bounded (no `eval`, no I/O
//! modules, capped operations/strings/arrays and a wall-clock deadline).
use rhai::{Dynamic, Engine, Scope};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// n8n-style `$json` / `$items` spellings rewritten to valid Rhai identifiers.
/// Rhai identifiers cannot start with `$`, so the rewrite happens on the source
/// before evaluation; nothing else in the script is touched.
fn rewrite(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let name = match &source[i + 1..j] {
                "json" => "json",
                "items" => "items",
                "itemIndex" => "item_index",
                "execution" => "execution",
                "workflow" => "workflow",
                "now" => "now",
                _ => "",
            };
            if name.is_empty() {
                out.push('$');
                i += 1;
            } else {
                out.push_str(name);
                i = j;
            }
            continue;
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn engine(deadline: Duration) -> Engine {
    let mut engine = Engine::new();
    engine.set_max_operations(5_000_000);
    engine.set_max_string_size(1 << 20);
    engine.set_max_array_size(10_000);
    engine.set_max_map_size(4_096);
    engine.set_max_expr_depths(48, 32);
    engine.set_max_call_levels(48);
    // `eval` would let a script rebuild the API surface we just bounded.
    engine.disable_symbol("eval");
    engine.disable_symbol("Fn");
    engine.on_print(|_| {});
    engine.on_debug(|_, _, _| {});
    let until = Instant::now() + deadline;
    engine.on_progress(move |_| {
        if Instant::now() >= until {
            Some(Dynamic::from("task runner deadline exceeded"))
        } else {
            None
        }
    });
    engine
}

pub(super) fn run(task: &super::Code) -> Result<Value, String> {
    let engine = engine(Duration::from_secs(30));
    let ast = engine
        .compile(rewrite(&task.code))
        .map_err(|e| e.to_string())?;
    let c = &task.context;
    let mut scope = Scope::new();
    let dynval = |v: &Value| rhai::serde::to_dynamic(v).map_err(|e| e.to_string());
    scope.push_dynamic("items", dynval(&json!(task.items))?);
    scope.push_dynamic("execution", dynval(&c["executionId"])?);
    scope.push_dynamic(
        "workflow",
        dynval(&json!({"id":c["workflowId"],"name":c["workflowName"]}))?,
    );
    scope.push("now", chrono::Utc::now().timestamp_millis());
    let mut out = vec![];
    for (i, item) in task.items.iter().enumerate() {
        let mut local = scope.clone();
        local.push_dynamic("json", dynval(item)?);
        local.push("item_index", i as i64);
        let result = engine
            .eval_ast_with_scope::<Dynamic>(&mut local, &ast)
            .map_err(|e| e.to_string())?;
        let v = rhai::serde::from_dynamic(&result).map_err(|e| e.to_string())?;
        if !task.each {
            return Ok(v);
        }
        out.push(v);
    }
    Ok(Value::Array(out))
}
