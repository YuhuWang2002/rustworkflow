use super::*;
use anyhow::{Result, ensure};
use futures_util::{SinkExt, StreamExt};
use std::{sync::Arc, time::Duration};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

struct Runner {
    id: String,
    url: String,
    token: String,
    handlers: Registry,
    timeout: Duration,
}

pub async fn serve(
    uri: String,
    token: String,
    id: String,
    slots: u16,
    task_timeout: u64,
    stop: CancellationToken,
) -> Result<()> {
    ensure!(
        token.len() >= 24 && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid runner token"
    );
    ensure!(!id.is_empty() && id.len() <= 128, "invalid runner id");
    let base = uri
        .trim_end_matches('/')
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    ensure!(
        base.starts_with("ws://") || base.starts_with("wss://"),
        "invalid N8N_RUNNERS_TASK_BROKER_URI"
    );
    let url = format!("{base}{PATH}");
    url.as_str().into_client_request()?;
    let runner = Arc::new(Runner {
        id,
        url,
        token,
        handlers: Registry::builtins(),
        timeout: Duration::from_secs(task_timeout),
    });
    info!(runner=%runner.id,slots,capabilities=?runner.handlers.kinds(),"external task runner starting");
    let mut tasks = JoinSet::new();
    for slot in 0..slots {
        let runner = runner.clone();
        let stop = stop.clone();
        tasks.spawn(async move {
            let mut backoff = 200;
            loop {
                let start = std::time::Instant::now();
                tokio::select! {
                    _=stop.cancelled()=>return,
                    res=runner.session(slot)=>{
                        if let Err(e)=res{warn!(slot,error=%e,"broker disconnected");}
                    }
                }
                if start.elapsed() > Duration::from_secs(5) {
                    backoff = 200;
                }
                tokio::select! {
                    _=stop.cancelled()=>return,
                    _=sleep(Duration::from_millis(backoff))=>backoff=(backoff*2).min(5000)
                }
            }
        });
    }
    while let Some(res) = tasks.join_next().await {
        res?
    }
    Ok(())
}

impl Runner {
    async fn session(&self, slot: u16) -> Result<()> {
        let mut req = self.url.as_str().into_client_request()?;
        req.headers_mut()
            .insert("Authorization", format!("Bearer {}", self.token).parse()?);
        let (mut ws, _) = timeout(Duration::from_secs(5), connect_async(req)).await??;
        let hello = Hello {
            version: VERSION,
            runner: self.id.clone(),
            capabilities: self.handlers.kinds(),
        };
        ws.send(Message::Binary(serde_json::to_vec(&hello)?.into()))
            .await?;
        info!(slot, "connected to worker");
        let mut task = None;
        loop {
            tokio::select! {
                result=async{match &mut task{Some(f)=>f.await,None=>unreachable!()}},if task.is_some()=>{
                    task=None;
                    let data:Vec<u8>=result?;
                    ws.send(Message::Binary(data.into())).await?;
                }
                incoming=timeout(Duration::from_secs(15),ws.next())=>{
                    match incoming?{
                        Some(Ok(Message::Binary(bytes)))=>{
                            ensure!(task.is_none()&&bytes.len()<=MAX_FRAME,"unexpected task");
                            let request:Request=serde_json::from_slice(&bytes)?;
                            task=Some(Box::pin(self.perform(slot,request)));
                        }
                        Some(Ok(Message::Ping(_)))=>ws.flush().await?,
                        Some(Ok(Message::Pong(_)))=>(),
                        _=>return Ok(()),
                    }
                }
            }
        }
    }

    async fn perform(&self, slot: u16, req: Request) -> Result<Vec<u8>> {
        info!(slot,execution=%req.execution_id,task=%req.kind,"running task");
        let result = timeout(self.timeout, self.handlers.execute(&req.kind, req.payload))
            .await
            .unwrap_or_else(|_| Err("Runner task timed out".into()));
        let bytes = serde_json::to_vec(&Response { id: req.id, result })?;
        ensure!(bytes.len() <= MAX_FRAME, "task result exceeds 32 MiB");
        Ok(bytes)
    }
}
