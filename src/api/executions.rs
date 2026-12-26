use super::*;
use deadpool_postgres::GenericClient;
use futures_util::TryStreamExt;
use tokio_postgres::Row;

const FIELDS: &str = "id,workflow_id,snapshot->>'name' AS name,snapshot->>'versionId' AS version,
    status,mode,retry_of,retry_success_id,started_at,stopped_at,created_at,worker,attempts,
    COALESCE(pg_column_size(result),0) AS size";

fn present(row: &Row, include: bool) -> Value {
    let status: &str = row.get("status");
    let mut v = json!({
        "id":row.get::<_,i64>("id").to_string(),"finished":status=="success",
        "workflowId":row.get::<_,&str>("workflow_id"),"workflowName":row.get::<_,&str>("name"),
        "workflowVersionId":row.get::<_,&str>("version"),
        "mode":row.get::<_,&str>("mode"),"status":status,
        "retryOf":row.get::<_,Option<i64>>("retry_of").map(|n|n.to_string()),
        "retrySuccessId":row.get::<_,Option<i64>>("retry_success_id").map(|n|n.to_string()),
        "startedAt":row.get::<_,Option<Timestamp>>("started_at"),"stoppedAt":row.get::<_,Option<Timestamp>>("stopped_at"),
        "createdAt":row.get::<_,Timestamp>("created_at"),"waitTill":null,"storedAt":"db",
        "jsonSizeBytes":row.get::<_,i32>("size"),
        "workerId":row.get::<_,Option<&str>>("worker"),"attempts":row.get::<_,i32>("attempts")
    });
    if include {
        v["data"] = json!({"startData":{}});
        v["data"]["resultData"] = row
            .get::<_, Option<Value>>("result")
            .unwrap_or_else(|| json!({"runData":{}}));
        v["workflowData"] = row.get("snapshot");
        v["customData"] = json!({});
    }
    v
}

