use crate::{db::Db, queue::Submission};
use anyhow::{Result, anyhow, bail, ensure};
use chrono::{DateTime, Duration as Delta, Utc};
use chrono_tz::Tz;
use croner::Cron;
use deadpool_postgres::Transaction;
use serde_json::{Value, json};
use tokio::time::{Duration, sleep};
use tokio_util::sync::CancellationToken;
use tracing::error;

pub const WEBHOOK: &str = "n8n-nodes-base.webhook";
pub const SCHEDULE: &str = "n8n-nodes-base.scheduleTrigger";
const MANUAL: &str = "n8n-nodes-base.manualTrigger";

fn parameter(rule: &Value, key: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    let val = match rule.get(key) {
        None => default,
        Some(v) => v.as_i64().ok_or_else(|| anyhow!("invalid {key}"))?,
    };
    ensure!((min..=max).contains(&val), "{key} must be in {min}..={max}");
    Ok(val)
}

fn next(rule: &Value, settings: &Value, after: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let tz: Tz = settings["timezone"]
        .as_str()
        .unwrap_or("UTC")
        .parse()
        .map_err(|_| anyhow!("invalid timezone"))?;
    let field = rule["field"].as_str().unwrap_or("days");
    let minute = parameter(rule, "triggerAtMinute", 0, 0, 59)?;
    let hour = parameter(rule, "triggerAtHour", 0, 0, 23)?;
    let n = parameter(rule, &format!("{field}Interval"), 1, 1, 100000)?;
    let expr = match field {
        "seconds" => return Ok(after + Delta::seconds(n)),
        "minutes" => return Ok(after + Delta::minutes(n)),
        "hours" if rule.get("triggerAtMinute").is_none() => return Ok(after + Delta::hours(n)),
        "hours" if n <= 24 => format!("0 {minute} */{n} * * *"),
        "days" if n == 1 => format!("0 {minute} {hour} * * *"),
        "days" if rule.get("triggerAtMinute").is_none() && rule.get("triggerAtHour").is_none() => {
            return Ok(after + Delta::days(n));
        }
        "cronExpression" => rule["expression"]
            .as_str()
            .ok_or_else(|| anyhow!("missing cron expression"))?
            .to_string(),
        _ => bail!("unsupported schedule, use a cronExpression"),
    };
    ensure!(
        expr.len() <= 256 && (5..=6).contains(&expr.split_whitespace().count()),
        "expected 5 or 6 cron fields"
    );
    let cron = expr
        .parse::<Cron>()
        .map_err(|_| anyhow!("invalid cron expression"))?;
    let due = cron
        .find_next_occurrence(&after.with_timezone(&tz), false)
        .map_err(|_| anyhow!("no next cron occurrence"))?;
    Ok(due.with_timezone(&Utc))
}

enum Registration<'a> {
    Hook(&'a str, String, &'a str),
    Timer(&'a str, &'a Value, DateTime<Utc>),
}

fn registrations(flow: &Value, now: DateTime<Utc>) -> Result<Vec<Registration<'_>>> {
    let mut result = vec![];
    // 这里刻意不用 unwrap：批量导入会把用户上传的任意 JSON 直接送进来，
    // 一个缺 name/type 的节点不该把整个请求打成 500。
    let nodes = flow["nodes"]
        .as_array()
        .ok_or_else(|| anyhow!("nodes must be an array"))?;
    for node in nodes {
        if node["disabled"] == true {
            continue;
        }
        let name = node["name"]
            .as_str()
            .ok_or_else(|| anyhow!("every node needs a string name"))?;
        let p = &node["parameters"];
        match node["type"]
            .as_str()
            .ok_or_else(|| anyhow!("node {name} has no type"))?
        {
            WEBHOOK => {
                let path = p["path"].as_str().unwrap_or("").trim_matches('/');
                ensure!(
                    !path.is_empty()
                        && path.len() <= 256
                        && path
                            .split('/')
                            .all(|s| !s.is_empty() && s != "." && s != "..")
                        && path
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_./~".contains(&b)),
                    "invalid static webhook path"
                );
                let method = p["httpMethod"]
                    .as_str()
                    .unwrap_or("GET")
                    .to_ascii_uppercase();
                ensure!(
                    matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE" | "PATCH"),
                    "unsupported webhook method"
                );
                ensure!(
                    p.get("authentication").is_none_or(|v| v == "none")
                        && node
                            .get("credentials")
                            .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty())),
                    "node authentication is unsupported, configure RUSTFLOW_WEBHOOK_KEY"
                );
                ensure!(
                    matches!(
                        p["responseMode"].as_str().unwrap_or("onReceived"),
                        "onReceived" | "lastNode"
                    ),
                    "unsupported responseMode"
                );
                ensure!(
                    matches!(
                        p["responseData"].as_str().unwrap_or("firstEntryJson"),
                        "firstEntryJson" | "allEntries" | "noData"
                    ),
                    "unsupported responseData"
                );
                ensure!(
                    p["options"].get("ipWhitelist").is_none()
                        && p["options"].get("allowedOrigins").is_none(),
                    "unsupported webhook access restrictions"
                );
                result.push(Registration::Hook(name, method, path));
            }
            SCHEDULE => {
                let rules = p["rule"]["interval"]
                    .as_array()
                    .filter(|a| !a.is_empty() && a.len() <= 16)
                    .ok_or_else(|| anyhow!("expected 1..16 schedule intervals"))?;
                for rule in rules {
                    ensure!(rule.is_object(), "invalid schedule interval");
                    result.push(Registration::Timer(
                        name,
                        rule,
                        next(rule, &flow["settings"], now)?,
                    ));
                }
            }
            _ => (),
        }
    }
    Ok(result)
}

