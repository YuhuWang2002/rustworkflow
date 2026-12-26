# 工作流执行与参数映射

## 跑通示例

[manual.json](../examples/manual.json) 演示手动触发、PostgreSQL 读取、写入并返回结果。先在业务库建表，按[节点配置说明](sql.md)保存名为 `RustFlow Demo` 的 Postgres 凭据。业务库账号需要这张表上的查询、插入和更新权限。

```sql
CREATE TABLE IF NOT EXISTS rf_demo_events (
    event_id text PRIMARY KEY,
    message text NOT NULL
);
```

将示例作为 `POST /api/v1/workflows` 的请求体。用响应里的工作流 ID 调用 RustFlow 扩展接口 `POST /api/v1/workflows/{id}/run`，传两条数据。

```json
{
  "items": [
    { "event_id": "A-101", "message": "包裹已揽收" },
    { "event_id": "A-102", "message": "客户留言含逗号, 和单引号 ' " }
  ]
}
```

`Start` 把每个对象包装成 n8n 的 `{"json":{...}}` 数据项。`Read` 用两个带类型的参数做 SELECT，将结果送给 `Write`。`Write` 用主键处理冲突，返回写入的字段。再次使用相同的 `event_id` 会更新留言。换用 Webhook 时，若正文是一条事件对象，请只把 `Read` 节点的映射改成 `={{ [$json.body.event_id, $json.body.message] }}`。

使用运行接口返回的 `executionId` 请求 `GET /api/v1/executions/{executionId}?includeData=true`。执行状态为 `success` 时，在 `data.resultData.runData.Write[0].data.main[0]` 中可以看到两条输出，每条的 `pairedItem.item` 指向该节点输入项的下标。还可以在业务库直接查验。

```sql
SELECT event_id, message
FROM rf_demo_events
WHERE event_id IN ('A-101', 'A-102')
ORDER BY event_id;
```

## 参数映射

SQL 正文使用 `$1`、`$2` 等占位符，值来自 `parameters.options.queryReplacement`。绑定顺序从左至右。按 PostgreSQL 语法，单引号里的 `'$1'` 始终是文本，不能绑定，`treatQueryParametersInSingleQuotesAsText` 不改变这一行为。预先解析模板，所以输入数据中的逗号、引号和花括号都保留原值。JSON null 绑定为 SQL NULL；**缺失字段和越界下标不再当 NULL**，而是在该节点报 `NodeOperationError` 并给出路径（例如 `$json.absent 不存在（可用 ?? 提供默认值）`），所以拼错字段名不会写进一行 NULL 还显示成功。

| 参数示例 | 含义 |
| --- | --- |
| `={{ [$json.id, $json.body.name] }}` | 两个参数，分别取自当前输入对象的 id 和嵌套的 name |
| `={{ $json.id }}, {{ $json.name }}` | 两个独立表达式，等价于数组形式 |
| `={{ $json.rows[0]['商品 名'] }}` | 读取数组第一个对象中的指定字段 |
| `={{ $json }}` | 绑定当前输入的完整对象，适合 `$1::jsonb` |
| `={{ [$itemIndex, $execution.id, $workflow.id, $workflow.name] }}` | 当前输入下标，从 0 开始，以及执行 ID、工作流 ID、工作流名 |
| `[42, "={{ $json.status }}", true, null]` | JSON 数组，混合常量和映射 |
| `alice,paid` | 两个静态文本参数 |
| `={{ $json.price * $json.qty }}` | 算术 |
| `={{ $json.id.toUpperCase() + "-" + $itemIndex }}` | 方法调用与拼接 |
| `={{ $node["Read"].json.id }}` | 按配对关系引用上游节点的输出 |
| `={{ $json.note ?? "" }}` | 缺失字段兜底 |
| `={{ $json.rows.map(r => r.sku).join("-") }}` | 箭头函数与集合方法 |
| `={{ $now.minus(7, "days").toFormat("yyyy-MM-dd") }}` | 日期运算 |

