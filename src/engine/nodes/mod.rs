//! One definition per node, shared by admission, graph execution, API and editor.
mod code;
mod condition;
mod data;
mod fields;
mod flow;
mod http;
mod subflow;
use super::{Context, postgres::Query};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub(super) type Outputs = Vec<Vec<Value>>;
type Compiled<'a> = Result<Box<dyn Node + 'a>, String>;
pub(super) trait Node: Send + Sync {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>>;
}
pub(super) struct NodeSpec {
    pub kind: &'static str,
    pub trigger: bool,
    pub outputs: &'static [&'static str],
    /// Dynamic output-port count, derived from node parameters (e.g. `switch`).
    pub outputs_of: Option<fn(&Value) -> usize>,
    /// Number of input ports, derived from node parameters (e.g. `merge`).
    pub inputs_of: Option<fn(&Value) -> usize>,
    /// Nodes that must receive every declared input before they run (e.g. `merge`).
    pub join_inputs: bool,
    /// The credential kind a node of this type always uses (databases).
    pub credential: Option<&'static str>,
    /// Every credential kind this node type accepts, for the editor.
    pub credentials: &'static [&'static str],
    /// Picks the kind for a concrete node when a type accepts several (HTTP).
    pub credential_of: fn(&Value) -> Option<&'static str>,
    pub build: for<'a> fn(&'a Value) -> Compiled<'a>,
    editor: Value,
}
impl NodeSpec {
    fn new(
        kind: &'static str,
        build: for<'a> fn(&'a Value) -> Compiled<'a>,
        editor: Value,
    ) -> Self {
        Self {
            kind,
            build,
            trigger: false,
            outputs: &["main"],
            outputs_of: None,
            inputs_of: None,
            join_inputs: false,
            credential: None,
            credentials: &[],
            credential_of: |_| None,
            editor,
        }
    }
    /// The credential kind this specific node needs, if any.
    pub fn credential_type(&self, node: &Value) -> Option<&'static str> {
        (self.credential_of)(node).or(self.credential)
    }
    /// A node type that can use one of several credential kinds.
    fn with_credentials(
        mut self,
        kinds: &'static [&'static str],
        pick: fn(&Value) -> Option<&'static str>,
    ) -> Self {
        self.credentials = kinds;
        self.credential_of = pick;
        self
    }
    fn trigger(kind: &'static str, editor: Value) -> Self {
        Self {
            trigger: true,
            ..Self::new(kind, |_| Ok(Box::new(Pass(true))), editor)
        }
    }
    fn metadata(&self) -> Value {
        let mut m = self.editor.clone();
        m["type"] = json!(self.kind);
        m["kind"] = json!(self.kind);
        m["displayName"] = m["title"].clone();
        m["description"] = m["desc"].clone();
        m["parameters"] = m["properties"].clone();
        m["trigger"] = json!(self.trigger);
        m["credential"] = json!(self.credential);
        m["credentials"] = json!(self.credentials);
        m["outputs"] = json!(self.outputs);
        m
    }
}
fn database(
    kind: &'static str,
    credential: &'static str,
    caption: &str,
    version: f64,
    placeholder: &str,
) -> NodeSpec {
    NodeSpec {
        credential: Some(credential),
        ..NodeSpec::new(
            kind,
            |raw| Ok(Box::new(Query::parse(raw)?)),
            json!({
                "title":format!("查询 {caption}"), "caption":caption, "desc":"用参数化 SQL 读取或写入数据","version":version,"group":"database","icon":"postgres",
                "defaults":{"operation":"executeQuery","query":"SELECT now() AS server_time;","options":{}},
                "properties":[
                    {"name":"query","label":"SQL 查询","type":"code","required":true,"rows":5},
                    {"name":"options.queryReplacement","label":"查询参数","type":"bindings","placeholder":"={{ [$json.id, $json.name ] }}","help":format!("用 {placeholder} 依次绑定参数。支持数组或表达式。")},
                    {"name":"options.queryBatching","label":"多条输入","type":"select","options":[["single","批量执行"],["transaction","同一事务"],["independently","逐条独立执行"]]},
                    {"name":"options.replaceEmptyStrings","label":"空字符串转为 NULL","type":"boolean"}
                ]
            }),
        )
    }
}
static REGISTRY: LazyLock<Vec<NodeSpec>> = LazyLock::new(|| {
    vec![
        NodeSpec::trigger(
            "n8n-nodes-base.manualTrigger",
            json!({"title":"手动触发","caption":"Manual Trigger","desc":"从编辑器或 API 启动","group":"trigger","version":1,"defaults":{},"properties":[]}),
        ),
        NodeSpec::trigger(
            "n8n-nodes-base.webhook",
            json!({"title":"Webhook","caption":"Webhook","desc":"发布后接收外部 HTTP 请求","group":"trigger","version":2,"defaults":{"path":"$uuid","httpMethod":"POST","responseMode":"onReceived","options":{}},"properties":[
                {"name":"httpMethod","label":"HTTP 方法","type":"select","options":["GET","POST","PUT","PATCH","DELETE"]},
                {"name":"path","label":"路径","type":"webhookPath","required":true},
                {"name":"responseMode","label":"响应方式","type":"select","options":[["onReceived","入队后立即响应"],["lastNode","等待最后一个节点"]]},
                {"name":"responseData","label":"响应内容","type":"select","show":{"responseMode":"lastNode"},"options":[["firstEntryJson","第一条记录"],["allEntries","所有记录"],["noData","无内容"]]}
            ]}),
        ),
        NodeSpec::trigger(
            "n8n-nodes-base.scheduleTrigger",
            json!({"title":"定时触发","caption":"Schedule Trigger","desc":"按间隔或 Cron 触发","group":"trigger","version":1.2,"defaults":{"rule":{"interval":[{"field":"minutes","minutesInterval":5}]}},"properties":[{"name":"rule","type":"schedule"}]}),
        ),
        database(
            "n8n-nodes-base.postgres",
            "postgres",
            "PostgreSQL",
            2.6,
            "$1、$2",
        ),
        database("n8n-nodes-base.mySql", "mySql", "MySQL", 2.5, "$1、$2 或 ?"),
        fields::spec(),
        condition::spec(),
        http::spec(),
        code::spec(),
        data::filter_spec(),
        data::sort_spec(),
        data::aggregate_spec(),
        data::limit_spec(),
        data::remove_duplicates_spec(),
        data::split_out_spec(),
        flow::switch_spec(),
        flow::merge_spec(),
        flow::wait_spec(),
        flow::stop_and_error_spec(),
        subflow::execute_spec(),
        subflow::trigger_spec(),
        NodeSpec::new(
            "n8n-nodes-base.noOp",
            |_| Ok(Box::new(Pass(false))),
            json!({"title":"透传数据","caption":"No Operation","desc":"将输入原样传给下一个节点","group":"transform","version":1,"defaults":{},"properties":[]}),
        ),
    ]
});
pub(super) fn spec(kind: &str) -> Result<&'static NodeSpec, String> {
    REGISTRY
        .iter()
        .find(|s| s.kind == kind)
        .ok_or_else(|| format!("unsupported node type: {kind}"))
}
pub fn catalog() -> Value {
    json!({"data": REGISTRY.iter().map(NodeSpec::metadata).collect::<Vec<_>>()})
}
pub(super) struct Pass(pub bool);
impl Node for Pass {
    fn execute<'a>(
        &'a self,
        _: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move {
            Ok(vec![
                input
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        if self.0 {
                            json!({"json":v})
                        } else {
                            paired(v, i)
                        }
                    })
                    .collect(),
            ])
        })
    }
}
fn paired(v: impl serde::Serialize, i: usize) -> Value {
    json!({"json":v,"pairedItem":{"item":i}})
}
impl Node for Query<'_> {
    fn execute<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        input: &'a [&Value],
    ) -> BoxFuture<'a, Result<Outputs, String>> {
        Box::pin(async move { Ok(vec![self.run(ctx, input).await?]) })
    }
}
