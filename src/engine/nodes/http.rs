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
                {"name":"url","label":"URL","type":"string","required":true,"help":"静态地址，或用 ={{ }} 拼路径。每一条解析后的来源都必须在 Worker 的 RUSTFLOW_HTTP_ORIGINS 中，禁止重定向。"},
                {"name":"sendBody","label":"发送 JSON 请求体","type":"boolean"},
                {"name":"jsonBody","label":"JSON 或表达式","type":"textarea","show":{"sendBody":true}}]
        }),
    )
}

enum Target {
    Static(Url),
    Dynamic(Parameters),
}

struct Http {
    method: Method,
    target: Target,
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

    let raw_url = p["url"]
        .as_str()
        .ok_or("expected an http(s) URL or an ={{ }} template")?;
    let target = if raw_url.contains("{{") {
        // Compiled once at admission; every row is re-checked against the origin
        // allowlist at execution, so item data can pick a path but never a host.
        let params = Parameters::fields(&[json!(raw_url)])?;
        if params.len() != 1 {
            return Err("URL must be one expression or one template".into());
        }
        Target::Dynamic(params)
    } else {
        Target::Static(parse_url(raw_url)?)
    };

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
        target,
        body,
        timeout: p["options"]["timeout"]
            .as_u64()
            .unwrap_or(15000)
            .clamp(1, 60000),
    }))
}

fn parse_url(raw: &str) -> Result<Url, String> {
    if raw.len() > 4096 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("URL contains whitespace or control characters".into());
    }
    Url::parse(raw)
        .ok()
        .filter(|u| {
            matches!(u.scheme(), "https" | "http")
                && u.username().is_empty()
                && u.password().is_none()
        })
        .ok_or_else(|| "expected a static http(s) URL without credentials".to_string())
}

fn origin_allowed(url: &Url) -> bool {
    let origin = url.origin().ascii_serialization();
    std::env::var("RUSTFLOW_HTTP_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .any(|s| s.trim().trim_end_matches('/') == origin)
}

impl Http {
    fn resolve(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Vec<Url>, String> {
        let urls: Vec<Url> = match &self.target {
            Target::Static(url) => vec![url.clone(); input.len().max(1)],
            Target::Dynamic(parameters) => {
                let rows = parameters.bind(ctx, input, false)?;
                let mut urls = Vec::with_capacity(rows.len());
                for (index, row) in rows.iter().enumerate() {
                    let text = row
                        .first()
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("item {index}: URL 表达式必须得到字符串"))?;
                    urls.push(parse_url(text).map_err(|error| format!("item {index}: {error}"))?);
                }
                urls
            }
        };

        for (index, url) in urls.iter().enumerate() {
            if !origin_allowed(url) {
                return Err(format!(
                    "item {index}: HTTP origin {} is not in RUSTFLOW_HTTP_ORIGINS",
                    url.origin().ascii_serialization()
                ));
            }
        }

        Ok(urls)
    }
}

impl Node for Http {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            if input.is_empty() {
                return Ok(vec![vec![]]);
            }
            let urls = self.resolve(ctx, input)?;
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
                let mut req = client.request(self.method.clone(), urls[i].clone());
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