支持 `$input.item.json` 作为 `$json` 的别名。单值属性（`Set` 的值、`If` 的左右值、`HTTP` 的 `jsonBody`、子流程输入映射）只产出一个值，不会把数组摊成多个参数；需要多个参数时用 SQL 的 `queryReplacement`。

完整语法、内置变量、方法白名单、各项上限以及**与 n8n 的差异清单**见[表达式语言](expressions.md)。三条最常用边界：环境变量 `$env` **默认全部拒绝**，要在 worker 上配 `RUSTFLOW_EXPR_ENV_ALLOW` 白名单，且名字里带 `KEY`/`TOKEN`/`SECRET`/`PASSWORD` 的永久拒绝、保存时即 400——凭据仍然只走凭据；缺失字段**直接报错**，显式 `null` 才是 NULL，可能缺失的字段写 `?? 默认值`；HTTP 节点的 `url` 支持 `=https://api/jobs/{{ $json.id }}` 这类模板，但每个 item 解析出来的 scheme、凭据和 origin 都单独校验，origin 必须在 `RUSTFLOW_HTTP_ORIGINS` 里，任何一跳重定向都直接失败。

请把凭据放在凭据接口，工作流仅引用 ID 或名称。提供 ID 时按 ID 查找，未提供时才按名称查找。

## 节点级错误处理

以下配置位于节点顶层。

| 字段 | 取值 | 行为 |
| --- | --- | --- |
| `onError` | `stopWorkflow`（默认） | 中断执行，`resultData.error` 带节点名与消息 |
| `onError` | `continueErrorOutput` | 失败项作为 `{"json":{"error":{"name","message",...}},"pairedItem":{"item":0}}` 投到额外输出端口，工作流继续，执行状态仍为 `success` |
| `onError` | `continueRegularOutput` | 保留执行错误记录，从主输出 0 继续传递本次输入 |
| `continueOnFail` | `true` | 未设置 onError 时等价于 `continueRegularOutput` |
| `retryOnFail` | `true` | 同一节点最多尝试 `maxTries` 次 |
| `maxTries` | 1–10，默认 3 | 尝试次数上限，含第一次 |
| `waitBetweenTries` | 0–60000 ms，默认 1000 | 两次尝试之间的等待，阻塞该 worker 槽位 |

错误输出端口的下标是 `main[node.outputs.len()]`。连接错误端口时必须同时声明 `onError: continueErrorOutput`，否则准入校验报 `unsupported output port` 并提示需要的字段。每次尝试的次数记在 `runData[节点][run].tries`；`runData[节点][run].attempts` 是队列租约代次，含义不同，不要混用。

重试只针对节点运行失败（SQL 报错、脚本抛错、HTTP 非 2xx 等）。结构性错误（节点返回的输出条数与声明不符）不重试。输出预算 100000 项 / 16 MiB 在重试成功后统一结算。

## 子工作流

`executeWorkflow` 与 `executeWorkflowTrigger` 成对使用，支持下列导入参数。

| 参数 | 取值 | 行为 |
| --- | --- | --- |
| `source` | `database`（默认）/ `parameter` | `database` 按 id 取**最新保存版本**；`parameter` 用内嵌的 `workflowJson`（对象或 JSON 文本） |
| `workflowId` | 字符串或 `{__rl, value, mode}` | `__rl` 是 n8n v1.1+ 的 resource locator，两种形态都接受；表达式（含 `{{`）直接拒绝 |
| `workflowInputs.value` | `{字段名: 表达式}` | 按父项逐条求值，键名就是子流程触发器 `workflowInputs.values[].name` 声明的字段 |
| `workflowInputs.mappingMode` | `passThrough` / `defineBelow` | `passThrough` 时整条数据透传 |
| `mode` | `once`（默认）/ `each` | `each` 逐项调用一次子流程，输出累积，每项 `pairedItem={item:i}` |
| `options.waitForSubWorkflow` | 默认 `true` | 见下方差异 |

