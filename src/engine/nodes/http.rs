//! Explicit destinations only. Never let item data select a new authority.
//!
//! Supported n8n surface (v4.2): method, url (static or `={{ }}`), sendQuery /
//! queryParameters, sendHeaders / headerParameters, genericCredentialType with
//! httpBasicAuth / httpHeaderAuth / httpQueryAuth, sendBody with json / raw /
//! form-urlencoded, options.timeout, options.response.response.neverError,
//! responseFormat, and options.pagination with `responseContainsNextURL`
//! (`$response` + `nextURL`, up to 20 pages). Redirects stay disabled and every
//! resolved origin — first page and every next URL — must be in
//! RUSTFLOW_HTTP_ORIGINS.
use super::*;
use crate::engine::params::{Parameters, Single};
use base64::Engine as _;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Url};
use std::time::Duration;

/// Hard ceiling on pages per item, matching the node's other per-item budgets.
const MAX_PAGES: usize = 20;

pub(super) fn spec() -> NodeSpec {
    NodeSpec::new(
        "n8n-nodes-base.httpRequest",
        build,
        json!({
            "title":"发送请求","caption":"HTTP Request","desc":"访问已许可的 HTTP 接口","version":4.2,"group":"network",
            "defaults":{"method":"GET","url":"https://example.com/","sendBody":false,"specifyBody":"json","jsonBody":"={{ $json }}","options":{}},
            "properties":[
                {"name":"method","label":"请求方法","type":"select","options":["GET","POST","PUT","PATCH","DELETE"]},
                {"name":"url","label":"URL","type":"string","required":true,"help":"静态地址，或用 ={{ }} 拼路径。每一条解析后的来源都必须在 Worker 的 RUSTFLOW_HTTP_ORIGINS 中，禁止重定向。"},
                {"name":"authentication","label":"鉴权","type":"select","options":[["none","无"],["genericCredentialType","通用凭据"]]},
                {"name":"genericAuthType","label":"凭据类型","type":"select","show":{"authentication":"genericCredentialType"},"options":[["httpBasicAuth","Basic 认证"],["httpHeaderAuth","请求头认证"],["httpQueryAuth","查询参数认证"]]},
                {"name":"sendQuery","label":"发送查询参数","type":"boolean"},
                {"name":"queryParameters.parameters","label":"查询参数","type":"assignments","show":{"sendQuery":true}},
                {"name":"sendHeaders","label":"发送请求头","type":"boolean"},
                {"name":"headerParameters.parameters","label":"请求头","type":"assignments","show":{"sendHeaders":true}},
                {"name":"sendBody","label":"发送请求体","type":"boolean"},
                {"name":"contentType","label":"请求体类型","type":"select","show":{"sendBody":true},"options":[["json","JSON"],["raw","原始文本"],["form-urlencoded","表单"]]},
                {"name":"jsonBody","label":"JSON 或表达式","type":"textarea","show":{"sendBody":true,"contentType":"json"}},
                {"name":"bodyParameters.parameters","label":"表单字段","type":"assignments","show":{"sendBody":true,"contentType":"form-urlencoded"}},
                {"name":"rawContentType","label":"Content-Type","type":"string","show":{"sendBody":true,"contentType":"raw"}},
                {"name":"body","label":"原始请求体","type":"textarea","show":{"sendBody":true,"contentType":"raw"}},
                {"name":"options.timeout","label":"超时（毫秒）","type":"number"},
                {"name":"options.response.response.neverError","label":"HTTP 错误码不失败","type":"boolean"},
                {"name":"options.response.response.responseFormat","label":"响应格式","type":"select","options":[["autodetect","自动"],["json","JSON"],["text","文本"]]},
                {"name":"options.pagination.paginationMode","label":"分页模式","type":"select","options":[["off","关闭"],["responseContainsNextURL","响应里带下一页地址"]]},
                {"name":"options.pagination.nextURL","label":"下一页地址","type":"string","show":{"options.pagination.paginationMode":"responseContainsNextURL"},"help":"一个 ={{ }} 表达式，可用 $response.body / $response.headers / $response.statusCode。返回空串即停止。"},
                {"name":"options.pagination.paginationCompleteWhen","label":"结束条件","type":"select","show":{"options.pagination.paginationMode":"responseContainsNextURL"},"options":[["responseIsEmpty","下一页地址为空"],["other","自定义表达式"]]},
                {"name":"options.pagination.completeExpression","label":"结束表达式","type":"string","show":{"options.pagination.paginationCompleteWhen":"other"},"help":"一个 ={{ }} 表达式，可用 $response；结果为真即停止。"}
            ]
        }),
    )
    .with_credentials(&["httpBasicAuth", "httpHeaderAuth", "httpQueryAuth"], auth_kind)
}

