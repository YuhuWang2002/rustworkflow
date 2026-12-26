//! Only the runner launches interpreters. One disposable process per job so
//! dropping the future on timeout/disconnect also kills CPU-bound code.
use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub enum Language {
    JavaScript,
    Python,
    Rhai,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Code {
    pub language: Language,
    pub code: String,
    pub each: bool,
    pub items: Vec<Value>,
    pub context: Value,
}
const MAX_BYTES: usize = 8 * 1024 * 1024;

impl Task for Code {
    const KIND: &'static str = "core.code.v1";
    type Result = Vec<Value>;
    async fn execute(self) -> Output<Self::Result> {
        if self.code.len() > 65536 || self.items.len() > 5000 {
            return Err("Code input too large".into());
        }
        let mut command = match self.language {
            Language::Python => {
                let mut cmd = Command::new("/usr/bin/python3");
                cmd.args(["-I", "-S", "-c", include_str!("python.py")]);
                cmd
            }
            _ => {
                // A running binary can be unlinked by a rolling deployment.
                // Pin each job to this runner's executable, including after replacement.
                #[cfg(target_os = "linux")]
                let mut cmd = Command::new("/proc/self/exe");
                #[cfg(not(target_os = "linux"))]
                let mut cmd = Command::new(
                    std::env::current_exe().map_err(|_| "runner executable unavailable")?,
                );
                cmd.arg("__script");
                cmd
            }
        };
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id();
            // SAFETY: only Linux prctl and getppid, no allocation or locks after fork.
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                        || libc::getppid() as u32 != parent
                    {
                        return Err(std::io::Error::from_raw_os_error(libc::ECHILD));
                    }
                    Ok(())
                });
            }
        }
        let mut child = command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Cannot start script interpreter: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap().take(MAX_BYTES as u64 + 1);
        let mut result = vec![];
        let input = serde_json::to_vec(&self).map_err(|_| "invalid script input")?;
        let write = async move { stdin.write_all(&input).await };
        tokio::try_join!(write, stdout.read_to_end(&mut result))
            .map_err(|_| "interpreter I/O failed")?;
        if result.len() > MAX_BYTES {
            return Err("script output exceeds 8 MiB".into());
        }
        let status = child.wait().await.map_err(|_| "interpreter unavailable")?;
        if !status.success() {
            return Err(
                "script process terminated (resource limit or interpreter unavailable)".into(),
            );
        }
        let value: Output<Value> =
            serde_json::from_slice(&result).map_err(|_| "invalid interpreter output")?;
        normalize(value?, self.items.len(), self.each)
    }
}
fn normalize(output: Value, count: usize, each: bool) -> Output<Vec<Value>> {
    let rows = match output {
        Value::Array(rows) => rows,
        Value::Null => vec![],
        value => vec![value],
    };

    if rows.len() > 5000 || (each && rows.len() != count) {
        return Err("invalid number of Code results".into());
    }

    let result_count = rows.len();
    let mut out = Vec::with_capacity(result_count);

    for (index, mut row) in rows.into_iter().enumerate() {
        if row.is_null() && each {
            continue;
        }

        if row.get("json").is_none() {
            row = json!({ "json": row });
        }

        if !row["json"].is_object() {
            return Err(format!("Code result {index} must be a JSON object"));
        }

        let paired_item = match row.get("pairedItem").cloned() {
            Some(pair) => {
                validate_paired_item(&pair, count, index)?;
                Some(pair)
            }
            None => infer_paired_item(index, count, result_count, each),
        };

        let mut item = json!({ "json": row["json"].take() });
        if let Some(pair) = paired_item {
            item["pairedItem"] = pair;
        }

        out.push(item);
    }

    Ok(out)
}

fn infer_paired_item(
    index: usize,
    input_count: usize,
    result_count: usize,
    each: bool,
) -> Option<Value> {
    if input_count == 1 {
        return Some(json!({"item":0}));
    }

    if each || result_count == input_count {
        return Some(json!({"item":index}));
    }

    None
}

