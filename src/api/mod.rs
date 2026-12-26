mod credentials;
mod executions;
mod import;
mod replay;
mod webhook;
mod workflows;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{any, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;

use crate::{
    db::{self, Db},
    engine,
    queue::{IdempotencyConflict, Submission},
    sqlnode, triggers,
};

type Reply = Result<Json<Value>, ApiError>;
type Timestamp = DateTime<Utc>;
#[derive(Clone)]
struct App {
    db: Db,
    queue: Option<crate::stream::Queue>,
    key: Arc<str>,
    webhook_key: Option<Arc<str>>,
    webhook_timeout: Duration,
}

pub fn router(
    db: Db,
    queue: Option<crate::stream::Queue>,
    key: String,
    webhook_timeout: Duration,
) -> anyhow::Result<Router> {
    let webhook_key = std::env::var("RUSTFLOW_WEBHOOK_KEY").ok();
    anyhow::ensure!(
        webhook_key
            .as_ref()
            .is_none_or(|k| k.len() >= 16 && k.bytes().all(|b| b.is_ascii_graphic())),
        "RUSTFLOW_WEBHOOK_KEY must have at least 16 visible ASCII characters"
    );
    let app = App {
        db,
        queue,
        key: key.into(),
        webhook_key: webhook_key.map(Into::into),
        webhook_timeout,
    };
    let api = Router::new()
        .route("/workflows/import/preview", post(import::preview))
        .route("/node-types", get(|| async { Json(engine::catalog()) }))
        .route("/cluster", get(cluster))
        .route(
            "/credentials",
            get(credentials::list).post(credentials::create),
        )
        .route("/credentials/schema/{kind}", get(credentials::schema))
        .route(
            "/credentials/{id}",
            get(credentials::read)
                .patch(credentials::update)
                .delete(credentials::delete),
        )
        .route("/credentials/{id}/test", post(credentials::test))
        .route("/workflows", get(workflows::list).post(workflows::create))
        .route(
            "/workflows/{id}",
            get(workflows::read)
                .put(workflows::update)
                .delete(workflows::delete),
        )
        .route("/workflows/{id}/activate", post(workflows::activate))
        .route("/workflows/{id}/publish", post(workflows::activate))
        .route("/workflows/{id}/deactivate", post(workflows::deactivate))
        .route("/workflows/{id}/unpublish", post(workflows::deactivate))
        .route("/workflows/{id}/archive", post(workflows::archive))
        .route("/workflows/{id}/unarchive", post(workflows::unarchive))
        .route(
            "/workflows/{id}/publication-status",
            get(workflows::publication),
        )
        .route("/workflows/{id}/{version}", get(workflows::version))
        .route("/workflows/{id}/history", get(workflows::history))
        .route(
            "/workflows/{id}/versions/{version}",
            get(workflows::version),
        )
        .route("/workflows/{id}/run", post(executions::run))
        .route("/executions/stop", post(executions::stop_many))
        .route("/executions", get(executions::list))
        .route(
            "/executions/{id}",
            get(executions::read).delete(executions::delete),
        )
        .route("/executions/{id}/stop", post(executions::stop))
        .route("/executions/{id}/retry", post(executions::retry))
        .fallback(|| async { ApiError::missing() })
        .layer(middleware::from_fn_with_state(app.clone(), auth));
    Ok(Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../../ui/index.html")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("../../ui/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                (
                    [("content-type", "text/css; charset=utf-8")],
                    include_str!("../../ui/style.css"),
                )
            }),
        )
        .route(
            "/node-types.json",
            get(|| async { Json(engine::catalog()) }),
        )
        .route("/metrics", get(metrics))
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/healthz/readiness", get(ready))
        .route("/webhook/{*path}", any(webhook::receive))
        .nest("/api/v1", api)
        .layer(middleware::from_fn(headers))
        .with_state(app))
}

async fn headers(request: Request, next: Next) -> Response {
    let mut res = next.run(request).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", "nosniff".parse().unwrap());
    h.insert("cache-control", "no-store".parse().unwrap());
    h.insert("referrer-policy", "no-referrer".parse().unwrap());
    h.insert("content-security-policy","default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; object-src 'none'".parse().unwrap());
    res
}

fn matches_key(expected: &str, supplied: Option<&str>) -> bool {
    supplied.is_some_and(|s| bool::from(expected.as_bytes().ct_eq(s.as_bytes())))
}
async fn auth(State(app): State<App>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let supplied = h
        .get("X-N8N-API-KEY")
        .and_then(|s| s.to_str().ok())
        .or_else(|| {
            h.get("Authorization")?
                .to_str()
                .ok()?
                .strip_prefix("Bearer ")
        });
    if !matches_key(&app.key, supplied) {
        return ApiError::unauthorized().into_response();
    }
    let res = next.run(req).await;
    if res.status().is_client_error()
        && res
            .headers()
            .get("content-type")
            .is_some_and(|v| v.as_bytes().starts_with(b"text/plain"))
    {
        let code = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 4096)
            .await
            .unwrap_or_default();
        return ApiError(code, String::from_utf8_lossy(&bytes).into_owned()).into_response();
    }
    res
}