fn fields(include: bool) -> String {
    if include {
        format!("{FIELDS},snapshot,result")
    } else {
        FIELDS.into()
    }
}
fn include(q: &Params) -> bool {
    q.include_data.unwrap_or(false) && !q.redact_execution_data.unwrap_or(false)
}
async fn get(c: &impl GenericClient, id: i64, details: bool) -> Reply {
    let row = c
        .query_opt(
            &format!("SELECT {} FROM rf_executions WHERE id=$1", fields(details)),
            &[&id],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    Ok(Json(present(&row, details)))
}

pub(super) async fn read(
    State(a): State<App>,
    Path(id): Path<i64>,
    Query(q): Query<Params>,
) -> Reply {
    get(&a.db.pool.get().await?, id, include(&q)).await
}
pub(super) async fn list(State(a): State<App>, Query(q): Query<Params>) -> Reply {
    let page = q.page()?;
    let details = include(&q);
    let c = a.db.pool.get().await?;
    // Keyset pagination remains stable as workers complete and new jobs arrive.
    let before = if q.cursor.is_some() {
        Some(page.offset)
    } else {
        None
    };
    let sql=format!("SELECT {} FROM rf_executions
        WHERE ($1::text IS NULL OR workflow_id=$1) AND ($2::text IS NULL OR status=$2)
          AND ($3::timestamptz IS NULL OR started_at>$3) AND ($4::timestamptz IS NULL OR started_at<$4)
          AND ($5::bigint IS NULL OR id<$5)
        ORDER BY id DESC LIMIT $6",fields(details));
    let args: [&(dyn tokio_postgres::types::ToSql + Sync); 6] = [
        &q.workflow_id,
        &q.status,
        &q.started_after,
        &q.started_before,
        &before,
        &page.take,
    ];
    let rows = c.query_raw(&sql, args).await?;
    tokio::pin!(rows);
    let mut data = vec![];
    let mut bytes = 0;
    let mut cursor = None;
    let mut last_id = 0;
    while let Some(row) = rows.try_next().await? {
        if data.len() + 1 == page.take as usize || bytes > 16 * 1024 * 1024 {
            cursor = Some(URL_SAFE_NO_PAD.encode(last_id.to_string()));
            break;
        }
        last_id = row.get::<_, i64>("id");
        if details {
            bytes += row.raw_size_bytes();
        }
        data.push(present(&row, details));
    }
    let mut result = json!({"nextCursor":cursor});
    result["data"] = Value::Array(data);
    Ok(Json(result))
}

async fn latest(c: &impl GenericClient, id: &str) -> Result<Value, ApiError> {
    let row = c
        .query_opt(
            "SELECT v.doc FROM rf_workflows w JOIN rf_versions v ON v.id=w.version_id
        WHERE w.id=$1 AND NOT w.archived",
            &[&id],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    Ok(row.get(0))
}

pub(super) async fn run(
    State(a): State<App>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: bytes::Bytes,
) -> Reply {
    let v = body(bytes)?;
    let c = a.db.pool.get().await?;
    let doc = latest(&c, &id).await?;
    let start = triggers::start_node(&doc, v["startNode"].as_str())
        .map_err(|e| ApiError::bad(e.to_string()))?;
    let input = match (v.get("input"), v.get("items")) {
        (None, None) => json!([{}]),
        (Some(Value::Object(x)), None) => json!([x]),
        (Some(Value::Array(xs)), None) | (None, Some(Value::Array(xs)))
            if (1..=5000).contains(&xs.len()) && xs.iter().all(Value::is_object) =>
        {
            json!(xs)
        }
        _ => {
            return Err(ApiError::bad(
                "Expected input object or 1..5000 input objects",
            ));
        }
    };
    let id = Submission {
        workflow: &doc,
        start,
        input: &input,
        mode: "manual",
        retry_of: None,
        key: idempotency(&headers)?,
    }
    .enqueue(&c)
    .await?;
    Ok(Json(json!({"executionId":id.to_string()})))
}

pub(super) async fn stop(State(a): State<App>, Path(id): Path<i64>) -> Reply {
    let c = a.db.pool.get().await?;
    c.execute(
        "UPDATE rf_executions SET status='canceled',stopped_at=now(),lease_until=NULL
        WHERE id=$1 AND status IN ('new','running')",
        &[&id],
    )
    .await?;
    get(&c, id, false).await
}

pub(super) async fn retry(
    State(a): State<App>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    bytes: bytes::Bytes,
) -> Reply {
    let v = body(bytes)?;
    replay::write(
        &a.db,
        &headers,
        &format!("executions/{id}/retry"),
        v,
        async |tx, v| {
            let r = tx
                .query_opt("SELECT * FROM rf_executions WHERE id=$1 FOR UPDATE", &[&id])
                .await?
                .ok_or_else(ApiError::missing)?;
            if !matches!(r.get::<_, &str>("status"), "error" | "crashed" | "canceled") {
                return Err(ApiError::conflict(
                    "Only failed or canceled executions can be retried",
                ));
            }
            let workflow = if v["loadWorkflow"] == true {
                latest(tx, r.get("workflow_id")).await?
            } else {
                r.get("snapshot")
            };
            let start = triggers::start_node(&workflow, Some(r.get("start_node")))
                .map_err(|e| ApiError::bad(e.to_string()))?;
            let input: Value = r.get("input");
            let new_id = Submission {
                workflow: &workflow,
                start,
                input: &input,
                mode: "retry",
                retry_of: Some(id),
                key: None,
            }
            .enqueue(tx)
            .await?;
            get(tx, new_id, false).await
        },
    )
    .await
}

pub(super) async fn delete(State(a): State<App>, Path(id): Path<i64>) -> Reply {
    let mut c = a.db.pool.get().await?;
    let tx = c.transaction().await?;
    let r = tx
        .query_opt(
            &format!("SELECT {FIELDS} FROM rf_executions WHERE id=$1 FOR UPDATE"),
            &[&id],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    if matches!(r.get::<_, &str>("status"), "new" | "running") {
        return Err(ApiError::conflict("Stop the execution before deleting it"));
    }
    tx.execute("DELETE FROM rf_executions WHERE id=$1", &[&id])
        .await?;
    tx.commit().await?;
    Ok(Json(present(&r, false)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopFilter {
    status: Vec<String>,
    workflow_id: Option<String>,
    started_after: Option<Timestamp>,
    started_before: Option<Timestamp>,
}

pub(super) async fn stop_many(
    State(a): State<App>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    replay::write(&a.db,&headers,"executions/stop",v,async|tx,v|{
        let filter:StopFilter=serde_json::from_value(v).map_err(|_|ApiError::bad("Invalid stop filter"))?;
        if filter.status.is_empty(){return Err(ApiError::bad("Missing statuses"))}
        let mut statuses=Vec::new();
        for status in filter.status{
            match status.as_str(){
                "queued"=>statuses.push("new"),
                "running"=>statuses.push("running"),
                "waiting"=>(),
                _=>return Err(ApiError::bad("Expected queued, running or waiting")),
            }
        }
        let flow=filter.workflow_id.filter(|s|s!="all");
        let count=tx.execute("WITH targets AS MATERIALIZED (SELECT id FROM rf_executions
             WHERE status=ANY($1::text[]) AND ($2::text IS NULL OR workflow_id=$2)
             AND ($3::timestamptz IS NULL OR started_at>$3) AND ($4::timestamptz IS NULL OR started_at<$4)
             ORDER BY id FOR UPDATE)
             UPDATE rf_executions e SET status='canceled',stopped_at=now(),lease_until=NULL
             FROM targets t WHERE e.id=t.id",
             &[&statuses,&flow,&filter.started_after,&filter.started_before]).await?;
        Ok(Json(json!({"stopped":count})))
    }).await
}
