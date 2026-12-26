use super::*;
use axum::http::Method;
use std::collections::HashMap;

pub(super) async fn receive(
    State(a): State<App>,
    Path(path): Path<String>,
    method: Method,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    bytes: bytes::Bytes,
) -> Result<Response, ApiError> {
    if let Some(key) = &a.webhook_key
        && !matches_key(
            key,
            headers
                .get("X-RustFlow-Webhook-Key")
                .and_then(|h| h.to_str().ok()),
        )
    {
        return Err(ApiError::unauthorized());
    }
    let path = path.trim_matches('/');
    let c = a.db.pool.get().await?;
    let r = c
        .query_opt(
            "SELECT h.node,v.doc FROM rf_hooks h JOIN rf_workflows w ON h.workflow_id=w.id
        JOIN rf_versions v ON v.id=w.published WHERE h.method=$1 AND h.path=$2",
            &[&method.as_str(), &path],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    let start: &str = r.get(0);
    let doc: Value = r.get(1);
    let node = doc["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == start)
        .unwrap();
    let p = &node["parameters"];
    let data: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes).map_err(|_| ApiError::bad("Webhook expects a JSON body"))?
    };
    // Do not persist authorization, cookies, API keys or arbitrary proxy headers.
    let mut safe = json!({});
    for key in [
        "content-type",
        "user-agent",
        "accept",
        "host",
        "x-request-id",
    ] {
        if let Some(value) = headers.get(key).and_then(|s| s.to_str().ok()) {
            safe[key] = json!(value);
        }
    }
    let input = json!([{"headers":safe,"query":query,"params":{},"body":data,
        "webhookUrl":format!("/webhook/{path}"),"executionMode":"production"}]);
    let id = Submission {
        workflow: &doc,
        start,
        input: &input,
        mode: "webhook",
        retry_of: None,
        key: idempotency(&headers)?,
    }
    .enqueue(&c)
    .await?;
    drop(c);
    let mut response = if p["responseMode"] == "lastNode" {
        tokio::time::timeout(a.webhook_timeout, wait(&a, id, &p["responseData"]))
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!("Timed out waiting for execution {id}, still queued or running"),
                )
            })??
    } else {
        Json(json!({"message":"Workflow was started","executionId":id.to_string()})).into_response()
    };
    response
        .headers_mut()
        .insert("x-execution-id", id.to_string().parse().unwrap());
    Ok(response)
}

async fn wait(app: &App, id: i64, mode: &Value) -> Result<Response, ApiError> {
    let mut events = app.queue.as_ref().map(|q| q.completed.subscribe());
    loop {
        let r = app
            .db
            .pool
            .get()
            .await?
            .query_opt(
                "SELECT status,result FROM rf_executions WHERE id=$1",
                &[&id],
            )
            .await?
            .ok_or_else(ApiError::missing)?;
        match r.get::<_, &str>(0) {
            "new" | "running" => {
                // Pub/Sub is a fast wakeup, never the sole source of truth.
                let Some(events) = events.as_mut() else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let _ = tokio::time::timeout(Duration::from_millis(750), async {
                    while let Ok(done) = events.recv().await {
                        if done == id {
                            break;
                        }
                    }
                })
                .await;
            }
            "success" => {
                if mode == "noData" {
                    return Ok(StatusCode::OK.into_response());
                }
                let result: Value = r.get(1);
                let last = result["lastNodeExecuted"].as_str().unwrap_or("");
                let rows = result["runData"][last]
                    .as_array()
                    .and_then(|v| v.last())
                    .and_then(|v| v["data"]["main"][0].as_array())
                    .map_or(&[][..], |v| v.as_slice());
                let output = if mode == "allEntries" {
                    Value::Array(rows.iter().map(|r| r["json"].clone()).collect())
                } else {
                    rows.first().map_or(Value::Null, |r| r["json"].clone())
                };
                return Ok(Json(output).into_response());
            }
            _ => {
                return Err(ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Execution {id} failed"),
                ));
            }
        }
    }
}
