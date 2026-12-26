use super::*;
use crate::tasks::{Code, Language};

pub(super) fn spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.code",
        build,
        json!({
            "title":"运行代码","caption":"Code","desc":"在外部 Runner 执行脚本","version":2,"group":"code","execution":"runner",
            "defaults":{"language":"javaScript","mode":"runOnceForAllItems","jsCode":"return $input.all();"},
            "properties":[
              {"name":"language","type":"select","label":"语言","options":[["javaScript","JavaScript"],["pythonNative","Python"],["rhai","Rhai"]]},
              {"name":"mode","type":"select","label":"执行方式","options":[["runOnceForAllItems","所有输入运行一次"],["runOnceForEachItem","逐条运行"]]},
              {"name":"jsCode","label":"JavaScript","type":"code","rows":9,"show":{"language":"javaScript"},"help":"用 $input.all() 读取全部记录，逐条模式可返回 { json: $json }。"},
              {"name":"pythonCode","label":"Python","type":"code","rows":9,"show":{"language":"pythonNative"},"default":"return _items","help":"批量模式使用 _items，逐条模式返回 _item。"},
              {"name":"code","label":"Rhai","type":"code","rows":9,"show":{"language":"rhai"},"default":"$items","help":"批量模式使用 $items，逐条模式使用 $json。"}
            ]
        }),
    )
}
struct Script {
    language: Language,
    code: String,
    each: bool,
}
fn build(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let (language, key) = match p["language"].as_str() {
        Some("pythonNative" | "python") => (Language::Python, "pythonCode"),
        Some("rhai") => (Language::Rhai, "code"),
        None if p.get("jsCode").is_none() && p.get("code").is_some() => (Language::Rhai, "code"),
        None if p.get("jsCode").is_none() && p.get("pythonCode").is_some() => {
            (Language::Python, "pythonCode")
        }
        None | Some("javaScript" | "javascript") => (Language::JavaScript, "jsCode"),
        _ => return Err("unsupported Code language".into()),
    };
    let each = match p["mode"].as_str().unwrap_or("runOnceForAllItems") {
        "runOnceForAllItems" => false,
        "runOnceForEachItem" => true,
        _ => return Err("invalid Code mode".into()),
    };
    let code = p[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 65536)
        .ok_or_else(|| format!("{key} must contain 1..65536 bytes"))?;
    Ok(Box::new(Script {
        language,
        code: code.into(),
        each,
    }))
}
impl Node for Script {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            if input.len() > 5000 {
                return Err("Code accepts up to 5000 items".into());
            }
            let task = Code {
                language: self.language,
                code: self.code.clone(),
                each: self.each,
                items: input.iter().map(|v| (*v).clone()).collect(),
                context: json!({"executionId":ctx.execution_id,"workflowId":ctx.workflow["id"],"workflowName":ctx.workflow["name"]}),
            };
            let rows = ctx.broker.request(ctx.execution_id, task).await?;
            if rows.len() > 5000 || rows.iter().any(|r| !r["json"].is_object()) {
                return Err("invalid Code result".into());
            }
            Ok(vec![rows])
        })
    }
}