fn validate_paired_item(
    pair: &Value,
    input_count: usize,
    result_index: usize,
) -> Result<(), String> {
    match pair {
        Value::Number(_) => validate_item_index(pair, input_count, result_index),
        Value::Object(fields) => {
            for key in fields.keys() {
                if key != "item" && key != "input" {
                    return Err(format!(
                        "Code result {result_index} has an unsupported pairedItem field {key}"
                    ));
                }
            }

            let Some(item) = fields.get("item") else {
                return Err(format!(
                    "Code result {result_index} pairedItem must contain an item index"
                ));
            };

            validate_item_index(item, input_count, result_index)?;

            if let Some(input) = fields.get("input")
                && input.as_u64() != Some(0)
            {
                return Err(format!(
                    "Code result {result_index} pairedItem input must be 0"
                ));
            }

            Ok(())
        }
        Value::Array(items)
            if !items.is_empty() && items.len() <= 5000 && !items.iter().any(Value::is_array) =>
        {
            for item in items {
                validate_paired_item(item, input_count, result_index)?;
            }
            Ok(())
        }
        _ => Err(format!(
            "Code result {result_index} has an invalid pairedItem"
        )),
    }
}

fn validate_item_index(
    value: &Value,
    input_count: usize,
    result_index: usize,
) -> Result<(), String> {
    let index = value
        .as_u64()
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(|| format!("Code result {result_index} has an invalid pairedItem index"))?;

    if index >= input_count {
        return Err(format!(
            "Code result {result_index} pairedItem index {index} is out of range 0..{input_count}"
        ));
    }

    Ok(())
}

pub fn child() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    for (resource, limit) in [
        (libc::RLIMIT_AS, 384 * 1024 * 1024),
        (libc::RLIMIT_CPU, 32),
        (libc::RLIMIT_CORE, 0),
    ] {
        let lim = libc::rlimit {
            rlim_cur: limit,
            rlim_max: limit,
        };
        // SAFETY: valid immutable rlimit, only in the single-threaded child.
        anyhow::ensure!(
            unsafe { libc::setrlimit(resource, &lim) } == 0,
            "cannot set resource limit"
        );
    }
    let task: Code = serde_json::from_reader(std::io::stdin().lock())?;
    let result = match task.language {
        Language::JavaScript => javascript(&task),
        Language::Rhai => super::rhai_vm::run(&task),
        Language::Python => Err("Python requires its isolated interpreter".into()),
    }
    .map_err(|s| s.chars().take(1024).collect::<String>());
    serde_json::to_writer(std::io::stdout().lock(), &result)?;
    Ok(())
}

