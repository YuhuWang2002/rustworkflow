use super::*;
use deadpool_postgres::{GenericClient, Transaction};
use tokio_postgres::Row;
use uuid::Uuid;

const SELECT: &str = "SELECT w.*,v.doc,p.doc as live,p.created_at as published_at
    FROM rf_workflows w JOIN rf_versions v ON v.id=w.version_id
    LEFT JOIN rf_versions p ON w.published=p.id";

fn present(row: &Row, exclude_pin: bool) -> Value {
    let mut doc: Value = row.get("doc");
    let live: Option<Value> = row.get("live");
    let count = live
        .as_ref()
        .and_then(|d| d["nodes"].as_array())
        .map_or(0, |ns| {
            ns.iter()
                .filter(|n| {
                    n["disabled"] != true
                        && matches!(
                            n["type"].as_str(),
                            Some(triggers::SCHEDULE | triggers::WEBHOOK)
                        )
                })
                .count()
        });
    let active=live.map(|v|json!({"versionId":v["versionId"],"workflowId":v["id"],
        "nodes":v["nodes"],"connections":v["connections"],"name":v["name"],
        "authors":"RustFlow","createdAt":row.get::<_,Timestamp>("published_at"),"updatedAt":row.get::<_,Timestamp>("published_at")}));
    let info = json!({"createdAt":row.get::<_,Timestamp>("created_at"),"updatedAt":row.get::<_,Timestamp>("updated_at"),
        "versionCounter":row.get::<_,i32>("revision"),"active":active.is_some(),
        "activeVersionId":row.get::<_,Option<&str>>("published"),"activeVersion":active,
        "isArchived":row.get::<_,bool>("archived"),"triggerCount":count,
        "sourceWorkflowId":null,"tags":[],"shared":[],"parentFolder":null});
    doc.as_object_mut()
        .unwrap()
        .extend(info.as_object().unwrap().clone());
    if exclude_pin {
        doc.as_object_mut().unwrap().remove("pinData");
    }
    doc
}

fn compile(id: &str, mut body: Value) -> Result<Value, ApiError> {
    super::import::upgrade(&mut body).map_err(ApiError::bad)?;
    let name = name(&body)?.to_string();
    let mut doc = json!({"id":id,"name":name,"versionId":Uuid::new_v4(),
        "settings":{},"connections":{},"description":null,"nodeGroups":[],
        "pinData":null,"staticData":null,"meta":null});
    for key in [
        "description",
        "nodes",
        "settings",
        "connections",
        "staticData",
        "pinData",
        "meta",
        "nodeGroups",
    ] {
        if body.get(key).is_some() {
            doc[key] = body[key].take();
        }
    }
    if !doc["settings"].is_object() {
        return Err(ApiError::bad("settings must be an object"));
    }
    engine::validate(&doc).map_err(ApiError::bad)?;
    triggers::validate(&doc).map_err(|e| ApiError::bad(e.to_string()))?;
    Ok(doc)
}

async fn insert_version(tx: &Transaction<'_>, doc: &Value) -> Result<(), ApiError> {
    tx.execute(
        "INSERT INTO rf_versions(id,workflow_id,doc) VALUES($1,$2,$3)",
        &[
            &doc["versionId"].as_str().unwrap(),
            &doc["id"].as_str().unwrap(),
            doc,
        ],
    )
    .await?;
    Ok(())
}

async fn get(c: &impl GenericClient, id: &str, exclude_pin: bool) -> Reply {
    let row = c
        .query_opt(&format!("{SELECT} WHERE w.id=$1"), &[&id])
        .await?
        .ok_or_else(ApiError::missing)?;
    Ok(Json(present(&row, exclude_pin)))
}

pub(super) async fn create(
    State(a): State<App>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    replay::write(&a.db, &headers, "workflows", v, async |tx, v| {
        let id = db::new_id();
        let doc = compile(&id, v)?;
        tx.execute(
            "INSERT INTO rf_workflows(id,version_id) VALUES($1,$2)",
            &[&id, &doc["versionId"].as_str().unwrap()],
        )
        .await?;
        insert_version(tx, &doc).await?;
        get(tx, &id, false).await
    })
    .await
}

