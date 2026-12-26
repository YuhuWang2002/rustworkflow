//! Redis carries execution IDs only. PostgreSQL is the source of truth for
//! snapshots, attempt fencing, results, and the transactional dispatch outbox.
use crate::db::Db;
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use redis::{
    Client, IntoConnectionInfo,
    aio::{ConnectionManager, ConnectionManagerConfig},
    streams::{StreamAutoClaimReply, StreamId, StreamPendingReply, StreamReadReply},
};
use serde_json::{Value, json};
use std::env;
use tokio::{
    sync::broadcast,
    time::{Duration, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};

const GROUP: &str = "workers";
const BATCH: i64 = 128;
#[derive(Clone)]
pub struct Queue {
    client: Client,
    conn: ConnectionManager,
    /// Never share this with `conn`: XREADGROUP BLOCK monopolises the socket
    /// until it returns, which would stall every ack and lease renewal.
    blocking: ConnectionManager,
    stream: String,
    events: String,
    pub metrics_prefix: String,
    pub completed: broadcast::Sender<i64>,
}

impl Queue {
    pub async fn connect(db: &Db) -> Result<Self> {
        let client = if let Ok(uri) = env::var("REDIS_URL") {
            Client::open(uri).context("invalid REDIS_URL")?
        } else {
            let host = env::var("QUEUE_BULL_REDIS_HOST").unwrap_or_else(|_| "127.0.0.1".into());
            let port = env::var("QUEUE_BULL_REDIS_PORT")
                .unwrap_or_else(|_| "6379".into())
                .parse::<u16>()?;
            let mut info = (host, port).into_connection_info()?;
            info.redis.username = env::var("QUEUE_BULL_REDIS_USERNAME")
                .ok()
                .filter(|v| !v.is_empty());
            info.redis.password = env::var("QUEUE_BULL_REDIS_PASSWORD")
                .ok()
                .filter(|v| !v.is_empty());
            info.redis.db = env::var("QUEUE_BULL_REDIS_DB")
                .unwrap_or_else(|_| "0".into())
                .parse()?;
            Client::open(info)?
        };
        let config = ConnectionManagerConfig::new()
            .set_number_of_retries(2)
            .set_connection_timeout(Duration::from_secs(2))
            .set_response_timeout(Duration::from_secs(2));
        let conn = ConnectionManager::new_with_config(client.clone(), config)
            .await
            .context("Redis connection failed")?;
        let blocking = ConnectionManager::new_with_config(
            client.clone(),
            ConnectionManagerConfig::new().set_number_of_retries(2),
        )
        .await
        .context("Redis blocking connection failed")?;
        let namespace: String = db
            .pool
            .get()
            .await?
            .query_one("SELECT queue_id::text FROM rf_settings", &[])
            .await?
            .get(0);
        let prefix = env::var("QUEUE_BULL_PREFIX").unwrap_or_else(|_| "rustflow".into());
        ensure!(
            !prefix.is_empty() && prefix.len() <= 100,
            "invalid QUEUE_BULL_PREFIX"
        );
        let metrics_prefix = format!("{prefix}:{namespace}:metrics");
        let stream = format!("{prefix}:{namespace}:executions");
        let queue = Self {
            client,
            conn,
            blocking,
            events: format!("{stream}:completed"),
            stream,
            metrics_prefix,
            completed: broadcast::channel(2048).0,
        };
        queue.ensure_group().await?;
        Ok(queue)
    }

    async fn ensure_group(&self) -> Result<()> {
        let r = redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(&self.stream)
            .arg(GROUP)
            .arg("0")
            .arg("MKSTREAM")
            .query_async::<()>(&mut self.conn.clone())
            .await;
        match r {
            Err(e) if e.code() == Some("BUSYGROUP") => Ok(()),
            other => Ok(other?),
        }
    }

    pub fn metrics_conn(&self) -> ConnectionManager {
        self.conn.clone()
    }

    pub async fn stats(&self) -> Result<Value> {
        timeout(Duration::from_secs(1), self.inspect()).await?
    }
    async fn inspect(&self) -> Result<Value> {
        let (len, pending): (i64, StreamPendingReply) = redis::pipe()
            .cmd("XLEN")
            .arg(&self.stream)
            .cmd("XPENDING")
            .arg(&self.stream)
            .arg(GROUP)
            .query_async(&mut self.conn.clone())
            .await?;
        Ok(
            json!({"online":true,"backend":"redis-streams","stream":self.stream,"group":GROUP,"length":len,"pending":pending.count()}),
        )
    }

    /// Redis pushes to a waiting consumer, so a free slot is filled the moment
    /// the relay XADDs. Polling every 75 ms used to add that wait to every run.
    pub async fn read_block(&self, worker: &str, block_ms: usize) -> Result<Option<StreamId>> {
        let reply = redis::cmd("XREADGROUP")
            .arg("GROUP")
            .arg(GROUP)
            .arg(worker)
            .arg("COUNT")
            .arg(1)
            .arg("BLOCK")
            .arg(block_ms)
            .arg("STREAMS")
            .arg(&self.stream)
            .arg(">")
            .query_async::<Option<StreamReadReply>>(&mut self.blocking.clone())
            .await?;
        Ok(reply
            .and_then(|r| r.keys.into_iter().next())
            .and_then(|k| k.ids.into_iter().next()))
    }

    /// Reclaim a delivery lost between XREADGROUP and the database claim,
    /// or after the terminal result committed but before XACK.
    pub async fn reclaim(&self, worker: &str, cursor: &mut String) -> Result<Option<StreamId>> {
        let r = redis::cmd("XAUTOCLAIM")
            .arg(&self.stream)
            .arg(GROUP)
            .arg(worker)
            .arg(10000)
            .arg(cursor.as_str())
            .arg("COUNT")
            .arg(1)
            .query_async::<StreamAutoClaimReply>(&mut self.conn.clone())
            .await?;
        *cursor = r.next_stream_id;
        Ok(r.claimed.into_iter().next())
    }

    pub async fn touch(&self, worker: &str, delivery: &str) -> Result<()> {
        timeout(
            Duration::from_millis(400),
            self.keep_pending(worker, delivery),
        )
        .await?
    }
    async fn keep_pending(&self, worker: &str, delivery: &str) -> Result<()> {
        redis::cmd("XCLAIM")
            .arg(&self.stream)
            .arg(GROUP)
            .arg(worker)
            .arg(0)
            .arg(delivery)
            .arg("JUSTID")
            .query_async::<()>(&mut self.conn.clone())
            .await?;
        Ok(())
    }

    pub async fn ack(&self, delivery: &str, finished: Option<i64>) -> Result<()> {
        let mut pipe = redis::pipe();
        pipe.atomic()
            .cmd("XACK")
            .arg(&self.stream)
            .arg(GROUP)
            .arg(delivery)
            .ignore()
            .cmd("XDEL")
            .arg(&self.stream)
            .arg(delivery)
            .ignore();
        if let Some(id) = finished {
            pipe.cmd("PUBLISH").arg(&self.events).arg(id).ignore();
        }
        pipe.query_async::<()>(&mut self.conn.clone()).await?;
        Ok(())
    }

    /// The execution insert itself is the outbox entry. A crash across the
    /// Redis/PG commit boundary may duplicate delivery, never SQL ownership.
    /// Revalidate outstanding message IDs to recover after Redis data loss.
    async fn dispatch(&self, db: &Db) -> Result<bool> {
        let mut c = db.pool.get().await?;
        let tx = c.transaction().await?;
        // Serialize only publishers. Never hold a job row lock over Redis I/O:
        // an offline broker must not block a stop, delete, or a worker claim.
        if !tx
            .query_one("SELECT pg_try_advisory_xact_lock(710483921)", &[])
            .await?
            .get::<_, bool>(0)
        {
            return Ok(false);
        }
        let rows=tx.query("SELECT id,attempts,stream_id FROM rf_executions
            WHERE status='new' AND (published_at IS NULL OR published_at<now()-interval '10 seconds')
            ORDER BY published_at NULLS FIRST,id LIMIT $1",&[&BATCH]).await?;
        if rows.is_empty() {
            return Ok(false);
        }
        let mut pipe = redis::pipe();
        let mut ids = Vec::with_capacity(rows.len());
        let mut generations = Vec::with_capacity(rows.len());
        for r in &rows {
            let id: i64 = r.get(0);
            ids.push(id);
            generations.push(r.get::<_, i32>(1));
            pipe.cmd("EVAL").arg("
                if ARGV[1] ~= '' then
                    local msg=redis.call('XRANGE',KEYS[1],ARGV[1],ARGV[1])
                    if #msg > 0 and msg[1][2][2] == ARGV[2] and msg[1][2][4] == ARGV[3] then return ARGV[1] end
                end
                return redis.call('XADD',KEYS[1],'*','executionId',ARGV[2],'generation',ARGV[3])")
                .arg(1).arg(&self.stream).arg(r.get::<_,Option<&str>>(2).unwrap_or("")).arg(id).arg(r.get::<_,i32>(1));
        }
        let stream_ids: Vec<String> = timeout(
            Duration::from_secs(2),
            pipe.query_async(&mut self.conn.clone()),
        )
        .await??;
        tx.execute(
            // A concurrent bulk stop may hold the same rows. Never wait for its
            // locks. An unmarked delivery is safe to repeat (generation fence).
            "WITH writable AS MATERIALIZED (
                SELECT e.id,q.msg FROM rf_executions e
                JOIN unnest($1::bigint[],$2::text[],$3::int[]) AS q(id,msg,generation)
                  ON e.id=q.id AND e.attempts=q.generation
                WHERE e.status='new' ORDER BY e.id FOR UPDATE OF e SKIP LOCKED
             )
             UPDATE rf_executions e SET stream_id=w.msg,published_at=clock_timestamp()
             FROM writable w WHERE e.id=w.id",
            &[&ids, &stream_ids, &generations],
        )
        .await?;
        tx.commit().await?;
        Ok(rows.len() == BATCH as usize)
    }

    pub async fn relay(self, db: Db, stop: CancellationToken) {
        let mut check = tokio::time::interval(Duration::from_secs(3));
        let wake = tokio::sync::Notify::new();
        let listen = async {
            loop {
                if let Err(error) = Db::watch_outbox(&wake).await {
                    warn!(%error,"outbox listener disconnected; periodic relay still active");
                }
                sleep(Duration::from_secs(2)).await;
            }
        };
        tokio::pin!(listen);
        // Notifications only reduce latency. The outbox is also scanned after
        // missed signals, older writers, lease recovery or listener disconnects.
        let mut probe = tokio::time::interval(Duration::from_millis(500));
        probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !stop.is_cancelled() {
            tokio::select! {
                _=stop.cancelled()=>break,
                _=check.tick()=>if let Err(e)=self.ensure_group().await {warn!(error=%e,"Redis group unavailable");},
                _=&mut listen=>break,
                _=wake.notified()=>{},
                _=probe.tick()=>{}
            }
            loop {
                match self.dispatch(&db).await {
                    Ok(true) if !stop.is_cancelled() => continue,
                    Ok(_) => break,
                    Err(e) => {
                        error!(error=%e,"dispatch paused; executions remain durable");
                        sleep(Duration::from_millis(200)).await;
                        break;
                    }
                }
            }
        }
    }

    async fn subscribe(&self) -> Result<()> {
        let mut pubsub = self.client.get_async_pubsub().await?;
        pubsub.subscribe(&self.events).await?;
        let mut messages = pubsub.on_message();
        while let Some(message) = messages.next().await {
            if let Ok(id) = message.get_payload::<i64>() {
                let _ = self.completed.send(id);
            }
        }
        Ok(())
    }

    pub async fn listen(self, stop: CancellationToken) {
        loop {
            tokio::select! {
                _=stop.cancelled()=>break,
                _=self.subscribe()=>sleep(Duration::from_secs(1)).await,
            }
        }
    }
}
