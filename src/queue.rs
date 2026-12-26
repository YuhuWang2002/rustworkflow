//! Redis Streams consumer. Never hold a row lock while user SQL runs.
//! Each claim increments attempts, fencing out stale workers (including a
//! restarted process with the same worker ID). Side effects are at-least-once.
use anyhow::{Result, anyhow};
use deadpool_postgres::GenericClient;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::{
    task::JoinSet,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::{db::Db, engine, stream::Queue, tasks::Broker};

pub struct Submission<'a> {
    pub workflow: &'a Value,
    pub start: &'a str,
    pub input: &'a Value,
    pub mode: &'a str,
    pub retry_of: Option<i64>,
    pub key: Option<&'a str>,
}
impl Submission<'_> {
    pub async fn enqueue(&self, db: &impl GenericClient) -> Result<i64> {
        let flow = self.workflow["id"]
            .as_str()
            .ok_or_else(|| anyhow!("workflow snapshot has no id"))?;
        // Delivery occurs at commit. The payload is empty and never contains workflow data.
        let row=db.query_opt("INSERT INTO rf_executions(workflow_id,snapshot,start_node,input,mode,retry_of,idem_key)
            VALUES($1,$2,$3,$4,$5,$6,$7)
            ON CONFLICT(workflow_id,mode,idem_key) DO NOTHING
            RETURNING id, pg_notify('rustflow_outbox','')",
            &[&flow,&self.workflow,&self.start,&self.input,&self.mode,&self.retry_of,&self.key]).await?;
        if let Some(r) = row {
            return Ok(r.get(0));
        }
        let row = db
            .query_one(
                "SELECT id, start_node=$4 AND input=$5 AS same FROM rf_executions
            WHERE workflow_id=$1 AND mode=$2 AND idem_key=$3",
                &[&flow, &self.mode, &self.key, &self.start, &self.input],
            )
            .await?;
        if !row.get::<_, bool>("same") {
            return Err(IdempotencyConflict.into());
        }
        Ok(row.get(0))
    }
}

#[derive(Debug)]
pub struct IdempotencyConflict;
impl std::fmt::Display for IdempotencyConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Idempotency-Key was already used for different input")
    }
}
impl std::error::Error for IdempotencyConflict {}

struct Job {
    id: i64,
    attempt: i32,
    workflow: Value,
    start: String,
    items: Value,
}

