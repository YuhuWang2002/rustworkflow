mod api;
mod db;
mod engine;
mod metrics;
mod mysql;
mod queue;
mod sqlnode;
mod stream;
mod tasks;
mod triggers;

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use std::{net::SocketAddr, time::Duration};
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    version,
    about = "Distributed SQL workflows with Redis Streams and external task runners."
)]
struct Cli {
    #[command(subcommand)]
    role: Role,
}

#[derive(Subcommand)]
enum Role {
    /// Serve the workflow editor, public API, webhooks and scheduler
    #[command(alias = "main")]
    Master {
        #[arg(long, env="EXECUTIONS_MODE",default_value="queue",value_parser=["regular","queue"])]
        mode: String,
        #[arg(long,env="RUSTFLOW_CONCURRENCY",default_value_t=4,value_parser=clap::value_parser!(u16).range(1..=128))]
        concurrency: u16,
        #[command(flatten)]
        auth: RunnerConfig,
        #[arg(long, env = "RUSTFLOW_BIND", default_value = "127.0.0.1:17868")]
        bind: SocketAddr,
        #[arg(env = "N8N_API_KEY", hide_env_values = true, long, hide = true)]
        api_key: String,
        #[arg(long,env="RUSTFLOW_WEBHOOK_TIMEOUT", default_value_t=30,value_parser=clap::value_parser!(u64).range(1..=600))]
        webhook_timeout: u64,
    },
    /// Claim and execute jobs from the shared queue
    Worker {
        #[arg(long,env="RUSTFLOW_CONCURRENCY",default_value_t=4,value_parser=clap::value_parser!(u16).range(1..=128))]
        concurrency: u16,
        #[arg(long,env="RUSTFLOW_LEASE_SECONDS",default_value_t=30,value_parser=clap::value_parser!(u32).range(6..=3600))]
        lease_seconds: u32,
        #[arg(long, env = "RUSTFLOW_WORKER_ID")]
        id: Option<String>,
        #[arg(
            long,
            env = "N8N_RUNNERS_BROKER_LISTEN_ADDRESS",
            default_value = "127.0.0.1"
        )]
        broker_host: std::net::IpAddr,
        #[arg(long, env = "N8N_RUNNERS_BROKER_PORT", default_value_t = 17869)]
        broker_port: u16,
        #[command(flatten)]
        auth: RunnerConfig,
    },
    /// Run node tasks on a worker's authenticated WebSocket (no metadata or Redis access)
    #[command(alias = "runner")]
    TaskRunner {
        #[arg(
            long,
            env = "N8N_RUNNERS_TASK_BROKER_URI",
            default_value = "http://127.0.0.1:17869"
        )]
        broker_uri: String,
        #[arg(long,env="N8N_RUNNERS_MAX_CONCURRENCY",default_value_t=4,value_parser=clap::value_parser!(u16).range(1..=128))]
        concurrency: u16,
        #[arg(long, env = "RUSTFLOW_RUNNER_ID")]
        id: Option<String>,
        #[command(flatten)]
        auth: RunnerConfig,
    },
    /// Initialize the cluster schema and verify the shared encryption key
    Migrate,
    /// Delete terminal executions older than the requested age
    Prune {
        #[arg(long,value_parser=clap::value_parser!(u32).range(1..=36500))]
        days: u32,
    },
}
#[derive(clap::Args)]
struct RunnerConfig {
    #[arg(
        env = "N8N_RUNNERS_AUTH_TOKEN",
        long,
        hide_env_values = true,
        hide = true
    )]
    token: Option<String>,
    #[arg(env="N8N_RUNNERS_TASK_TIMEOUT",long,default_value_t=120,value_parser=clap::value_parser!(u64).range(1..=3600))]
    task_timeout: u64,
}
impl RunnerConfig {
    async fn broker(
        self,
        addr: Option<SocketAddr>,
        stop: CancellationToken,
    ) -> Result<tasks::Broker> {
        if matches!(
            std::env::var("N8N_RUNNERS_ENABLED").as_deref(),
            Ok("false" | "0")
        ) || self.token.is_none()
        {
            info!("external scripts disabled, configure N8N_RUNNERS_AUTH_TOKEN to enable");
            return Ok(tasks::Broker::disabled());
        }
        let addr = match addr {
            Some(v) => v,
            None => SocketAddr::new(
                std::env::var("N8N_RUNNERS_BROKER_LISTEN_ADDRESS")
                    .unwrap_or_else(|_| "127.0.0.1".into())
                    .parse()?,
                std::env::var("N8N_RUNNERS_BROKER_PORT")
                    .unwrap_or_else(|_| "17869".into())
                    .parse()?,
            ),
        };
        tasks::Broker::start(addr, self.token.unwrap(), self.task_timeout, stop).await
    }
}
fn main() -> Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__script")) {
        return tasks::child();
    }
    start()
}

