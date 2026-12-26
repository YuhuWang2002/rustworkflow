use super::*;
use tokio_postgres::Row;

fn public(r: &Row) -> Value {
    json!({"id":r.get::<_,&str>("id"),"name":r.get::<_,&str>("name"),"type":r.get::<_,&str>("kind"),
        "description":r.get::<_,Option<&str>>("description"),
        "createdAt":r.get::<_,Timestamp>("created_at"),"updatedAt":r.get::<_,Timestamp>("updated_at"),
        "isManaged":false,"isGlobal":false,"isResolvable":false,"resolvableAllowFallback":false,
        "resolverId":null,"shared":[]})
}

pub(super) async fn list(State(a): State<App>, Query(params): Query<Params>) -> Reply {
    let p = params.page()?;
    let rows =
        a.db.pool
            .get()
            .await?
            .query(
                "SELECT id,name,kind,description,created_at,updated_at FROM rf_credentials
        ORDER BY created_at,id LIMIT $1 OFFSET $2",
                &[&p.take, &p.offset],
            )
            .await?;
    p.response(rows.iter().map(public).collect())
}

pub(super) async fn read(State(a): State<App>, Path(id): Path<String>) -> Reply {
    let r = a
        .db
        .pool
        .get()
        .await?
        .query_opt(
            "SELECT id,name,kind,description,created_at,updated_at FROM rf_credentials WHERE id=$1",
            &[&id],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    Ok(Json(public(&r)))
}

fn description(v: &Value) -> Result<Option<&str>, ApiError> {
    match &v["description"] {
        Value::Null => Ok(None),
        Value::String(s) if s.chars().count() <= 512 => {
            Ok(Some(s.trim()).filter(|x| !x.is_empty()))
        }
        _ => Err(ApiError::bad(
            "description must be a string of up to 512 characters or null",
        )),
    }
}

/// HTTP credentials are plain name/value pairs; keep the shapes n8n expects so
/// exported credentials import unchanged.
fn http_credential(kind: &str, data: &Value) -> Result<(), String> {
    let text = |key: &str, max: usize| -> Result<String, String> {
        data[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|s| s.chars().count() <= max)
            .map(str::to_owned)
            .ok_or_else(|| {
                format!(
                    "{} must be a non-empty string of up to {max} characters",
                    key
                )
            })
    };
    match kind {
        "httpBasicAuth" => {
            text("user", 256)?;
            match &data["password"] {
                Value::String(s) if s.chars().count() <= 512 => Ok(()),
                Value::Null => Ok(()),
                _ => Err("password must be a string of up to 512 characters".into()),
            }
        }
        "httpHeaderAuth" => {
            let name = text("name", 128)?;
            if name
                .chars()
                .any(|c| !c.is_ascii() || c.is_control() || c == ':')
            {
                return Err("header name must be ASCII without ':' or control characters".into());
            }
            match &data["value"] {
                Value::String(s) if s.chars().count() <= 4096 => Ok(()),
                _ => Err("value must be a string of up to 4096 characters".into()),
            }
        }
        "httpQueryAuth" => {
            text("name", 128)?;
            match &data["value"] {
                Value::String(s) if s.chars().count() <= 4096 => Ok(()),
                _ => Err("value must be a string of up to 4096 characters".into()),
            }
        }
        _ => Err("unsupported credential type".into()),
    }
}

fn validate(kind: &str, data: &Value) -> Result<(), ApiError> {
    match kind {
        "mySql" => crate::mysql::config(data).map(|_| ()),
        "postgres" => sqlnode::validate_credential(data),
        "httpBasicAuth" | "httpHeaderAuth" | "httpQueryAuth" => http_credential(kind, data),
        _ => Err("unsupported credential type".into()),
    }
    .map_err(ApiError::bad)
}
pub(super) async fn create(
    State(a): State<App>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Reply {
    replay::write(&a.db,&headers,"credentials",v,async |tx,v| {
    let kind=v["type"].as_str().ok_or_else(||ApiError::bad("missing credential type"))?;
    let name = name(&v)?;
    let description = description(&v)?;
    let id = match v.get("id") {
        None => db::new_id(),
        Some(Value::String(s))
            if (1..=16).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) =>
        {
            s.clone()
        }
        _ => return Err(ApiError::bad("Invalid credential id")),
    };
    validate(kind,&v["data"])?;
    let secret = a.db.seal(&id, &v["data"])?;
    let r=tx.query_one("INSERT INTO rf_credentials(id,name,secret,description,kind) VALUES($1,$2,$3,$4,$5) RETURNING *",
        &[&id,&name,&secret,&description,&kind]).await?;
    Ok(Json(public(&r)))
}).await
}

pub(super) async fn update(
    State(a): State<App>,
    Path(id): Path<String>,
    Json(v): Json<Value>,
) -> Reply {
    if !v.is_object() {
        return Err(ApiError::bad("Expected credential patch"));
    }
    let mut c = a.db.pool.get().await?;
    let tx = c.transaction().await?;
    let old = tx
        .query_opt(
            "SELECT * FROM rf_credentials WHERE id=$1 FOR UPDATE",
            &[&id],
        )
        .await?
        .ok_or_else(ApiError::missing)?;
    let name = if v.get("name").is_some() {
        name(&v)?
    } else {
        old.get("name")
    };
    let desc: Option<&str> = if v.get("description").is_some() {
        description(&v)?
    } else {
        old.get("description")
    };
    let mut data = a.db.open(&id, old.get("secret"))?;
    if let Some(patch) = v.get("data") {
        if v["isPartialData"] == true {
            let map = patch
                .as_object()
                .ok_or_else(|| ApiError::bad("Invalid data"))?;
            data.as_object_mut().unwrap().extend(map.clone());
        } else {
            data = patch.clone();
        }
    }
    let kind: &str = old.get("kind");
    if v.get("type").is_some_and(|v| v != kind) {
        return Err(ApiError::bad("credential type cannot change"));
    }
    validate(kind, &data)?;
    let secret = a.db.seal(&id, &data)?;
    let r=tx.query_one("UPDATE rf_credentials SET name=$2,secret=$3,description=$4,updated_at=now() WHERE id=$1 RETURNING *",
        &[&id,&name,&secret,&desc]).await?;
    tx.commit().await?;
    Ok(Json(public(&r)))
}

pub(super) async fn delete(State(a): State<App>, Path(id): Path<String>) -> Reply {
    let r =
        a.db.pool
            .get()
            .await?
            .query_opt("DELETE FROM rf_credentials WHERE id=$1 RETURNING *", &[&id])
            .await?
            .ok_or_else(ApiError::missing)?;
    Ok(Json(public(&r)))
}

pub(super) async fn test(State(a): State<App>, Path(id): Path<String>) -> Reply {
    let r =
        a.db.pool
            .get()
            .await?
            .query_opt("SELECT secret,kind FROM rf_credentials WHERE id=$1", &[&id])
            .await?
            .ok_or_else(ApiError::missing)?;
    let data = a.db.open(&id, r.get(0))?;
    let kind = r.get::<_, &str>(1);
    Ok(Json(match kind {
        "mySql" => match crate::mysql::execute(&data, "SELECT 1", &[vec![]], true, false).await {
            Ok(_) => json!({"status":"OK","message":"Connection successful"}),
            Err(m) => json!({"status":"Error","message":m}),
        },
        "postgres" => match sqlnode::execute(&data, "SELECT 1", &[vec![]], true, false).await {
            Ok(_) => json!({"status":"OK","message":"Connection successful"}),
            Err(m) => json!({"status":"Error","message":m}),
        },
        // HTTP credentials only prove themselves on a real request: their
        // header or query pair is attached to whatever URL the node targets, so
        // there is nothing to dial here. Say so instead of faking an OK.
        _ => json!({
            "status":"Skipped",
            "message":"HTTP 凭据不单独握手，请在节点的“发送请求”里验证（命中 2xx 即视为有效）。"
        }),
    }))
}

pub(super) async fn schema(Path(kind): Path<String>) -> Reply {
    if kind == "mySql" {
        return Ok(Json(
            json!({"type":"object","required":["host","database","user"],"properties":{
                "host":{"type":"string"},"database":{"type":"string"},"user":{"type":"string"},"password":{"type":"string","writeOnly":true},
                "port":{"type":"number","default":3306},"ssl":{"type":"boolean","default":false}
            }}),
        ));
    }
    if kind == "httpBasicAuth" {
        return Ok(Json(
            json!({"type":"object","required":["user"],"properties":{
                "user":{"type":"string"},"password":{"type":"string","writeOnly":true}
            }}),
        ));
    }
    if kind == "httpHeaderAuth" || kind == "httpQueryAuth" {
        return Ok(Json(
            json!({"type":"object","required":["name","value"],"properties":{
                "name":{"type":"string"},"value":{"type":"string","writeOnly":true}
            }}),
        ));
    }
    if kind != "postgres" {
        return Err(ApiError::missing());
    }
    Ok(Json(
        json!({"type":"object","required":["host","database","user"],"properties":{
            "host":{"type":"string"},"database":{"type":"string"},"user":{"type":"string"},
            "password":{"type":"string","writeOnly":true},"port":{"type":"number","default":5432},
            "ssl":{"type":"string","enum":["disable","allow","require"],"default":"disable"},
            "caCertificate":{"type":"string"},"clientCertificate":{"type":"string"},
            "clientPrivateKey":{"type":"string","writeOnly":true},
            "allowUnauthorizedCerts":{"type":"boolean","enum":[false]},"sshTunnel":{"type":"boolean","enum":[false]}
        }}),
    ))
}
