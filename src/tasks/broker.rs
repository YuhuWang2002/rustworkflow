use super::*;
use anyhow::{Result, ensure};
use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response as HttpResponse},
    routing::get,
};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::{Instant, interval, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

struct Assignment {
    data: Vec<u8>,
    id: String,
    reply: oneshot::Sender<Output<Value>>,
}
struct Slot {
    hello: Hello,
    busy: bool,
    sender: mpsc::Sender<Assignment>,
}
#[derive(Default)]
struct Slots {
    next: AtomicU64,
    map: Mutex<BTreeMap<u64, Slot>>,
    ready: Notify,
}

#[derive(Clone)]
pub struct Broker {
    slots: Arc<Slots>,
    required: Arc<Vec<String>>,
    token: Arc<str>,
    timeout: Duration,
    #[cfg(test)]
    inline: bool,
}

impl Broker {
    pub async fn start(
        addr: SocketAddr,
        token: String,
        task_timeout: u64,
        stop: CancellationToken,
    ) -> Result<Self> {
        ensure!(
            token.len() >= 24 && token.bytes().all(|b| b.is_ascii_graphic()),
            "N8N_RUNNERS_AUTH_TOKEN requires at least 24 visible ASCII characters"
        );
        let broker = Self {
            slots: Arc::default(),
            required: Arc::new(Registry::builtins().kinds()),
            token: token.into(),
            timeout: Duration::from_secs(task_timeout),
            #[cfg(test)]
            inline: false,
        };
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let app = Router::new()
            .route(PATH, get(upgrade))
            .route("/healthz", get(|| async { StatusCode::OK }))
            .route(
                "/healthz/readiness",
                get(|State(b): State<Broker>| async move {
                    if b.online() {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            )
            .with_state(broker.clone());
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
            {
                warn!(error=%e,"broker listener stopped");
            }
        });
        info!(%addr,"task broker ready");
        Ok(broker)
    }

    pub fn disabled() -> Self {
        Self {
            slots: Arc::default(),
            required: Arc::new(Registry::builtins().kinds()),
            token: "".into(),
            timeout: Duration::from_secs(10),
            #[cfg(test)]
            inline: false,
        }
    }

    #[cfg(test)]
    pub fn for_tests() -> Self {
        Self {
            inline: true,
            ..Self::disabled()
        }
    }
    pub fn online(&self) -> bool {
        let slots = self.slots.map.lock().unwrap();
        self.required.iter().all(|kind| {
            slots
                .values()
                .any(|s| s.hello.capabilities.iter().any(|k| k == kind))
        })
    }
    pub fn status(&self) -> Value {
        let mut runners = BTreeMap::new();
        for slot in self.slots.map.lock().unwrap().values() {
            let h = &slot.hello;
            let stats = runners.entry(h.runner.clone()).or_insert_with(
                || json!({"id":h.runner,"capabilities":h.capabilities,"slots":0,"busy":0}),
            );
            stats["slots"] = json!(stats["slots"].as_u64().unwrap() + 1);
            if slot.busy {
                stats["busy"] = json!(stats["busy"].as_u64().unwrap() + 1);
            }
        }
        Value::Array(runners.into_values().collect())
    }

    async fn reserve(&self, kind: &str) -> mpsc::Sender<Assignment> {
        loop {
            let wake = self.slots.ready.notified();
            if let Some(slot) = self.slots.map.lock().unwrap().values_mut().find(|s| {
                !s.busy && !s.sender.is_closed() && s.hello.capabilities.iter().any(|v| v == kind)
            }) {
                slot.busy = true;
                return slot.sender.clone();
            }
            wake.await;
        }
    }

    pub async fn request<T: Task>(&self, execution_id: &str, task: T) -> Output<T::Result> {
        #[cfg(test)]
        if self.inline {
            return task.execute().await;
        }
        if self.token.is_empty() {
            return Err("Code requires an enabled external task runner".into());
        }
        if !self
            .slots
            .map
            .lock()
            .unwrap()
            .values()
            .any(|s| s.hello.capabilities.iter().any(|k| k == T::KIND))
        {
            return Err(format!("No connected task runner for {}", T::KIND));
        }
        let id = Uuid::new_v4().to_string();
        let req = Request {
            id: id.clone(),
            execution_id: execution_id.into(),
            kind: T::KIND.into(),
            payload: serde_json::to_value(task).map_err(|_| "Cannot serialize task")?,
        };
        let data = serde_json::to_vec(&req).map_err(|_| "Cannot encode task")?;
        if data.len() > MAX_FRAME {
            return Err("Task payload exceeds 32 MiB".into());
        }
        let (reply, receive) = oneshot::channel();
        let runner = timeout(self.timeout, self.reserve(T::KIND))
            .await
            .map_err(|_| "No available task runner")?;
        runner
            .try_send(Assignment { data, id, reply })
            .map_err(|_| "Task runner disconnected")?;
        let result=timeout(self.timeout,receive).await.map_err(|_|"Task runner timed out")?
            .map_err(|_|"Task runner disconnected during execution; check committed writes before retrying")??;
        serde_json::from_value(result).map_err(|_| "Invalid task runner response".into())
    }

    async fn accept(self, mut socket: WebSocket) -> Result<()> {
        let Some(Ok(Message::Binary(bytes))) =
            timeout(Duration::from_secs(5), socket.recv()).await?
        else {
            return Ok(());
        };
        ensure!(bytes.len() <= 4096, "invalid runner registration");
        let hello: Hello = serde_json::from_slice(&bytes)?;
        ensure!(
            hello.version == VERSION
                && !hello.runner.is_empty()
                && hello.runner.len() <= 128
                && !hello.capabilities.is_empty(),
            "incompatible runner"
        );
        let id = self.slots.next.fetch_add(1, Ordering::Relaxed);
        let (sender, mut rx) = mpsc::channel(1);
        info!(runner=%hello.runner,slot=id,"runner connected");
        self.slots.map.lock().unwrap().insert(
            id,
            Slot {
                hello,
                busy: false,
                sender,
            },
        );
        self.slots.ready.notify_waiters();
        let result = self.session(id, &mut socket, &mut rx).await;
        self.slots.map.lock().unwrap().remove(&id);
        info!(slot = id, "runner disconnected");
        result
    }

    async fn session(
        &self,
        id: u64,
        socket: &mut WebSocket,
        rx: &mut mpsc::Receiver<Assignment>,
    ) -> Result<()> {
        let mut beat = interval(Duration::from_secs(3));
        let mut last = Instant::now();
        let mut pending: Option<Assignment> = None;
        loop {
            tokio::select! {
                _=beat.tick()=>{
                    ensure!(last.elapsed()<Duration::from_secs(12),"runner heartbeat expired");
                    socket.send(Message::Ping(Default::default())).await?;
                }
                Some(mut job)=rx.recv(),if pending.is_none()=>{
                    socket.send(Message::Binary(std::mem::take(&mut job.data).into())).await?;
                    pending=Some(job);
                }
                // Closing a slot cancels its only task, including the isolated script child.
                _=async{if let Some(ref mut job)=pending{job.reply.closed().await}},if pending.is_some()=>return Ok(()),
                packet=socket.recv()=>{
                    last=Instant::now();
                    match packet{
                        Some(Ok(Message::Pong(_)|Message::Ping(_)))=>continue,
                        Some(Ok(Message::Binary(bytes)))=>{
                            let res:Response=serde_json::from_slice(&bytes)?;
                            let job=pending.take().ok_or_else(||anyhow::anyhow!("unexpected runner response"))?;
                            ensure!(res.id==job.id,"mismatched task response");
                            let _=job.reply.send(res.result);
                            if let Some(slot)=self.slots.map.lock().unwrap().get_mut(&id){slot.busy=false;}
                            self.slots.ready.notify_waiters();
                        }
                        _=>return Ok(()),
                    }
                }
            }
        }
    }
}

async fn upgrade(
    State(broker): State<Broker>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    let token = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("");
    if !bool::from(broker.token.as_bytes().ct_eq(token.as_bytes())) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    ws.max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .on_upgrade(move |socket| async move {
            if let Err(e) = broker.accept(socket).await {
                warn!(error=%e,"closing runner socket");
            }
        })
}
