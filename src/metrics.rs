//! Prometheus exposition.
//!
//! Two sources, deliberately split by durability:
//!
//! * execution state, queue pressure, worker presence — read from PostgreSQL
//!   and Redis at scrape time, so they survive restarts and are identical from
//!   every master;
//! * latency and per-node counters — accumulated by the process that runs the
//!   node, which is *not* the process that serves `/metrics`. A worker has no
//!   HTTP port, so in-process atomics would report zero from a master scrape.
//!   Workers therefore HINCRBY into `<prefix>:metrics:*` hashes and the master
//!   reads them back, which also aggregates 2..N workers for free.
//!
//! In `EXECUTIONS_MODE=regular` there is no Redis and the worker is embedded in
//! the master, so the atomics below are the correct (and only) source.
use crate::{db::Db, stream::Queue};
use redis::aio::ConnectionManager;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        LazyLock, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tracing::warn;

const BUCKETS: [f64; 11] = [0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 30.0, 60.0];

const BUCKET_FIELDS: [&str; 11] = [
    "b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9", "b10",
];

/// (connection, `<prefix>:metrics`) for this process' worker role.
static SINK: OnceLock<(ConnectionManager, String)> = OnceLock::new();

pub fn attach(conn: ConnectionManager, prefix: String) {
    let _ = SINK.set((conn, prefix));
}

fn bucket_field(elapsed: Duration) -> &'static str {
    let seconds = elapsed.as_secs_f64();
    let slot = BUCKETS
        .iter()
        .position(|edge| seconds <= *edge)
        .unwrap_or(BUCKETS.len() - 1);
    if seconds > 60.0 {
        "overflow"
    } else {
        BUCKET_FIELDS[slot]
    }
}

/// Fire-and-forget: a metrics write must never fail an execution, and the
/// caller is a hot path that cannot await a Redis round trip.
fn report(hash: &'static str, fields: Vec<(String, i64)>) {
    let Some((conn, prefix)) = SINK.get() else {
        return;
    };
    let mut conn = conn.clone();
    let mut pipe = redis::pipe();
    let key = format!("{prefix}:{hash}");
    for (field, by) in fields {
        pipe.hincr(&key, field, by).ignore();
    }
    pipe.expire(&key, 604_800).ignore();
    tokio::spawn(async move {
        if let Err(e) = pipe.query_async::<()>(&mut conn).await {
            warn!(error = %e, "metrics: flush failed");
        }
    });
}

// ---------------------------------------------------------------------------
// Process-local mirror. Authoritative in regular mode, ignored otherwise.
// ---------------------------------------------------------------------------
struct Histogram {
    buckets: [AtomicU64; BUCKETS.len()],
    sum_ms: AtomicU64,
    count: AtomicU64,
}

impl Histogram {
    const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; BUCKETS.len()],
            sum_ms: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }
    fn observe(&self, elapsed: Duration) {
        let seconds = elapsed.as_secs_f64();
        let slot = BUCKETS
            .iter()
            .position(|edge| seconds <= *edge)
            .unwrap_or(BUCKETS.len() - 1);
        if seconds <= 60.0 {
            self.buckets[slot].fetch_add(1, Ordering::Relaxed);
        }
        self.sum_ms
            .fetch_add(elapsed.as_millis() as u64, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }
    fn render(&self, name: &str, out: &mut String) {
        out.push_str(&format!("# TYPE {name} histogram\n"));
        let mut cumulative = 0;
        for (edge, bucket) in BUCKETS.iter().zip(self.buckets.iter()) {
            cumulative += bucket.load(Ordering::Relaxed);
            out.push_str(&format!("{name}_bucket{{le=\"{edge}\"}} {cumulative}\n"));
        }
        let count = self.count.load(Ordering::Relaxed);
        out.push_str(&format!("{name}_bucket{{le=\"+Inf\"}} {count}\n"));
        out.push_str(&format!(
            "{name}_sum {}\n{name}_count {count}\n",
            self.sum_ms.load(Ordering::Relaxed) as f64 / 1000.0
        ));
    }
}

static EXECUTIONS_STARTED: AtomicU64 = AtomicU64::new(0);
static EXECUTIONS_FINISHED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static EXECUTION_LATENCY: Histogram = Histogram::new();
static NODE_LATENCY: Histogram = Histogram::new();
static NODE_ERRORS: AtomicU64 = AtomicU64::new(0);
static NODE_BY_KIND: LazyLock<Mutex<BTreeMap<&'static str, (u64, u64)>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

pub fn execution_started() {
    EXECUTIONS_STARTED.fetch_add(1, Ordering::Relaxed);
    report("executions", vec![("started".into(), 1)]);
}