async fn claim(
    db: &Db,
    worker: &str,
    lease: i32,
    delivery: Option<(i64, i32)>,
) -> Result<Option<Job>> {
    let (id, generation) = delivery.unzip();
    let c = db.pool.get().await?;
    let row = c
        .query_opt(
            "UPDATE rf_executions SET status='running', attempts=attempts+1, worker=$1,
         started_at=clock_timestamp(), lease_until=clock_timestamp()+make_interval(secs=>$2::int)
         WHERE id=COALESCE($3::bigint,(SELECT id FROM rf_executions WHERE status='new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED))
         AND ($4::int IS NULL OR attempts=$4) AND status='new'
         RETURNING id,attempts,snapshot,start_node,input",
            &[&worker, &lease, &id, &generation],
        )
        .await?;
    Ok(row.map(|r| Job {
        id: r.get(0),
        attempt: r.get(1),
        workflow: r.get(2),
        start: r.get(3),
        items: r.get(4),
    }))
}

/// Check for abandoned jobs independently of the number of free slots.
async fn maintenance(db: &Db, id: &str, concurrency: i32, broker: &Broker) -> Result<()> {
    let c = db.pool.get().await?;
    c.execute(
        "INSERT INTO rf_workers(id,concurrency,runners) VALUES($1,$2,$3) ON CONFLICT(id)
               DO UPDATE SET concurrency=$2,runners=$3,last_seen=now()",
        &[&id, &concurrency, &broker.status()],
    )
    .await?;
    let recovered=c.execute("UPDATE rf_executions SET
        status=CASE WHEN attempts>=3 THEN 'crashed' ELSE 'new' END,
        stopped_at=CASE WHEN attempts>=3 THEN now() END,
        started_at=CASE WHEN attempts>=3 THEN started_at END,
        result=CASE WHEN attempts>=3 THEN '{\"error\":{\"message\":\"worker lease expired 3 times\"},\"runData\":{}}'::jsonb END,
        lease_until=NULL, worker=NULL,published_at=NULL,stream_id=NULL
        WHERE id IN (SELECT id FROM rf_executions WHERE status='running' AND lease_until < now()
            LIMIT 100 FOR UPDATE SKIP LOCKED)",&[]).await?;
    if recovered > 0 {
        warn!(recovered, "processed expired worker leases");
    }
    c.execute(
        "DELETE FROM rf_workers WHERE last_seen < now() - interval '1 day'",
        &[],
    )
    .await?;
    Ok(())
}

// Resolve only credentials referenced by this version. An explicit id never
// falls back to a similarly named credential after deletion.
async fn credentials(db: &Db, workflow: &Value) -> Result<engine::Credentials> {
    let mut creds = HashMap::new();
    let c = db.pool.get().await?;
    for node in workflow["nodes"].as_array().unwrap() {
        let Some(kind) = engine::credential_type(node) else {
            continue;
        };
        if node["disabled"] == true {
            continue;
        }
        let (key, is_id) = engine::credential_ref(node).map_err(anyhow::Error::msg)?;
        let slot = (kind, key.to_string(), is_id);
        if creds.contains_key(&slot) {
            continue;
        }
        let sql = if is_id {
            "SELECT id,secret FROM rf_credentials WHERE id=$1 AND kind=$2"
        } else {
            "SELECT id,secret FROM rf_credentials WHERE name=$1 AND kind=$2"
        };
        if let Some(row) = c.query_opt(sql, &[&key, &kind]).await? {
            creds.insert(slot, db.open(row.get(0), row.get(1))?);
        }
    }
    Ok(creds)
}

fn failure(message: &str) -> Value {
    json!({"error":{"message":message},"runData":{}})
}

/// Resolution of `Execute Sub-workflow` targets, on the worker's own connection:
/// the child is read from its latest saved version and its credentials go
/// through the same decrypt path as the parent's.
struct DbWorkflows<'a>(&'a Db);

impl engine::Workflows for DbWorkflows<'_> {
    fn resolve<'a>(
        &'a self,
        id: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<(Value, engine::Credentials), String>> {
        Box::pin(async move {
            let c = self.0.pool.get().await.map_err(|e| e.to_string())?;
            let row = c
                .query_opt(
                    "SELECT v.doc FROM rf_workflows w JOIN rf_versions v ON v.id=w.version_id
                     WHERE w.id=$1 AND NOT w.archived",
                    &[&id],
                )
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("sub-workflow {id} not found or archived"))?;
            let doc: Value = row.get(0);
            drop(c);
            let creds = credentials(self.0, &doc).await.map_err(|e| e.to_string())?;
            Ok((doc, creds))
        })
    }
}

async fn run(db: &Db, job: &Job, broker: &Broker) -> Value {
    let creds = match credentials(db, &job.workflow).await {
        Ok(creds) => creds,
        Err(e) => {
            warn!(id=job.id,error=%e,"credential lookup failed");
            return failure("Database credential missing or unavailable");
        }
    };
    engine::run_with(
        &job.workflow,
        &job.start,
        job.items.as_array().unwrap(),
        &creds,
        &job.id.to_string(),
        broker,
        &DbWorkflows(db),
    )
    .await
}

#[derive(Clone)]
pub struct Worker {
    pub db: Db,
    pub broker: Broker,
    pub queue: Option<Queue>,
    pub id: String,
    pub lease: i32,
    pub concurrency: u16,
}

impl Worker {
    async fn deliver(&self, queue: &Queue, delivery: redis::streams::StreamId) -> Result<()> {
        let message = &delivery.id;
        let (Some(id), Some(generation)) = (
            delivery.get::<i64>("executionId"),
            delivery.get::<i32>("generation"),
        ) else {
            warn!(message, "discarding malformed queue entry");
            return queue.ack(message, None).await;
        };
        let Some(job) = claim(&self.db, &self.id, self.lease, Some((id, generation))).await? else {
            // Already stopped, committed, or a duplicate outbox delivery.
            return queue.ack(message, None).await;
        };
        info!(worker=%self.id,id,attempt=job.attempt,message,"claimed execution");
        let committed = self.process(job, message).await?;
        queue.ack(message, committed.then_some(id)).await
    }