/// Which credential kind this node needs, based on the configured auth type.
fn auth_kind(node: &Value) -> Option<&'static str> {
    let p = &node["parameters"];
    if p["authentication"].as_str() != Some("genericCredentialType") {
        return None;
    }
    match p["genericAuthType"].as_str()? {
        "httpBasicAuth" => Some("httpBasicAuth"),
        "httpHeaderAuth" => Some("httpHeaderAuth"),
        "httpQueryAuth" => Some("httpQueryAuth"),
        _ => None,
    }
}

enum Target {
    Static(Url),
    Dynamic(Parameters),
}

/// One `name: value` pair where both halves may be expressions.
struct Pair {
    name: Parameters,
    value: Parameters,
}

enum Auth {
    Basic((&'static str, String, bool)),
    Header((&'static str, String, bool)),
    Query((&'static str, String, bool)),
}

enum Body {
    Json(Parameters),
    Raw {
        content_type: String,
        params: Parameters,
    },
    Form(Vec<Pair>),
}

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Auto,
    Json,
    Text,
}

struct Http {
    method: Method,
    target: Target,
    query: Vec<Pair>,
    headers: Vec<Pair>,
    auth: Option<Auth>,
    body: Option<Body>,
    timeout: u64,
    never_error: bool,
    format: Format,
    pagination: Pagination,
}

/// n8n's `options.pagination`, subset: follow the URL a response body hands back.
enum Pagination {
    Off,
    NextUrl { next: Single, complete: Complete },
}

enum Complete {
    /// Stop as soon as the response body hands back no next URL (n8n default).
    Empty,
    /// Stop as soon as this expression, evaluated against `$response`, is truthy.
    Expression(Single),
}

fn pairs(p: &Value, field: &str) -> Result<Vec<Pair>, String> {
    let list = &p[field]["parameters"];
    let Some(rows) = list.as_array() else {
        return if p[field].is_null() {
            Ok(Vec::new())
        } else {
            Err(format!("{field}.parameters must be an array"))
        };
    };
    if rows.len() > 32 {
        return Err(format!("{field} accepts at most 32 entries"));
    }
    rows.iter()
        .map(|row| {
            if row.as_object().is_none_or(|o| o.is_empty()) {
                return Ok(None);
            }
            let name = row["name"].as_str().unwrap_or_default();
            if name.trim().is_empty() {
                // Editor placeholder rows stay around; skip instead of sending
                // an empty parameter name.
                return Ok(None);
            }
            Ok(Some(Pair {
                name: Parameters::fields(&[json!(row["name"])])?,
                value: Parameters::fields(&[json!(row["value"])])?,
            }))
        })
        .filter_map(Result::transpose)
        .collect()
}

fn build(raw: &Value) -> Compiled<'_> {
    let p = &raw["parameters"];
    let method = p["method"].as_str().unwrap_or("GET");
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err("unsupported HTTP method".into());
    }

    let auth = match p["authentication"].as_str().unwrap_or("none") {
        "none" => None,
        "genericCredentialType" => {
            let kind = auth_kind(raw).ok_or("unsupported genericAuthType")?;
            let (key, is_id) = crate::engine::credential_ref(raw)?;
            let slot = (kind, key.to_owned(), is_id);
            Some(match kind {
                "httpBasicAuth" => Auth::Basic(slot),
                "httpHeaderAuth" => Auth::Header(slot),
                _ => Auth::Query(slot),
            })
        }
        _ => return Err("authentication must be none or genericCredentialType".into()),
    };
    if auth.is_none()
        && raw["credentials"]
            .as_object()
            .is_some_and(|o| !o.is_empty())
    {
        return Err("credentials are set but authentication is none".into());
    }

    let raw_url = p["url"]
        .as_str()
        .ok_or("expected an http(s) URL or an ={{ }} template")?;
    let target = if raw_url.contains("{{") || raw_url.trim_start().starts_with('=') {
        // Compiled once at admission; every row is re-checked against the origin
        // allowlist at execution, so item data can pick a path but never a host.
        // A leading `=` marks an expression URL, `{{ }}` inside text marks a
        // template — both are n8n shapes.
        let params = Parameters::fields(&[json!(raw_url)])?;
        if params.len() != 1 {
            return Err("URL must be one expression or one template".into());
        }
        Target::Dynamic(params)
    } else {
        Target::Static(parse_url(raw_url)?)
    };

    let query = if p["sendQuery"] == true {
        pairs(p, "queryParameters")?
    } else {
        Vec::new()
    };
    let headers = if p["sendHeaders"] == true {
        pairs(p, "headerParameters")?
    } else {
        Vec::new()
    };

    let body = if p["sendBody"] == true {
        let content_type = p["contentType"].as_str().unwrap_or("json");
        if p["specifyBody"].as_str() == Some("keypair") && content_type != "form-urlencoded" {
            return Err("specifyBody keypair requires contentType form-urlencoded".into());
        }
        Some(match content_type {
            "json" => {
                let b = &p["jsonBody"];
                if b.is_null() {
                    return Err("jsonBody is required when contentType is json".into());
                }
                let v = match b.as_str() {
                    Some(s) if !s.trim_start().starts_with('=') => {
                        serde_json::from_str(s).map_err(|_| "expected JSON or ={{ $json }}")?
                    }
                    _ => b.clone(),
                };
                Body::Json(Parameters::fields(&[v])?)
            }
            "raw" => {
                let raw_type = p["rawContentType"]
                    .as_str()
                    .unwrap_or("text/plain")
                    .trim()
                    .to_owned();
                HeaderValue::from_str(&raw_type).map_err(|_| "invalid rawContentType")?;
                if p["body"].as_str().is_none() {
                    return Err("body is required when contentType is raw".into());
                }
                Body::Raw {
                    content_type: raw_type,
                    params: Parameters::fields(&[p["body"].clone()])?,
                }
            }
            "form-urlencoded" => {
                let rows = pairs(p, "bodyParameters")?;
                if rows.is_empty() {
                    return Err("bodyParameters is required for form-urlencoded".into());
                }
                Body::Form(rows)
            }
            _ => return Err("contentType must be json, raw or form-urlencoded".into()),
        })
    } else {
        if !p["jsonBody"].is_null() && p["specifyBody"].is_null() {
            return Err("set sendBody to true to send a body".into());
        }
        None
    };

    let options = &p["options"];
    if !options.is_null() && !options.is_object() {
        return Err("options must be an object".into());
    }
    if let Some(map) = options.as_object() {
        for key in map.keys() {
            match key.as_str() {
                "timeout" | "response" | "pagination" => {}
                _ => return Err(format!("unsupported HTTP option: {key}")),
            }
        }
    }
    let response = &options["response"]["response"];
    let never_error = match response.get("neverError") {
        None => false,
        Some(v) => v.as_bool().ok_or("neverError must be boolean")?,
    };
    let format = match response.get("responseFormat") {
        None => Format::Auto,
        Some(v) if v == "json" => Format::Json,
        Some(v) if v == "text" => Format::Text,
        Some(v) if v == "autodetect" => Format::Auto,
        Some(_) => return Err("responseFormat must be autodetect, json or text".into()),
    };

    Ok(Box::new(Http {
        method: method.parse().unwrap(),
        target,
        query,
        headers,
        auth,
        body,
        timeout: options["timeout"].as_u64().unwrap_or(15000).clamp(1, 60000),
        never_error,
        format,
        pagination: pagination(&options["pagination"])?,
    }))
}

fn pagination(p: &Value) -> Result<Pagination, String> {
    if p.is_null() {
        return Ok(Pagination::Off);
    }
    if p.as_object().is_none_or(|o| o.is_empty()) {
        return Ok(Pagination::Off);
    }
    if p.as_object().is_none() {
        return Err("pagination must be an object".into());
    }
    if let Some(map) = p.as_object() {
        for key in map.keys() {
            match key.as_str() {
                "paginationMode" | "nextURL" | "paginationCompleteWhen" | "completeExpression" => {}
                _ => return Err(format!("unsupported pagination option: {key}")),
            }
        }
    }
    match p["paginationMode"].as_str().unwrap_or("off") {
        "off" => Ok(Pagination::Off),
        // `updateAParameterInEachRequest` needs page counters and per-page
        // rebinding of the whole parameter set; it is not implemented, and
        // silently behaving like `off` would truncate data.
        "responseContainsNextURL" => {
            let next = Single::parse(&p["nextURL"], "pagination.nextURL")?;
            let complete = match p["paginationCompleteWhen"]
                .as_str()
                .unwrap_or("responseIsEmpty")
            {
                "responseIsEmpty" => Complete::Empty,
                "other" => Complete::Expression(Single::parse(
                    &p["completeExpression"],
                    "pagination.completeExpression",
                )?),
                other => {
                    return Err(format!(
                        "paginationCompleteWhen '{other}' is not supported (use responseIsEmpty or other)"
                    ));
                }
            };
            Ok(Pagination::NextUrl { next, complete })
        }
        other => Err(format!(
            "paginationMode '{other}' is not supported (use off or responseContainsNextURL)"
        )),
    }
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

/// One fully resolved request, built from a single input item.
struct Request {
    url: Url,
    headers: HeaderMap,
    body: Option<BodyPart>,
}

#[derive(Clone)]
enum BodyPart {
    Json(Value),
    Text(String, String),
    Form(Vec<(String, String)>),
}

impl Http {
    fn credential(&self, ctx: &Context<'_>) -> Result<Option<Value>, String> {
        let slot = match &self.auth {
            None => return Ok(None),
            Some(Auth::Basic(slot) | Auth::Header(slot) | Auth::Query(slot)) => slot,
        };
        match ctx.credentials.get(slot) {
            Some(secret) => Ok(Some(secret.clone())),
            None => Err(format!("{} credential not found", slot.0)),
        }
    }

    fn urls(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Vec<Url>, String> {
        match &self.target {
            Target::Static(url) => Ok(vec![url.clone(); input.len()]),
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
                Ok(urls)
            }
        }
    }

    /// Bind `name: value` pairs once for the whole batch: every item gets the
    /// same set of rows, so the result is captured by item index.
    fn bind_pairs(
        ctx: &Context<'_>,
        input: &[&Value],
        pairs: &[Pair],
    ) -> Result<Vec<Vec<(String, String)>>, String> {
        let mut per_pair = Vec::with_capacity(pairs.len());
        for pair in pairs {
            let names = pair.name.bind(ctx, input, false)?;
            let values = pair.value.bind(ctx, input, false)?;
            let mut rows = Vec::with_capacity(names.len());
            for (index, (name, value)) in names.iter().zip(values.iter()).enumerate() {
                let name = scalar(name.first().unwrap_or(&Value::Null))
                    .ok_or_else(|| format!("item {index}: 参数名必须是字符串或数字"))?;
                let value = scalar(value.first().unwrap_or(&Value::Null))
                    .ok_or_else(|| format!("item {index}: 参数值必须是字符串、数字或布尔"))?;
                rows.push((name, value));
            }
            per_pair.push(rows);
        }
        let mut out = vec![Vec::with_capacity(per_pair.len()); input.len()];
        for rows in per_pair {
            for (index, row) in rows.into_iter().enumerate() {
                if let Some(slot) = out.get_mut(index) {
                    slot.push(row);
                }
            }
        }
        Ok(out)
    }

    fn bodies(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Option<Vec<BodyPart>>, String> {
        match &self.body {
            None => Ok(None),
            Some(Body::Json(parameters)) => {
                let rows = parameters.bind(ctx, input, false)?;
                let mut out = Vec::with_capacity(rows.len());
                for mut row in rows {
                    out.push(BodyPart::Json(row.drain(..).next().unwrap_or(Value::Null)));
                }
                Ok(Some(out))
            }
            Some(Body::Raw {
                content_type,
                params,
            }) => {
                let rows = params.bind(ctx, input, false)?;
                let mut out = Vec::with_capacity(rows.len());
                for mut row in rows {
                    let value = row.drain(..).next().unwrap_or(Value::Null);
                    out.push(BodyPart::Text(content_type.clone(), string_value(value)));
                }
                Ok(Some(out))
            }
            Some(Body::Form(pairs)) => {
                let rows = Self::bind_pairs(ctx, input, pairs)?;
                Ok(Some(rows.into_iter().map(BodyPart::Form).collect()))
            }
        }
    }

    /// Bind every parameter the request needs, one resolved request per item.
    async fn prepare(&self, ctx: &Context<'_>, input: &[&Value]) -> Result<Vec<Request>, String> {
        let urls = self.urls(ctx, input)?;
        let query = Self::bind_pairs(ctx, input, &self.query)?;
        let headers = Self::bind_pairs(ctx, input, &self.headers)?;
        let bodies = self.bodies(ctx, input)?;
        let credential = self.credential(ctx)?;

        // Basic auth renders a header; header auth keeps its `name: value`
        // split so a value containing `:` survives; query auth appends a pair.
        let mut auth_header: Option<(String, String)> = None;
        let mut auth_query: Option<(String, String)> = None;
        if let Some(secret) = credential {
            match &self.auth {
                Some(Auth::Basic(_)) => {
                    let user = secret["user"].as_str().unwrap_or_default();
                    let password = secret["password"].as_str().unwrap_or_default();
                    let token = base64::engine::general_purpose::STANDARD
                        .encode(format!("{user}:{password}"));
                    auth_header = Some(("authorization".into(), format!("Basic {token}")));
                }
                Some(Auth::Header(_)) => {
                    auth_header = Some((field(&secret, "name")?, field(&secret, "value")?));
                }
                Some(Auth::Query(_)) => {
                    auth_query = Some((field(&secret, "name")?, field(&secret, "value")?));
                }
                None => {}
            }
        }

        let mut out = Vec::with_capacity(urls.len());
        for (index, mut url) in urls.into_iter().enumerate() {
            let query_rows = query.get(index).cloned().unwrap_or_default();
            let header_rows = headers.get(index).cloned().unwrap_or_default();

            let mut qp = url.query_pairs_mut();
            for (name, value) in &query_rows {
                qp.append_pair(name, value);
            }
            if let Some((name, value)) = &auth_query {
                qp.append_pair(name, value);
            }
            qp.finish();
            drop(qp);
            // `query_pairs_mut` always opens a query string; an empty one would
            // turn `/x` into `/x?`, which some servers treat as a different path.
            if url.query() == Some("") {
                url.set_query(None);
            }

            let mut map = HeaderMap::new();
            for (name, value) in &header_rows {
                let name = HeaderName::try_from(name.to_ascii_lowercase().as_str())
                    .map_err(|_| format!("item {index}: invalid header name"))?;
                let value = HeaderValue::from_str(value)
                    .map_err(|_| format!("item {index}: invalid header value"))?;
                map.append(name, value);
            }
            if let Some((name, value)) = &auth_header {
                let name = HeaderName::try_from(name.to_ascii_lowercase().as_str())
                    .map_err(|_| "invalid credential header name".to_string())?;
                let value = HeaderValue::from_str(value)
                    .map_err(|_| "invalid credential header value".to_string())?;
                map.insert(name, value);
            }
            if !origin_allowed(&url) {
                return Err(format!(
                    "item {index}: HTTP origin {} is not in RUSTFLOW_HTTP_ORIGINS",
                    url.origin().ascii_serialization()
                ));
            }
            let body = bodies.as_ref().and_then(|list| list.get(index)).cloned();
            out.push(Request {
                url,
                headers: map,
                body,
            });
        }
        Ok(out)
    }
}

fn field(secret: &Value, name: &str) -> Result<String, String> {
    secret[name]
        .as_str()
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("credential is missing '{name}'"))
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn string_value(v: Value) -> String {
    scalar(&v).unwrap_or_else(|| v.to_string())
}

/// One response, parsed and with headers kept for the `$response` surface.
struct Page {
    body: Value,
    headers: Value,
    status: u16,
}

impl Http {
    async fn fire(
        &self,
        client: &Client,
        url: Url,
        headers: &HeaderMap,
        body: Option<BodyPart>,
        remaining: &mut usize,
    ) -> Result<Page, String> {
        let mut req = client
            .request(self.method.clone(), url)
            .headers(headers.clone());
        if let Some(body) = body {
            req = match body {
                BodyPart::Json(v) => req.json(&v),
                BodyPart::Text(content_type, text) => req
                    .header(reqwest::header::CONTENT_TYPE, content_type)
                    .body(text),
                BodyPart::Form(rows) => req.form(&rows),
            };
        }
        let mut res = req.send().await.map_err(|e| e.without_url().to_string())?;
        let status = res.status();
        let text_format = self.format == Format::Text
            || (self.format == Format::Auto
                && !res
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("json")));
        let mut header_object = serde_json::Map::new();
        for (name, value) in res.headers() {
            header_object.insert(
                name.as_str().to_owned(),
                Value::String(value.to_str().unwrap_or_default().to_owned()),
            );
        }
        let mut bytes = vec![];
        while let Some(part) = res
            .chunk()
            .await
            .map_err(|_| "failed to read HTTP response")?
        {
            *remaining = remaining
                .checked_sub(part.len())
                .ok_or("HTTP response exceeds 4 MiB")?;
            bytes.extend_from_slice(&part);
        }
        if !status.is_success() && !self.never_error {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut output: Value = if text_format {
            json!(text)
        } else {
            serde_json::from_str(&text).unwrap_or_else(|_| json!(text))
        };
        if !status.is_success() {
            output = match output {
                Value::Object(mut map) => {
                    map.insert(
                        "error".into(),
                        json!({"status":status.as_u16(),"message":status.canonical_reason()}),
                    );
                    Value::Object(map)
                }
                other => json!({"data":other,"error":{"status":status.as_u16()}}),
            };
        }
        Ok(Page {
            body: output,
            headers: Value::Object(header_object),
            status: status.as_u16(),
        })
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
            let requests = self.prepare(ctx, input).await?;
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(Duration::from_millis(self.timeout))
                .build()
                .map_err(|_| "HTTP client unavailable")?;
            let mut rows = vec![];
            let mut remaining = 4 * 1024 * 1024_usize;
            for (i, spec) in requests.into_iter().enumerate() {
                let mut url = spec.url;
                let mut pages = 0usize;
                loop {
                    let page = match self
                        .fire(
                            &client,
                            url.clone(),
                            &spec.headers,
                            spec.body.clone(),
                            &mut remaining,
                        )
                        .await
                    {
                        Ok(page) => page,
                        Err(e) => {
                            if !self.never_error {
                                return Err(e);
                            }
                            rows.push(paired(json!({"error":{"message":e,"item":i}}), i));
                            break;
                        }
                    };
                    let entries = match &page.body {
                        Value::Array(a) => a.clone(),
                        v => vec![v.clone()],
                    };
                    for v in entries {
                        if rows.len() >= 5000 {
                            return Err("HTTP output exceeds 5000 rows".into());
                        }
                        rows.push(paired(if v.is_object() { v } else { json!({"data":v}) }, i));
                    }

                    let Pagination::NextUrl { next, complete } = &self.pagination else {
                        break;
                    };
                    let response = json!({
                        "body": page.body,
                        "headers": page.headers,
                        "statusCode": page.status,
                    });
                    let extras = [("$response", response)];
                    if let Complete::Expression(expression) = complete {
                        let done = expression
                            .eval(ctx, input, i, &extras)
                            .map_err(|e| format!("item {i}: pagination.completeExpression: {e}"))?;
                        if !matches!(done, Value::Null | Value::Bool(false)) {
                            break;
                        }
                    }
                    let target = next
                        .eval(ctx, input, i, &extras)
                        .map_err(|e| format!("item {i}: pagination.nextURL: {e}"))?;
                    let target = match target {
                        Value::Null => String::new(),
                        Value::String(s) => s.trim().to_owned(),
                        other => {
                            return Err(format!(
                                "item {i}: pagination.nextURL must yield a string, got {other}"
                            ));
                        }
                    };
                    if target.is_empty() {
                        break;
                    }
                    if pages >= MAX_PAGES {
                        return Err(format!("pagination stopped after {MAX_PAGES} pages"));
                    }
                    pages += 1;
                    url = parse_url(&target)
                        .map_err(|e| format!("item {i}: pagination.nextURL: {e}"))?;
                    if !origin_allowed(&url) {
                        return Err(format!(
                            "item {i}: HTTP origin {} is not in RUSTFLOW_HTTP_ORIGINS",
                            url.origin().ascii_serialization()
                        ));
                    }
                }
            }
            Ok(vec![rows])
        })
    }
}