子工作流从自己的 `executeWorkflowTrigger` 开始。输入映射使用 JSON 对象，例如 `{"amount":"={{ $json.price }}"}`。每项按父批次中的下标求值。显式映射优先于子工作流的默认透传。父节点选择 passThrough 时整项传入。

- 子工作流在同一个 worker 同步执行，最多嵌套 5 层，共用父执行的超时与执行记录。最后节点的 `main[0]` 作为结果，另附 `metadata.subExecution.workflowId`。
- `waitForSubWorkflow=false` 仍需等待完成，只改变返回值为父输入。尚未实现 [n8n 的异步子执行](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.executeworkflow/)。
- 通过 ID 加载最新保存的版本，草稿修改会影响调用方。需要固定逻辑时可用内嵌 JSON。内嵌工作流仅能引用父执行已提供的凭据。

[subworkflow-inline.json](../examples/subworkflow-inline.json) 是自包含示例：父流程用 `source=parameter` 内嵌子流程，`mode=each`，两个父项各调一次。

`executeWorkflow` 没有错误端口以外的特殊处理，`onError` / `retryOnFail` 照常生效；子流程内部抛错时，错误信息会带 `Error executing workflow with item at index N: ...` 前缀。

## 执行顺序与边界

- 支持 `n8n-nodes-base` 的 `manualTrigger`、`webhook`、`scheduleTrigger`、`postgres`、`mySql`、`set`、`if`、`httpRequest`、`code`、`executeWorkflow`、`executeWorkflowTrigger` 和 `noOp`，共 12 种。触发器没有输入。也可用无入边的 SQL 节点作为手动起点。
- 使用节点名称连接，仅支持主输入 0，If 节点的 main[0] 和 main[1] 分别输出 True 和 False，其他节点使用 main[0]。支持分支和汇合。每条到达汇合点的非空分支会独立执行该节点，分别形成 `runData[节点名]` 中的一条记录。如果两条分支都接到同一个写入节点，写入会执行两次。
- 默认按 `settings.executionOrder = "v1"` 逐个走完分支，按输出端口依次处理，同一端口上分支的先后取决于画布位置，先上后下，同高时从左到右。`v0` 按连线顺序逐层执行。
- 查询结果为空时，该分支终止。节点设置 `alwaysOutputData: true` 会改为传递一个空对象。`executeOnce: true` 每次到达节点只处理首项。被禁用的处理节点透传输入。节点错误默认中断工作流，可用 `onError`、`retryOnFail` 改为重试或走错误分支，见下节。已完成的节点数据在节点错误时保留。
- 单工作流允许 1 至 128 个节点，名称不可重复且不超过 256 字节。保存时检查循环、悬空边、重复边以及任一起点是否可能触发超过 512 次节点执行。
- 一次执行接收 1 至 5000 个对象。节点输出累计上限为 100000 项及 16 MiB 序列化 JSON。每条 SQL 最多 256 个参数，单次节点调用所有绑定值合计上限为 100000 个及 8 MiB。SQL 连接、结果和超时另有[独立限制](sql.md)。工作流总量检查发生在节点返回后，触发限制时已提交的数据库事务仍然生效。


## HTTP 节点（0.7）

[`src/engine/nodes/http.rs`](../src/engine/nodes/http.rs) 以 n8n HTTP Request v4.2 的参数面为准，覆盖：

| 面 | 支持 |
| --- | --- |
| 方法 | `GET` `POST` `PUT` `PATCH` `DELETE` |
| URL | 静态，或 `={{ }}` / `=https://api/jobs/{{ $json.id }}` 模板；逐 item 校验 |
| 查询参数 | `sendQuery` + `queryParameters.parameters[{name,value}]`，两半都收表达式 |
| 请求头 | `sendHeaders` + `headerParameters.parameters[...]` |
| 鉴权 | `authentication=genericCredentialType` + `genericAuthType`：`httpBasicAuth` / `httpHeaderAuth` / `httpQueryAuth` |
| 请求体 | `contentType` = `json`（`jsonBody`）/ `raw`（`rawContentType` + `body`）/ `form-urlencoded`（`bodyParameters` 或 `specifyBody=keypair`） |
| 选项 | `options.timeout`（1–60000 ms）、`options.response.response.neverError`、`responseFormat` = `autodetect` / `json` / `text` |
| 分页 | `options.pagination.paginationMode=responseContainsNextURL`，`nextURL` 与 `completeExpression` 里可用 `$response` |

