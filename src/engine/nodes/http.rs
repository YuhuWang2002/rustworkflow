//! Explicit destinations only. Never let item data select a new authority.
use super::*;
use crate::engine::params::Parameters;
use reqwest::{Client, Method, Url};
use std::time::Duration;
pub(super) fn spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.httpRequest",
        build,
        json!({
            "title":"发送请求","caption":"HTTP Request","desc":"访问已许可的 HTTP 接口","version":4.2,"group":"network",
            "defaults":{"method":"GET","url":"https://example.com/","sendBody":false,"specifyBody":"json","jsonBody":"={{ $json }}","options":{}},
            "properties":[{"name":"method","label":"请求方法","type":"select","options":["GET","POST","PUT","PATCH","DELETE"]},
                {"name":"url","label":"URL","type":"string","required":true,"help":"仅限 Worker 配置的 RUSTFLOW_HTTP_ORIGINS，禁止重定向。"},
                {"name":"sendBody","label":"发送 JSON 请求体","type":"boolean"},
                {"name":"jsonBody","label":"JSON 或表达式","type":"textarea","show":{"sendBody":true}}]
        }),
    )
}
struct Http {
    method: Method,
    url: Url,
    body: Option<Parameters>,
    timeout: u64,
}
fn build(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    if p["sendHeaders"] == true
        || p["sendQuery"] == true
        || p.get("authentication").is_some_and(|a| a != "none")
        || raw
            .get("credentials")
            .is_some_and(|c| c.as_object().is_none_or(|o| !o.is_empty()))
    {
        return Err("use an unauthenticated URL with a static query string".into());
    }
    let method = p["method"].as_str().unwrap_or("GET");
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err("unsupported HTTP method".into());
    }
    let url = p["url"]
        .as_str()
        .filter(|s| !s.contains("{{"))
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.username().is_empty()
                && u.password().is_none()
        })
        .ok_or("expected a static http(s) URL without credentials")?;
    let body = if p["sendBody"] == true {
        let b = &p["jsonBody"];
        if b.is_null() || p.get("contentType").is_some_and(|c| c != "json") {
            return Err("only jsonBody is supported".into());
        }
        let v = match b.as_str() {
            Some(s) if !s.trim_start().starts_with('=') => {
                serde_json::from_str(s).map_err(|_| "expected JSON or ={{ $json }}")?
            }
            _ => b.clone(),
        };
        Some(Parameters::fields(&[v])?)
    } else {
        None
    };
    Ok(Box::new(Http {
        method: method.parse().unwrap(),
        url,
        body,
        timeout: p["options"]["timeout"]
            .as_u64()
            .unwrap_or(15000)
            .clamp(1, 60000),
    }))
}
impl Node for Http {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            let origin = self.url.origin().ascii_serialization();
            if !std::env::var("RUSTFLOW_HTTP_ORIGINS")
                .unwrap_or_default()
                .split(',')
                .any(|s| s.trim().trim_end_matches('/') == origin)
            {
                return Err(format!(
                    "HTTP origin {origin} is not in RUSTFLOW_HTTP_ORIGINS"
                ));
            }
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(Duration::from_millis(self.timeout))
                .build()
                .map_err(|_| "HTTP client unavailable")?;
            let bodies = self
                .body
                .as_ref()
                .map(|p| p.bind(ctx, input, false))
                .transpose()?;
            let mut rows = vec![];
            let mut remaining = 4 * 1024 * 1024_usize;
            for i in 0..input.len() {
                let mut req = client.request(self.method.clone(), self.url.clone());
                if let Some(b) = &bodies {
                    req = req.json(&b[i][0]);
                }
                let mut res = req.send().await.map_err(|e| e.without_url().to_string())?;
                if !res.status().is_success() {
                    return Err(format!("HTTP {}", res.status()));
                }
                let mut bytes = vec![];
                while let Some(part) = res
                    .chunk()
                    .await
                    .map_err(|_| "failed to read HTTP response")?
                {
                    remaining = remaining
                        .checked_sub(part.len())
                        .ok_or("HTTP response exceeds 4 MiB")?;
                    bytes.extend_from_slice(&part);
                }
                let output: Value = serde_json::from_slice(&bytes)
                    .unwrap_or_else(|_| json!({"data":String::from_utf8_lossy(&bytes)}));
                let entries = match output {
                    Value::Array(a) => a,
                    v => vec![v],
                };
                for v in entries {
                    if rows.len() >= 5000 {
                        return Err("HTTP output exceeds 5000 rows".into());
                    }
                    rows.push(paired(if v.is_object() { v } else { json!({"data":v}) }, i));
                }
            }
            Ok(vec![rows])
        })
    }
}