async fn ready(State(app): State<App>) -> Reply {
    app.db.pool.get().await?.query_one("SELECT 1", &[]).await?;
    if let Some(q) = &app.queue {
        q.stats()
            .await
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "Redis unavailable".into()))?;
    }
    Ok(Json(json!({"status":"ok"})))
}
/// Unauthenticated on purpose: scrapers should not need the API key, and the
/// payload carries no execution data or credentials.
async fn metrics(State(app): State<App>) -> Response {
    let body = crate::metrics::render(&app.db, &app.queue).await;
    (
        [("content-type", "text/plain; version=0.0.4; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn cluster(State(app): State<App>) -> Reply {
    let c = app.db.pool.get().await?;
    let workers:Vec<Value>=c.query("SELECT id,concurrency,last_seen,runners FROM rf_workers WHERE last_seen>now()-interval '10 seconds' ORDER BY id",&[]).await?
        .iter().map(|r|json!({"id":r.get::<_,&str>(0),"concurrency":r.get::<_,i32>(1),"lastSeenAt":r.get::<_,Timestamp>(2),"runners":r.get::<_,Value>(3)})).collect();
    let r = c
        .query_one(
            "SELECT count(*) FILTER(WHERE status='new'),count(*) FILTER(WHERE status='running'),count(*) FILTER(WHERE status='new' AND published_at IS NULL)
                     FROM rf_executions WHERE status IN ('new','running')",
            &[],
        )
        .await?;
    let (mode, redis, outbox) = if let Some(q) = &app.queue {
        (
            "queue",
            q.stats()
                .await
                .unwrap_or_else(|_| json!({"online":false,"backend":"redis-streams"})),
            r.get::<_, i64>(2),
        )
    } else {
        ("regular", json!({"backend":"postgres","online":true}), 0)
    };
    Ok(Json(
        json!({"mode":mode,"workers":workers,"redis":redis,"queue":{"new":r.get::<_,i64>(0),"running":r.get::<_,i64>(1),"outbox":outbox}}),
    ))
}

#[derive(Debug)]
struct ApiError(StatusCode, String);
impl ApiError {
    fn bad(m: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, m.into())
    }
    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, "Not found".into())
    }
    fn conflict(m: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, m.into())
    }
    fn unauthorized() -> Self {
        Self(StatusCode::UNAUTHORIZED, "Unauthorized".into())
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"message":self.1}))).into_response()
    }
}
impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        if e.is::<IdempotencyConflict>() {
            return Self(StatusCode::UNPROCESSABLE_ENTITY, e.to_string());
        }
        if let Some(pg) = e.downcast_ref::<tokio_postgres::Error>() {
            match pg.code().map(|s| s.code()) {
                Some("23505") => {
                    return Self::conflict("Duplicate id, credential name or webhook route");
                }
                Some("22P05" | "22021" | "54001") => {
                    return Self::bad("Invalid or excessively nested data");
                }
                _ => (),
            }
        }
        tracing::error!(error=%e,"request failed");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal server error".into(),
        )
    }
}
impl From<tokio_postgres::Error> for ApiError {
    fn from(e: tokio_postgres::Error) -> Self {
        Self::from(anyhow::Error::from(e))
    }
}
impl From<deadpool_postgres::PoolError> for ApiError {
    fn from(_: deadpool_postgres::PoolError) -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "Database unavailable".into(),
        )
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    cursor: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
    active: Option<bool>,
    name: Option<String>,
    is_archived: Option<bool>,
    exclude_pinned_data: Option<bool>,
    publish_if_active: Option<bool>,
    status: Option<String>,
    workflow_id: Option<String>,
    include_data: Option<bool>,
    started_after: Option<Timestamp>,
    started_before: Option<Timestamp>,
    redact_execution_data: Option<bool>,
    sort_by: Option<String>,
    sort_order: Option<String>,
}
struct Page {
    offset: i64,
    take: i64,
}
impl Params {
    fn page(&self) -> Result<Page, ApiError> {
        let offset = match &self.cursor {
            Some(cursor) => URL_SAFE_NO_PAD
                .decode(cursor)
                .ok()
                .and_then(|s| String::from_utf8(s).ok())
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| ApiError::bad("Invalid cursor"))?,
            None => self.offset.unwrap_or(0),
        };
        let limit = self.limit.unwrap_or(100);
        if !(1..=250).contains(&limit) || !(0..=i32::MAX as i64).contains(&offset) {
            return Err(ApiError::bad("Expected limit 1..250 and a valid offset"));
        }
        Ok(Page {
            offset,
            take: limit + 1,
        })
    }
}
impl Page {
    fn response(&self, mut rows: Vec<Value>) -> Reply {
        let cursor = if rows.len() >= self.take as usize {
            rows.pop();
            Some(URL_SAFE_NO_PAD.encode((self.offset + self.take - 1).to_string()))
        } else {
            None
        };
        Ok(Json(json!({"data":rows,"nextCursor":cursor})))
    }
}

fn name(body: &Value) -> Result<&str, ApiError> {
    body["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| ApiError::bad("name must be 1..256 bytes"))
}

fn idempotency(headers: &HeaderMap) -> Result<Option<&str>, ApiError> {
    headers
        .get("idempotency-key")
        .map(|v| {
            v.to_str()
                .ok()
                .filter(|s| {
                    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_graphic())
                })
                .ok_or_else(|| ApiError::bad("Invalid Idempotency-Key"))
        })
        .transpose()
}

fn body(bytes: bytes::Bytes) -> Result<Value, ApiError> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| ApiError::bad("Expected JSON object"))
}