不变的三条硬边界：**不跟随重定向**（`Policy::none()`）、**不走系统代理**（`no_proxy()`）、**每一跳 origin 必须在 `RUSTFLOW_HTTP_ORIGINS` 里**——分页的 `nextURL` 也一样，下一页换到没登记的来源会直接失败，而不是被浏览器式的跳转带过去。

分页语义：每个输入项独立翻页，响应体按页成为输出项（一页一条，`pairedItem` 指回原输入项）；`$response` 形如 `{body, headers, statusCode}`；`nextURL` 返回空串即停，`paginationCompleteWhen=other` 时用 `completeExpression` 判定；单 item 最多 20 页，整体响应字节数仍受 4 MiB 预算约束。`paginationMode=updateAParameterInEachRequest` **未实现**，显式拒绝而不是悄悄退化成不分页。

凭据本身多类型化：`NodeSpec` 声明 `credentials` 与 `credential_of`，节点按 `parameters.genericAuthType` 决定要哪种凭据，缺凭据在保存时就 400。`POST /credentials/test` 对三种 HTTP 凭据返回 `Skipped`——不做真实握手，不伪造"测试成功"。

## 新增节点

普通数据节点在编译期注册。以已有的 [Set](../src/engine/nodes/fields.rs) 和 [If](../src/engine/nodes/condition.rs) 为例。

1. 在 `src/engine/nodes/` 新建模块，实现 `Node::execute`。输入是本次触发的 JSON 对象切片，返回 `BoxFuture`。结果外层数组按输出端口排列，每个端口包含零到多条带 `json` 的记录。用 `paired(value, index)` 标明来自哪条输入。空端口同样需要返回空数组。
2. 用 `NodeSpec::new` 提供稳定的类型名、配置校验与构建函数、编辑器元数据。元数据中设置 `title`、`caption`、`desc`、`group`、`version`、`defaults`、`properties`。多分支节点还要声明 `outputs`。把模块和 `spec()` 加进[注册表](../src/engine/nodes/mod.rs)。
3. 通过 `GET /api/v1/node-types` 检查参数描述。已有文本、数字、选择、开关、代码、字段映射与条件控件可直接复用。全新控件需要更新 [app.js](../ui/app.js)。新凭据还需修改存储、校验与解密逻辑。新增外部触发器需接入主服务的调度或路由。
4. 独立任务参考 [Code](../src/engine/nodes/code.rs)。实现 [Task](../src/tasks/mod.rs)，为协议指定版本化的 `KIND`、输入和结果类型，在 `Registry::builtins` 注册。节点用 `ctx.broker.request(ctx.execution_id, task)` 调用。只传执行所需数据。升级配套 runner 和 worker，确认集群页显示对应能力。
5. 在 [引擎测试](../src/engine/tests.rs) 覆盖参数校验、空输入、批次和配对，在 [集群测试](../tests/cluster.py) 验证实际 API 执行，更新目录断言与浏览器用例。编译后重启相关进程。

## 脚本和网络边界

Code 支持 JavaScript、Python 和 Rhai，分别使用 QuickJS、系统 Python 3 和 Rust 内嵌 Rhai。独立 Runner 为脚本启动临时进程。JavaScript 只实现有限的 n8n 数据访问接口，不提供 Node.js 模块和任意 npm 依赖。Python 的导入和系统调用受限。部署时应隔离 Runner 的系统用户、网络与挂载目录。HTTP Request 默认关闭，在 worker 上用 `RUSTFLOW_HTTP_ORIGINS` 显式允许需要访问的来源；URL 可以静态，也可以是 `={{ }}` 模板，校验发生在每一条解析结果上，而不是模板字符串上。在 regular 模式下将配置放在 master 上。
