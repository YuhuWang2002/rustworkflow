# n8n 接口兼容范围

RustFlow 0.4 对齐 [n8n 公共 API 鉴权](https://docs.n8n.io/api/authentication/)、[工作流](https://docs.n8n.io/connect/n8n-api/build-and-run/workflows.md)、[执行记录](https://docs.n8n.io/connect/n8n-api/build-and-run/executions.md)和[凭据](https://docs.n8n.io/connect/n8n-api/build-and-run/credentials.md)的常用操作。可导入的 [OpenAPI 3.0.3 文档](openapi.yaml) 列出全部请求和响应。

## 现有客户端如何迁移

1. 把基础地址改为 `http://127.0.0.1:20868/api/v1`，请求头设置 `X-N8N-API-KEY`。也接受相同密钥的 Bearer 认证。请使用 RustFlow 的密钥。当前是单租户，一个密钥具有全部管理权限。
2. 创建 `type=postgres` 或 `type=mySql` 的[业务库凭据](sql.md)。写入时可以指定 1 至 16 位字母、数字、下划线或短横线组成的 ID。迁移时可保持原 ID，或修改工作流中的 `credentials.postgres.id`。只有省略 ID 时才会按名称查找。
3. 导入 n8n JSON 前检查节点类型和操作。使用[参数绑定](engine.md)，把节点的 SQL 字符串插值改为 `$1` 与 `options.queryReplacement`。通过编辑器导入或 `POST /workflows`。返回的是新 ID，初始为草稿。
4. 在测试业务库验证写入，再发布触发器。手动运行使用最新草稿。定时器与 Webhook 固定使用已发布版本。PUT 一个已发布的流程默认重新发布，传 `?publishIfActive=false` 只更新草稿。发布冲突返回 409，原路由和定时器保留。
5. 列表返回 `{ "data": [...], "nextCursor": null }`。每页默认 100，最大 250。翻页保持原查询参数，游标只在本服务内使用。对大执行结果建议按 ID 查询。

## 接口速查

以下路径均相对 `/api/v1`。所有 ID 作为字符串返回。具体参数、可选项及错误见 OpenAPI 文档。

| 方法 | 路径 | 行为 |
| --- | --- | --- |
| GET | `/node-types` | 扩展。返回 data 数组，含类型、版本、默认值、参数、输出和凭据类型 |
| GET / POST | `/workflows` | 按 active、isArchived、name 筛选或创建 |
| GET / PUT / DELETE | `/workflows/{id}` | 读取、完整更新、删除流程及版本历史 |
| POST | `/workflows/{id}/activate` 或 `/publish` | 可传 `{"versionId":"..."}` 回滚到指定版本 |
| POST | `/workflows/{id}/deactivate` 或 `/unpublish` | 撤销触发器 |
| POST | `/workflows/{id}/archive` 或 `/unarchive` | 归档会停用流程，取消归档后需另行发布 |
| GET | `/workflows/{id}/history`、`/versions/{version}`、`/publication-status` | 版本历史、内容、发布状态。后两个后缀均接在工作流 ID 后，也接受旧版 `/workflows/{id}/{version}` |
| GET / POST | `/credentials` | 列表、创建。所有响应均省略密文和明文数据 |
| GET / PATCH / DELETE | `/credentials/{id}` | 支持 `isPartialData=true` 部分更新 |
| POST | `/credentials/{id}/test` | master 连接业务库运行 SELECT 1，查看返回的 status |
| GET | `/credentials/schema/mySql` | MySQL 连接字段 |
| GET | `/credentials/schema/postgres` | 支持的配置字段 |
| GET | `/executions` | 按 workflowId、status、startedAfter、startedBefore 筛选 |
| GET / DELETE | `/executions/{id}` | 加 `?includeData=true` 查看详情。删除前需先停止正在运行的任务 |
| POST | `/executions/{id}/stop` | 取消排队或运行中的任务，尽力中止正在执行的 SQL |
| POST | `/executions/stop` | 例 `{"status":["queued","running"],"workflowId":"..." }`。不指定工作流时作用于所有流程 |
| POST | `/executions/{id}/retry` | 从起点重跑。默认使用原快照，`{"loadWorkflow":true}` 使用最新草稿 |
| POST | `/workflows/{id}/run` | RustFlow 扩展。输入 `{"input":{"id":42},"startNode":"Start"}`，返回 `{"executionId":"..."}` |
| GET | `/cluster` | RustFlow 扩展。返回 Redis、队列、worker 和 runner 的运行状态 |
| GET | `/metrics` | RustFlow 扩展。Prometheus 文本格式，路径在 `/api/v1` 之外且无需密钥，内容见下 |

`GET /metrics` 返回 Prometheus text exposition，不需要 `X-N8N-API-KEY`，只包含计数、直方图与队列长度，不含凭据与执行数据。执行与节点级计数由 worker 写入 Redis 的 `<QUEUE_BULL_PREFIX>:<queue_id>:metrics:*` 哈希，master 抓取时读取，因此多个 worker 的计数会自然相加；`EXECUTIONS_MODE=regular` 时退化为进程内计数。指标名以 `rf_` 开头：`rf_executions_total{status}`、`rf_executions_inflight{state}`、`rf_executions_started_total`、`rf_executions_finished_total{status}`、`rf_execution_duration_seconds`、`rf_node_duration_seconds`、`rf_node_runs_total{kind}`、`rf_node_failures_total{kind}`、`rf_node_errors_total`、`rf_outbox_unpublished`、`rf_workers_online`、`rf_worker_slots`、`rf_queue_stream_length`、`rf_queue_pending`、`rf_queue_online`。

`/run` 支持 input 对象、input 对象数组或 items 对象数组，省略时为一个空对象。默认选择手动触发器，其次选择首个启用且无入边的节点。执行状态从 new 到 running，最终为 success、error、canceled 或 crashed。使用 `status` 判断结果。调用 stop、删除流程或停用触发器都无法撤销业务库中已提交的写入。删除工作流时已有执行快照仍会保留，排队执行仍可继续。

### 重发请求

创建工作流、创建凭据、重试、批量停止可带 `Idempotency-Key`。使用 1 至 128 个可见 ASCII 字符，每个逻辑请求单独分配。24 小时内，同键同请求复用响应，并发冲突为 409，内容不同为 422。凭据请求只记录带密钥的请求摘要和公开响应。

手动运行与 Webhook 按工作流、触发模式和键去重。同键时比较起点和输入，执行记录存在期间返回原执行 ID。Webhook 输入包括白名单内的请求头，重发时需保持一致。执行清理后此去重记录随之删除。业务写入仍应使用唯一键。

## Webhook 与定时

Webhook 地址为 `/webhook/{path}`，无需管理密钥。本机和 Compose 已启用 `X-RustFlow-Webhook-Key`。直接运行 master 时，若未设置 `RUSTFLOW_WEBHOOK_KEY`，发布的 Webhook 可匿名调用。不要在未设访问控制的情况下暴露到公网。

用 [manual.json](../examples/manual.json) 测试时，把 Start 的 type 改为 `n8n-nodes-base.webhook`，parameters 改为下方对象，把 Read 的 queryReplacement 改为 `={{ [$json.body.event_id, $json.body.message] }}`，保存并发布。

```json
{"httpMethod":"POST","path":"events","responseMode":"lastNode","responseData":"firstEntryJson"}
```

```bash
hook=$(./scripts/local.sh webhook-key)
curl --noproxy '*' -fsS --config - -H 'Content-Type: application/json' \
  -d '{"event_id":"evt-1","message":"已签收"}' http://127.0.0.1:20868/webhook/events \
  <<<"header = \"X-RustFlow-Webhook-Key: $hook\""
```

只接受静态路径、JSON 或空请求体。输入包含 body、query、params、headers、webhookUrl 和 executionMode。仅传递 content-type、user-agent、accept、host、x-request-id。默认 onReceived 立即返回 ID，lastNode 等待最后执行节点的主输出 0，支持 firstEntryJson、allEntries 或 noData。等待超时返回 504，已提交执行继续运行。

定时触发器使用 `parameters.rule.interval`。支持秒、分钟、小时、天的间隔和 5 或 6 段 Cron。例 `{"rule":{"interval":[{"field":"cronExpression","expression":"0 9 * * 1-5"}]}}`。设置 `settings.timezone="Asia/Shanghai"` 即每个工作日当地时间 9 点执行，默认 UTC。编辑器只编辑第一条规则，多条规则可通过 JSON 定义。停机期间错过的多个周期合并补投一次。

## 导入预览

`POST /api/v1/workflows/import/preview` 是 0.5 新增的只读接口：把 n8n 导出的 JSON 交给它，它返回“导入后会长成什么样”，**不写库、不建凭据**。

请求体接受单个工作流对象、工作流数组，或 `{"data": [...]}`、`{"workflows": [...]}`、`{"items": [...]}` 包装；一次 1 至 100 个工作流。对每个工作流依次做：

1. 剥掉只读字段（`id`、`createdAt`、`updatedAt`、`versionId` 等），避免把导出文件里的主键写进本实例。
2. 升级旧版节点参数：1.x 的 `set` 值写法、2.x 的 `if` 条件结构，其余保持原样。
3. 移除便签节点，作为 warning 返回。
4. 凭据脱敏：把节点上的 `credentials` 换成 `{"id":"preview-only"}`，并给出“外部凭据不随工作流导入，请重新选择本机凭据”的 warning。返回体里**永远不出现可用的凭据名或 ID**。
5. 跑执行图校验与触发器校验，失败项作为 error 返回。

响应形如：

```json
{"data":[{"workflow":{...},"errors":[],"warnings":["Node · 外部凭据不随工作流导入，请重新选择本机凭据"]}]}
```

空 URL、未知节点类型、循环引用、原型污染键（`__proto__`、`constructor`）都会在这里被拦下。确认预览无误后再走 `POST /workflows`，返回的是新 ID，状态为草稿。

## 边界

当前只实现上表及 OpenAPI 描述的公共接口。未覆盖私有 `/rest`、n8n 编辑器会话、用户/项目、标签、变量、社区插件、二进制数据或任意脚本。请求体上限 2 MiB。功能验证依据公开协议和真实 RustFlow 实例，未对所有 n8n 版本或第三方客户端做差分认证。

## 监控

根路径 `GET /metrics` 返回 Prometheus 文本，不要求 API 密钥。建议在反向代理上限制为监控网络可见。