pub fn execution_finished(status: &str, elapsed: Duration) {
    let slot = match status {
        "success" => 0,
        "error" => 1,
        _ => 2,
    };
    EXECUTIONS_FINISHED[slot].fetch_add(1, Ordering::Relaxed);
    EXECUTION_LATENCY.observe(elapsed);
    report("executions", vec![(format!("finished:{status}"), 1)]);
    report(
        "exec",
        vec![
            (bucket_field(elapsed).into(), 1),
            ("n".into(), 1),
            ("sum_ms".into(), elapsed.as_millis() as i64),
        ],
    );
}

pub fn node(kind: &'static str, elapsed: Duration, ok: bool) {
    NODE_LATENCY.observe(elapsed);
    if !ok {
        NODE_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    if let Ok(mut map) = NODE_BY_KIND.lock() {
        let entry = map.entry(kind).or_insert((0, 0));
        entry.0 += 1;
        if !ok {
            entry.1 += 1;
        }
    }
    let mut counts = vec![(format!("{kind}:runs"), 1)];
    if !ok {
        counts.push((format!("{kind}:failures"), 1));
        counts.push(("*:errors".into(), 1));
    }
    report("kinds", counts);
    report(
        "node",
        vec![
            (bucket_field(elapsed).into(), 1),
            ("n".into(), 1),
            ("sum_ms".into(), elapsed.as_millis() as i64),
        ],
    );
}

/// Histogram rendered from a Redis hash of non-cumulative bucket counts.
fn render_hash(name: &str, counts: &BTreeMap<String, i64>, out: &mut String) {
    let get = |field: &str| counts.get(field).copied().unwrap_or(0);
    out.push_str(&format!("# TYPE {name} histogram\n"));
    let mut cumulative = 0;
    for (slot, edge) in BUCKETS.iter().enumerate() {
        cumulative += get(BUCKET_FIELDS[slot]);
        out.push_str(&format!("{name}_bucket{{le=\"{edge}\"}} {cumulative}\n"));
    }
    let total = get("n");
    out.push_str(&format!("{name}_bucket{{le=\"+Inf\"}} {total}\n"));
    out.push_str(&format!(
        "{name}_sum {}\n{name}_count {total}\n",
        get("sum_ms") as f64 / 1000.0
    ));
}

async fn hash(conn: &mut ConnectionManager, key: &str) -> Option<BTreeMap<String, i64>> {
    redis::cmd("HGETALL").arg(key).query_async(conn).await.ok()
}

/// One scrape = three SQL aggregates + four Redis hashes.
pub async fn render(db: &Db, queue: &Option<Queue>) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("# HELP rf_executions_total retained executions by current status\n");
    out.push_str("# TYPE rf_executions_total gauge\n");
    match db.pool.get().await {
        Ok(c) => {
            match c
                .query(
                    "SELECT status,count(*) FROM rf_executions GROUP BY status",
                    &[],
                )
                .await
            {
                Ok(rows) => {
                    for row in rows {
                        let status: &str = row.get(0);
                        let count: i64 = row.get(1);
                        out.push_str(&format!(
                            "rf_executions_total{{status=\"{status}\"}} {count}\n"
                        ));
                    }
                }
                Err(e) => warn!(error=%e,"metrics: execution counters unavailable"),
            }
            if let Ok(row) = c
                .query_one(
                    "SELECT count(*) FILTER (WHERE status='new'),
                            count(*) FILTER (WHERE status='running'),
                            count(*) FILTER (WHERE status='new' AND published_at IS NULL)
                     FROM rf_executions",
                    &[],
                )
                .await
            {
                out.push_str(&format!(
                    "rf_executions_inflight{{state=\"queued\"}} {}\n\
                     rf_executions_inflight{{state=\"running\"}} {}\n\
                     rf_outbox_unpublished {}\n",
                    row.get::<_, i64>(0),
                    row.get::<_, i64>(1),
                    row.get::<_, i64>(2)
                ));
            }
            if let Ok(row) = c
                .query_one(
                    "SELECT count(*), COALESCE(sum(concurrency),0) FROM rf_workers
                     WHERE last_seen > now() - interval '10 seconds'",
                    &[],
                )
                .await
            {
                out.push_str(&format!(
                    "rf_workers_online {}\nrf_worker_slots {}\n",
                    row.get::<_, i64>(0),
                    row.get::<_, i64>(1)
                ));
            }
        }
        Err(e) => warn!(error=%e,"metrics: database unavailable"),
    }

    let mut shared = None;
    if let Some(queue) = queue {
        let mut conn = queue.metrics_conn();
        let prefix = &queue.metrics_prefix;
        let executions = hash(&mut conn, &format!("{prefix}:executions")).await;
        let exec = hash(&mut conn, &format!("{prefix}:exec")).await;
        let node = hash(&mut conn, &format!("{prefix}:node")).await;
        let kinds = hash(&mut conn, &format!("{prefix}:kinds")).await;
        if let (Some(executions), Some(exec), Some(node), Some(kinds)) =
            (executions, exec, node, kinds)
        {
            shared = Some((executions, exec, node, kinds));
        }
    }

    match shared {
        Some((executions, exec, node, kinds)) => {
            let get =
                |map: &BTreeMap<String, i64>, field: &str| map.get(field).copied().unwrap_or(0);
            out.push_str("# TYPE rf_executions_started_total counter\n");
            out.push_str(&format!(
                "rf_executions_started_total {}\n",
                get(&executions, "started")
            ));
            out.push_str("# TYPE rf_executions_finished_total counter\n");
            for status in ["success", "error", "other"] {
                out.push_str(&format!(
                    "rf_executions_finished_total{{status=\"{status}\"}} {}\n",
                    get(&executions, &format!("finished:{status}"))
                ));
            }
            render_hash("rf_execution_duration_seconds", &exec, &mut out);
            render_hash("rf_node_duration_seconds", &node, &mut out);
            out.push_str("# TYPE rf_node_errors_total counter\n");
            out.push_str(&format!(
                "rf_node_errors_total {}\n",
                get(&kinds, "*:errors")
            ));
            for (field, count) in &kinds {
                let Some((kind, metric)) = field.rsplit_once(':') else {
                    continue;
                };
                if kind == "*" {
                    continue;
                }
                let name = match metric {
                    "runs" => "rf_node_runs_total",
                    "failures" => "rf_node_failures_total",
                    _ => continue,
                };
                out.push_str(&format!("{name}{{kind=\"{kind}\"}} {count}\n"));
            }
        }
        None => {
            // No Redis counters (regular mode, or Redis briefly unreachable):
            // fall back to this process' own view rather than reporting zeros.
            out.push_str("# TYPE rf_executions_started_total counter\n");
            out.push_str(&format!(
                "rf_executions_started_total {}\n",
                EXECUTIONS_STARTED.load(Ordering::Relaxed)
            ));
            out.push_str("# TYPE rf_executions_finished_total counter\n");
            for (slot, status) in ["success", "error", "other"].iter().enumerate() {
                out.push_str(&format!(
                    "rf_executions_finished_total{{status=\"{status}\"}} {}\n",
                    EXECUTIONS_FINISHED[slot].load(Ordering::Relaxed)
                ));
            }
            EXECUTION_LATENCY.render("rf_execution_duration_seconds", &mut out);
            NODE_LATENCY.render("rf_node_duration_seconds", &mut out);
            out.push_str("# TYPE rf_node_errors_total counter\n");
            out.push_str(&format!(
                "rf_node_errors_total {}\n",
                NODE_ERRORS.load(Ordering::Relaxed)
            ));
            if let Ok(map) = NODE_BY_KIND.lock() {
                for (kind, (runs, errors)) in map.iter() {
                    out.push_str(&format!(
                        "rf_node_runs_total{{kind=\"{kind}\"}} {runs}\n\
                         rf_node_failures_total{{kind=\"{kind}\"}} {errors}\n"
                    ));
                }
            }
        }
    }

    if let Some(queue) = queue {
        match queue.stats().await {
            Ok(Value::Object(stats)) => {
                let get = |key: &str| stats.get(key).and_then(Value::as_i64).unwrap_or(-1);
                out.push_str(&format!(
                    "rf_queue_stream_length {}\nrf_queue_pending {}\nrf_queue_online {}\n",
                    get("length"),
                    get("pending"),
                    1
                ));
            }
            Ok(_) => out.push_str("rf_queue_online 0\n"),
            Err(e) => {
                warn!(error=%e,"metrics: queue stats unavailable");
                out.push_str("rf_queue_online 0\n");
            }
        }
    } else {
        out.push_str("rf_queue_online 0\n");
    }
    out
}

#[test]
fn long_observations_belong_only_in_infinity_bucket() {
    let elapsed = Duration::from_secs(61);
    assert_eq!(bucket_field(elapsed), "overflow");
    let histogram = Histogram::new();
    histogram.observe(elapsed);
    let mut text = String::new();
    histogram.render("test", &mut text);
    assert!(text.contains(r#"test_bucket{le="60"} 0"#));
    assert!(text.contains(r#"test_bucket{le="+Inf"} 1"#));
}