pub fn validate(flow: &Value) -> Result<()> {
    registrations(flow, Utc::now())?;
    if let Some(v) = flow["settings"].get("executionTimeout") {
        ensure!(
            v.as_i64().is_some_and(|t| (-1..=3600).contains(&t)),
            "invalid executionTimeout"
        );
    }
    Ok(())
}

pub async fn replace(tx: &Transaction<'_>, id: &str, doc: Option<&Value>) -> Result<()> {
    tx.execute("DELETE FROM rf_hooks WHERE workflow_id=$1", &[&id])
        .await?;
    tx.execute("DELETE FROM rf_timers WHERE workflow_id=$1", &[&id])
        .await?;
    if let Some(flow) = doc {
        let now = tx.query_one("SELECT now()", &[]).await?.get(0);
        for reg in registrations(flow, now)? {
            match reg {
                Registration::Hook(name, method, path) => {
                    tx.execute(
                        "INSERT INTO rf_hooks(method,path,workflow_id,node) VALUES($1,$2,$3,$4)",
                        &[&method, &path, &id, &name],
                    )
                    .await?;
                }
                Registration::Timer(name, rule, due) => {
                    tx.execute(
                        "INSERT INTO rf_timers(node,workflow_id,rule,due) VALUES($1,$2,$3,$4)",
                        &[&name, &id, &rule, &due],
                    )
                    .await?;
                }
            }
        }
    }
    Ok(())
}

pub fn start_node<'a>(doc: &'a Value, requested: Option<&str>) -> Result<&'a str> {
    let nodes = doc["nodes"]
        .as_array()
        .ok_or_else(|| anyhow!("nodes must be an array"))?;
    let mut targets = std::collections::HashSet::new();
    for ports in doc["connections"]
        .as_object()
        .ok_or_else(|| anyhow!("connections must be an object"))?
        .values()
    {
        for e in ports["main"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_array)
            .flatten()
        {
            if let Some(target) = e["node"].as_str() {
                targets.insert(target);
            }
        }
    }
    let mut roots = nodes.iter().filter(|n| {
        n["disabled"] != true
            && n["name"]
                .as_str()
                .is_none_or(|name| !targets.contains(name))
    });
    let selected = match requested {
        Some(name) => roots.find(|n| n["name"] == name),
        None => roots
            .clone()
            .find(|n| n["type"] == MANUAL)
            .or_else(|| roots.next()),
    };
    selected
        .and_then(|v| v["name"].as_str())
        .ok_or_else(|| anyhow!("no matching enabled start node"))
}

// Lock the timer and commit both the enqueue and next firing together.
// Coalesce missed intervals into one firing after master's downtime.
async fn tick(db: &Db) -> Result<bool> {
    let mut c = db.pool.get().await?;
    let tx = c.transaction().await?;
    let Some(r) = tx
        .query_opt(
            "SELECT t.id,t.node,t.rule,t.due,v.doc,now() FROM rf_timers t
        JOIN rf_workflows w ON w.id=t.workflow_id JOIN rf_versions v ON w.published=v.id
        WHERE due<=now() ORDER BY due LIMIT 1 FOR UPDATE OF t SKIP LOCKED",
            &[],
        )
        .await?
    else {
        return Ok(false);
    };
    let (id, node, rule, due, doc, now): (i64, &str, Value, DateTime<Utc>, Value, DateTime<Utc>) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5));
    let mut next_time = next(&rule, &doc["settings"], due)?;
    if next_time <= now {
        next_time = next(&rule, &doc["settings"], now)?;
    }
    Submission {
        workflow: &doc,
        start: node,
        input: &json!([{"timestamp":due}]),
        mode: "trigger",
        retry_of: None,
        key: None,
    }
    .enqueue(&tx)
    .await?;
    tx.execute(
        "UPDATE rf_timers SET due=$2 WHERE id=$1",
        &[&id, &next_time],
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn scheduler(db: Db, stop: CancellationToken) {
    while !stop.is_cancelled() {
        match tick(&db).await {
            Ok(true) => continue,
            Ok(false) => (),
            Err(e) => error!(error=%e,"scheduler failed"),
        }
        tokio::select! {_=sleep(Duration::from_millis(300))=>(),_=stop.cancelled()=>break}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoned_cron_and_invalid_schedule() {
        let t = "2026-02-01T00:01:00Z".parse().unwrap();
        let rule = json!({"field":"cronExpression","expression":"0 9 * * 1-5"});
        assert_eq!(
            next(&rule, &json!({"timezone":"Asia/Shanghai"}), t).unwrap(),
            "2026-02-02T01:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert!(
            next(
                &json!({"field":"seconds","secondsInterval":0}),
                &json!({}),
                t
            )
            .is_err()
        );
    }
}
