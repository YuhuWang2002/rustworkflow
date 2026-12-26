//! Typed tasks shared by requesters and the independent Rust runner.
//! Each registration is also a capability advertised to the worker broker.
mod broker;
mod runner;

mod rhai_vm;
mod script;
pub use broker::Broker;
use futures_util::future::BoxFuture;
pub use runner::serve;
pub use script::{Code, Language, child};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future};

const VERSION: u8 = 2;
const MAX_FRAME: usize = 32 * 1024 * 1024;
const PATH: &str = "/runners/_ws";
type Output<T> = Result<T, String>;

#[derive(Serialize, Deserialize)]
struct Hello {
    version: u8,
    runner: String,
    capabilities: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Request {
    id: String,
    execution_id: String,
    kind: String,
    payload: Value,
}
#[derive(Serialize, Deserialize)]
struct Response {
    id: String,
    result: Output<Value>,
}

pub trait Task: Serialize + DeserializeOwned + Send + 'static {
    const KIND: &'static str;
    type Result: Serialize + DeserializeOwned + Send;
    fn execute(self) -> impl Future<Output = Output<Self::Result>> + Send;
}
type Handler = fn(Value) -> BoxFuture<'static, Output<Value>>;

#[derive(Default)]
pub struct Registry(BTreeMap<&'static str, Handler>);
impl Registry {
    pub fn builtins() -> Self {
        let mut registry = Self::default();
        registry.register::<Code>();
        registry
    }

    fn register<T: Task>(&mut self) {
        let handler: Handler = |payload| {
            Box::pin(async move {
                let task: T =
                    serde_json::from_value(payload).map_err(|_| "Invalid task payload")?;
                let output = task.execute().await?;
                serde_json::to_value(output).map_err(|_| "Invalid task output".into())
            })
        };
        assert!(
            self.0.insert(T::KIND, handler).is_none(),
            "duplicate task kind"
        );
    }
    fn kinds(&self) -> Vec<String> {
        self.0.keys().map(|k| k.to_string()).collect()
    }
    async fn execute(&self, kind: &str, payload: Value) -> Output<Value> {
        let handler = self.0.get(kind).ok_or("Unsupported task kind")?;
        handler(payload).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn dispatcher_rejects_unknown_or_invalid_payloads() {
        let registry = Registry::builtins();
        assert!(registry.execute("unlisted", json!({})).await.is_err());
        assert!(
            registry
                .execute(Code::KIND, json!({"password":"secret"}))
                .await
                .is_err()
        );
        assert_eq!(registry.kinds(), vec![Code::KIND]);
        assert!(
            registry
                .execute("postgres.executeQuery.v1", json!({}))
                .await
                .is_err()
        );
    }
}