pub(super) async fn read(
    State(a): State<App>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    get(
        &a.db.pool.get().await?,
        &id,
        q.exclude_pinned_data.unwrap_or(false),
    )
    .await
}

pub(super) async fn list(State(a): State<App>, Query(q): Query<Params>) -> Reply {
    let p = q.page()?;
    let column = match q.sort_by.as_deref().unwrap_or("id") {
        "id" => "w.id",
        "createdAt" => "w.created_at",
        "updatedAt" => "w.updated_at",
        "name" => "lower(v.doc->>'name')",
        "active" => "(w.published IS NOT NULL)",
        "isArchived" => "w.archived",
        "versionCounter" => "w.revision",
        "versionId" => "w.version_id",
        "activeVersionId" => "w.published",
        _ => return Err(ApiError::bad("Unsupported sortBy")),
    };
    let order = match q.sort_order.as_deref().unwrap_or("asc") {
        "asc" => "ASC",
        "desc" => "DESC",
        _ => return Err(ApiError::bad("Invalid sortOrder")),
    };
    let rows=a.db.pool.get().await?.query(&format!("{SELECT}
        WHERE ($1::boolean IS NULL OR $1=(w.published IS NOT NULL)) AND ($2::boolean IS NULL OR $2=w.archived)
          AND ($3::text IS NULL OR v.doc->>'name'=$3)
        ORDER BY {column} {order},w.id LIMIT $4 OFFSET $5"),&[&q.active,&q.is_archived,&q.name,&p.take,&p.offset]).await?;
    p.response(
        rows.iter()
            .map(|r| present(r, q.exclude_pinned_data.unwrap_or(false)))
            .collect(),
    )
}

enum Action {
    Edit(Value, bool),
    Publish(Option<String>),
    Unpublish,
    Archive(bool),
    Delete,
}

// Serialize mutations per workflow. Publishing, webhook uniqueness, timer
// installation and the current version pointer commit or roll back together.
async fn change(a: App, id: String, action: Action) -> Reply {
    let mut c = a.db.pool.get().await?;
    let tx = c.transaction().await?;
    let row = tx
        .query_opt("SELECT * FROM rf_workflows WHERE id=$1 FOR UPDATE", &[&id])
        .await?
        .ok_or_else(ApiError::missing)?;
    let mut archived: bool = row.get("archived");
    let mut current: String = row.get("version_id");
    let previous: Option<String> = row.get("published");
    let mut live = previous.clone();
    let mut delta = 0i32;
    match action {
        Action::Delete => {
            let result = get(&tx, &id, false).await?;
            tx.execute("DELETE FROM rf_workflows WHERE id=$1", &[&id])
                .await?;
            tx.commit().await?;
            return Ok(result);
        }
        Action::Archive(flag) => {
            archived = flag;
            if flag {
                live = None;
            }
        }
        Action::Unpublish => live = None,
        Action::Publish(version) => {
            if archived {
                return Err(ApiError::conflict("Cannot publish archived workflow"));
            }
            live = Some(version.unwrap_or_else(|| current.clone()));
        }
        Action::Edit(doc, publish) => {
            if archived {
                return Err(ApiError::conflict("Cannot update archived workflow"));
            }
            current = doc["versionId"].as_str().unwrap().into();
            insert_version(&tx, &doc).await?;
            delta = 1;
            if live.is_some() && publish {
                live = Some(current.clone());
            }
        }
    }
    if live != previous {
        let doc = if let Some(v) = &live {
            let r = tx
                .query_opt(
                    "SELECT doc FROM rf_versions WHERE workflow_id=$1 AND id=$2",
                    &[&id, v],
                )
                .await?
                .ok_or_else(ApiError::missing)?;
            Some(r.get::<_, Value>("doc"))
        } else {
            None
        };
        triggers::replace(&tx, &id, doc.as_ref()).await?;
    }
    tx.execute("UPDATE rf_workflows SET published=$2,version_id=$3,archived=$4,updated_at=now(),revision=revision+$5 WHERE id=$1",
        &[&id,&live,&current,&archived,&delta]).await?;
    let result = get(&tx, &id, false).await?;
    tx.commit().await?;
    Ok(result)
}

pub(super) async fn update(
    State(a): State<App>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
    Json(v): Json<Value>,
) -> Reply {
    let doc = compile(&id, v)?;
    change(
        a,
        id,
        Action::Edit(doc, q.publish_if_active.unwrap_or(true)),
    )
    .await
}
pub(super) async fn activate(
    State(a): State<App>,
    Path(id): Path<String>,
    bytes: bytes::Bytes,
) -> Reply {
    let v = body(bytes)?;
    let version = match v.get("versionId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(ApiError::bad("Invalid versionId")),
    };
    change(a, id, Action::Publish(version)).await
}
pub(super) async fn deactivate(State(a): State<App>, Path(id): Path<String>) -> Reply {
    change(a, id, Action::Unpublish).await
}
pub(super) async fn archive(State(a): State<App>, Path(id): Path<String>) -> Reply {
    change(a, id, Action::Archive(true)).await
}
pub(super) async fn unarchive(State(a): State<App>, Path(id): Path<String>) -> Reply {
    change(a, id, Action::Archive(false)).await
}
pub(super) async fn delete(State(a): State<App>, Path(id): Path<String>) -> Reply {
    change(a, id, Action::Delete).await
}

pub(super) async fn history(
    State(a): State<App>,
    Path(id): Path<String>,
    Query(q): Query<Params>,
) -> Reply {
    let p = q.page()?;
    let rows =
        a.db.pool
            .get()
            .await?
            .query(
                "SELECT id,doc->>'name',doc->>'description',created_at
        FROM rf_versions WHERE workflow_id=$1 ORDER BY created_at DESC LIMIT $2 OFFSET $3",
                &[&id, &p.take, &p.offset],
            )
            .await?;
    if rows.is_empty() && p.offset == 0 {
        return Err(ApiError::missing());
    }
    p.response(
        rows.iter()
            .map(|r| {
                json!({"workflowId":id,"versionId":r.get::<_,&str>(0),
        "authors":"RustFlow","name":r.get::<_,&str>(1),"description":r.get::<_,Option<&str>>(2),
        "createdAt":r.get::<_,Timestamp>(3),"updatedAt":r.get::<_,Timestamp>(3)})
            })
            .collect(),
    )
}

pub(super) async fn version(
    State(a): State<App>,
    Path((id, version)): Path<(String, String)>,
) -> Reply {
    let row =
        a.db.pool
            .get()
            .await?
            .query_opt(
                "SELECT doc,created_at FROM rf_versions WHERE workflow_id=$1 AND id=$2",
                &[&id, &version],
            )
            .await?
            .ok_or_else(ApiError::missing)?;
    let mut v: Value = row.get(0);
    v["workflowId"] = json!(id);
    v["authors"] = json!("RustFlow");
    v["createdAt"] = json!(row.get::<_, Timestamp>(1));
    v["updatedAt"] = v["createdAt"].clone();
    Ok(Json(v))
}

pub(super) async fn publication(State(a): State<App>, Path(id): Path<String>) -> Reply {
    let row =
        a.db.pool
            .get()
            .await?
            .query_opt(
                "SELECT w.published,v.doc FROM rf_workflows w
        LEFT JOIN rf_versions v ON w.published=v.id WHERE w.id=$1",
                &[&id],
            )
            .await?
            .ok_or_else(ApiError::missing)?;
    let live: Option<&str> = row.get(0);
    let doc: Option<Value> = row.get(1);
    let triggers:Vec<_>=doc.as_ref().and_then(|v|v["nodes"].as_array()).into_iter().flatten()
        .filter(|n|n["disabled"]!=true && matches!(n["type"].as_str(),Some(triggers::SCHEDULE|triggers::WEBHOOK)))
        .map(|n|json!({"nodeId":n.get("id").unwrap_or(&n["name"]),"status":"activated","errorMessage":null})).collect();
    Ok(Json(
        json!({"status":if live.is_some(){"published"}else{"not_published"},
        "liveVersionId":live,"versionId":live,"pendingVersionId":null,"errorMessage":null,"triggers":triggers}),
    ))
}