    async fn process(&self, job: Job, delivery: &str) -> Result<bool> {
        crate::metrics::execution_started();
        let started = std::time::Instant::now();
        let db = &self.db;
        let lease = self.lease;
        let id = job.id;
        let attempt = job.attempt;
        let limit = job.workflow["settings"]["executionTimeout"]
            .as_u64()
            .filter(|t| *t > 0)
            .unwrap_or(300)
            .min(3600);
        let future = timeout(Duration::from_secs(limit), run(db, &job, &self.broker));
        tokio::pin!(future);
        let mut beat = interval(Duration::from_secs(1));
        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        beat.tick().await;
        let result = loop {
            tokio::select! {
                value=&mut future=>break value.unwrap_or_else(|_|failure("workflow execution timeout")),
                _=beat.tick()=>{
                    let n=db.pool.get().await?.execute("UPDATE rf_executions SET
                    lease_until=now()+make_interval(secs=>$3::int)
                    WHERE id=$1 AND attempts=$2 AND status='running' AND lease_until>now()",
                        &[&id,&attempt,&lease]).await?;
                    if n==0 {warn!(id,attempt,"canceled or lease lost");return Ok(false);}
                    if let Some(queue)=&self.queue && let Err(e)=queue.touch(&self.id,delivery).await{
                        warn!(error=%e,id,"Redis unavailable while renewing, database lease retained");
                    }
                }
            }
        };
        let status = if result["error"].is_null() {
            "success"
        } else {
            "error"
        };
        let result = db
            .pool
            .get()
            .await?
            .query_one(
                "WITH finished AS (
            UPDATE rf_executions SET status=$3, result=$4, stopped_at=now(), lease_until=NULL
            WHERE id=$1 AND attempts=$2 AND status='running' AND lease_until>now()
            RETURNING retry_of
        ), linked AS (
            UPDATE rf_executions SET retry_success_id=$1 WHERE id IN
            (SELECT retry_of FROM finished WHERE $3='success')
        ) SELECT EXISTS(SELECT 1 FROM finished)",
                &[&id, &attempt, &status, &result],
            )
            .await?;
        let committed: bool = result.get(0);
        if committed {
            crate::metrics::execution_finished(status, started.elapsed());
        }
        info!(id, attempt, status, committed, "job finished");
        Ok(committed)
    }

    pub async fn serve(self, stop: CancellationToken) -> Result<()> {
        let slots = self.concurrency as usize;
        let online = || maintenance(&self.db, &self.id, self.concurrency.into(), &self.broker);
        online().await?;
        info!(worker=%self.id,concurrency=slots,"worker ready");
        let mut jobs = JoinSet::new();
        let mut heartbeat = interval(Duration::from_secs(2));
        let mut delay = Duration::ZERO;
        let mut reclaim = true;
        let mut cursor = "0-0".to_string();
        loop {
            tokio::select! {
                _=stop.cancelled()=>break,
                _=heartbeat.tick()=>{
                    if let Err(e)=online().await{error!(error=%e,"worker heartbeat failed");}
                    reclaim=true;
                }
                Some(result)=jobs.join_next()=>{report(result);delay=Duration::ZERO;}
                _=sleep(delay),if jobs.len()<slots=>{
                    let Some(queue)=self.queue.clone() else {
                        match claim(&self.db,&self.id,self.lease,None).await{
                            Ok(Some(job))=>{let worker=self.clone(); jobs.spawn(async move{worker.process(job,"").await.map(|_|())});delay=Duration::ZERO;}
                            Ok(None)=>delay=Duration::from_millis(75),
                            Err(e)=>{error!(error=%e,"local claim failed");delay=Duration::from_secs(1);}
                        }
                        continue;
                    };
                    let delivery=if reclaim{
                        reclaim=false;
                        queue.reclaim(&self.id,&mut cursor).await
                    }else{
                        // Bounded blocking read: the slot is filled by Redis push
                        // instead of waking up every 75 ms to find nothing.
                        queue.read_block(&self.id,250).await
                    };
                    match delivery{
                        Ok(Some(msg))=>{
                            let worker=self.clone();
                            jobs.spawn(async move{worker.deliver(&queue,msg).await});
                            delay=Duration::ZERO;
                        }
                        // Already waited inside BLOCK; a real sleep here would
                        // add its own latency to the next execution.
                        Ok(None)=>delay=Duration::ZERO,
                        Err(e)=>{error!(error=%e,"Redis delivery unavailable");delay=Duration::from_secs(1);}
                    }
                }
            }
        }
        while let Some(result) = jobs.join_next().await {
            report(result);
        }
        self.db
            .pool
            .get()
            .await?
            .execute("DELETE FROM rf_workers WHERE id=$1", &[&self.id])
            .await?;
        Ok(())
    }
}

fn report(result: Result<Result<()>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => (),
        Ok(Err(e)) => error!(error=%e,"worker task failed, waiting for lease recovery"),
        Err(e) => error!(error=%e,"worker task panicked"),
    }
}