fn javascript(task: &Code) -> Output<Value> {
    use rquickjs::{CatchResultExt, Context, Promise, Runtime};
    let rt = Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(96 * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    rt.set_interrupt_handler(Some(Box::new(move || std::time::Instant::now() > deadline)));
    let context = Context::full(&rt).map_err(|e| e.to_string())?;
    context.with(|ctx| {
        let data = serde_json::to_string(task).map_err(|e| e.to_string())?;
        ctx.globals()
            .set("__input", data)
            .map_err(|e| e.to_string())?;
        let script = include_str!("javascript.js").replace("/* BODY */", &task.code);
        let text = ctx
            .eval::<Promise, _>(script)
            .and_then(|promise| promise.finish::<String>())
            .catch(&ctx)
            .map_err(|e| format!("JavaScript: {e}"))?;
        serde_json::from_str(&text).map_err(|_| "Code must return JSON items".into())
    })
}

#[cfg(test)]
mod normalize_tests {
    use super::*;

    #[test]
    fn pairs_all_outputs_with_the_only_input() {
        let output = json!([
            { "json": { "n": 1 } },
            { "json": { "n": 2 } },
            { "json": { "n": 3 } }
        ]);

        let result = normalize(output, 1, false).unwrap();

        assert_eq!(result[0]["pairedItem"], json!({"item":0}));
        assert_eq!(result[1]["pairedItem"], json!({"item":0}));
        assert_eq!(result[2]["pairedItem"], json!({"item":0}));
    }

    #[test]
    fn pairs_equal_count_results_by_index() {
        let output = json!([{ "n": 0 }, { "n": 1 }]);

        let result = normalize(output, 2, false).unwrap();

        assert_eq!(result[0]["pairedItem"], json!({"item":0}));
        assert_eq!(result[1]["pairedItem"], json!({"item":1}));
    }

    #[test]
    fn leaves_changed_multi_input_results_unpaired() {
        let output = json!([
            { "json": { "n": 0 } },
            { "json": { "n": 1 } },
            { "json": { "n": 2 } }
        ]);

        let result = normalize(output, 2, false).unwrap();

        assert!(result[0].get("pairedItem").is_none());
        assert!(result[1].get("pairedItem").is_none());
        assert!(result[2].get("pairedItem").is_none());
        assert_eq!(result[0]["json"]["n"], json!(0));
    }

    #[test]
    fn each_mode_keeps_original_index_after_null_skip() {
        let output = json!([
            { "json": { "n": 0 } },
            Value::Null,
            { "json": { "n": 2 } }
        ]);

        let result = normalize(output, 3, true).unwrap();

        assert_eq!(result.len(), 2);
        assert_eq!(result[0]["pairedItem"], json!({"item":0}));
        assert_eq!(result[1]["pairedItem"], json!({"item":2}));
    }

    #[test]
    fn preserves_valid_explicit_number_object_and_array() {
        let number = normalize(json!([{ "json": {}, "pairedItem": 0 }]), 1, false).unwrap();
        assert_eq!(number[0]["pairedItem"], json!(0));

        let object = normalize(
            json!([{ "json": {}, "pairedItem": { "item": 0, "input": 0 } }]),
            1,
            false,
        )
        .unwrap();
        assert_eq!(object[0]["pairedItem"], json!({ "item": 0, "input": 0 }));

        let array = normalize(
            json!([{
                "json": {},
                "pairedItem": [0, { "item": 0, "input": 0 }]
            }]),
            1,
            false,
        )
        .unwrap();
        assert_eq!(
            array[0]["pairedItem"],
            json!([0, { "item": 0, "input": 0 }])
        );
    }

    #[test]
    fn rejects_out_of_range_explicit_indexes() {
        let output = json!([{ "json": {}, "pairedItem": 2 }]);
        assert!(normalize(output, 2, false).is_err());

        let output = json!([{
            "json": {},
            "pairedItem": { "item": 2, "input": 0 }
        }]);
        assert!(normalize(output, 2, false).is_err());

        let output = json!([{
            "json": {},
            "pairedItem": [0, 2]
        }]);
        assert!(normalize(output, 2, false).is_err());
    }

    #[test]
    fn rejects_other_ports_sources_and_invalid_shapes() {
        let other_input = json!([{
            "json": {},
            "pairedItem": { "item": 0, "input": 1 }
        }]);
        assert!(normalize(other_input, 1, false).is_err());

        let source = json!([{
            "json": {},
            "pairedItem": { "item": 0, "source": null }
        }]);
        assert!(normalize(source, 1, false).is_err());

        let empty_array = json!([{ "json": {}, "pairedItem": [] }]);
        assert!(normalize(empty_array, 1, false).is_err());

        let null_pair = json!([{ "json": {}, "pairedItem": null }]);
        assert!(normalize(null_pair, 1, false).is_err());

        let negative = json!([{ "json": {}, "pairedItem": -1 }]);
        assert!(normalize(negative, 1, false).is_err());
    }

    #[test]
    fn rejects_each_mode_count_mismatch() {
        let output = json!([{ "json": {} }]);
        assert!(normalize(output, 2, true).is_err());
    }

    #[test]
    fn zero_inputs_do_not_invent_pairs() {
        let output = json!([{ "json": { "n": 1 } }]);
        let result = normalize(output, 0, false).unwrap();
        assert!(result[0].get("pairedItem").is_none());

        let explicit = json!([{ "json": {}, "pairedItem": 0 }]);
        assert!(normalize(explicit, 0, false).is_err());
    }
}