#[tokio::main]
async fn start() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "rustflow=info".into()),
        )
        .init();
    let cli = Cli::parse();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let stop = CancellationToken::new();
    tokio::spawn(shutdown(stop.clone()));
    if let Role::TaskRunner {
        broker_uri,
        auth,
        id,
        concurrency,
    } = cli.role
    {
        return tasks::serve(
            broker_uri,
            auth.token
                .ok_or_else(|| anyhow::anyhow!("set N8N_RUNNERS_AUTH_TOKEN"))?,
            id.unwrap_or_else(|| format!("runner-{}", db::new_id())),
            concurrency,
            auth.task_timeout,
            stop,
        )
        .await;
    }
    let db = db::Db::connect().await?;
    match cli.role {
        Role::TaskRunner { .. } => unreachable!(),
        Role::Master {
            mode,
            auth,
            concurrency,
            bind,
            api_key,
            webhook_timeout,
        } => {
            ensure!(
                api_key.len() >= 16 && api_key.bytes().all(|b| b.is_ascii_graphic()),
                "set N8N_API_KEY to at least 16 visible ASCII characters"
            );
            let listener = tokio::net::TcpListener::bind(bind).await?;
            let close = CancellationToken::new();
            let mut local = None;
            let queue = if mode == "regular" {
                let broker = auth.broker(None, close.clone()).await?;
                let worker = queue::Worker {
                    db: db.clone(),
                    queue: None,
                    broker,
                    id: format!("main-{}", db::new_id()),
                    lease: 30,
                    concurrency,
                };
                let worker_stop = stop.clone();
                let on_failure = stop.clone();
                local = Some(tokio::spawn(async move {
                    let result = worker.serve(worker_stop).await;
                    on_failure.cancel();
                    result
                }));
                None
            } else {
                let queue = stream::Queue::connect(&db).await?;
                tokio::spawn(queue.clone().relay(db.clone(), stop.clone()));
                tokio::spawn(queue.clone().listen(stop.clone()));
                Some(queue)
            };
            let app = api::router(
                db.clone(),
                queue,
                api_key,
                Duration::from_secs(webhook_timeout),
            )?;
            let timer = tokio::spawn(triggers::scheduler(db, stop.clone()));
            info!(mode, "master listening on http://{bind}");
            axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await?;
            timer.await?;
            if let Some(handle) = local {
                handle.await??;
            }
            close.cancel();
        }
        Role::Worker {
            concurrency,
            id,
            lease_seconds,
            broker_host,
            broker_port,
            auth,
        } => {
            let id = id.unwrap_or_else(|| format!("worker-{}", db::new_id()));
            ensure!(!id.is_empty() && id.len() <= 128, "invalid worker id");
            let queue = stream::Queue::connect(&db).await?;
            // Only the worker runs nodes, so only the worker reports them; the
            // master reads these hashes back at scrape time.
            metrics::attach(queue.metrics_conn(), queue.metrics_prefix.clone());
            let close = CancellationToken::new();
            let broker = auth
                .broker(
                    Some(SocketAddr::new(broker_host, broker_port)),
                    close.clone(),
                )
                .await?;
            queue::Worker {
                db,
                queue: Some(queue),
                broker,
                id,
                concurrency,
                lease: lease_seconds as i32,
            }
            .serve(stop)
            .await?;
            close.cancel();
        }
        Role::Migrate => info!("schema ready"),
        Role::Prune { days } => {
            let n = db
                .pool
                .get()
                .await?
                .execute(
                    "DELETE FROM rf_executions WHERE stopped_at < now()-make_interval(days=>$1)",
                    &[&(days as i32)],
                )
                .await?;
            info!(count = n, "pruned executions");
        }
    }
    Ok(())
}

async fn shutdown(stop: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! { _=sigterm.recv()=>(), _=tokio::signal::ctrl_c()=>() }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    info!("shutting down, draining active work");
    stop.cancel();
}
