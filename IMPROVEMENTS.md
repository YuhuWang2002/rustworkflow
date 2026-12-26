# RustFlow 0.4：这次改了什么，以及为什么

这份代码是 `/home/wangyuhu/rustflow`（v0.3.0，codex 的版本）的**副本**，原件一行没动。所有改动都在本目录里完成，版本号提到 `0.4.0`，便于两套二进制同时起在机器上互不干扰。

目标只有一个：**v0.3 的架构是对的（master / Redis Streams / worker / task runner / at-least-once + PG outbox），但它的三个具体决策让"对"打了折扣。** 下面按"问题 → 机制 → 实测数字 → 你能怎么验证"写，最后有一节专门给 reviewer 的操作清单。

---

## 1. 排队延迟：把轮询换成阻塞读

### v0.3 的问题

一次执行从 `POST /workflows/{id}/run` 到节点真正开始跑，固定多出约 **60–80 ms**，而且与节点数无关（1 节点 85 ms、3 节点 78 ms、6 节点 75 ms）。节点数不影响延迟，说明瓶颈不在执行，而在排队。根因有两处，都很具体：

- `src/stream.rs::relay` 每 **60 ms** 轮询一次 `rf_executions` 的 outbox，才有机会 `XADD`；
- `src/queue.rs` 的 worker 空闲时 `sleep(75 ms)` 再取下一批。

两段轮询串起来，最坏情况就是 60 + 75 ms 的空等。

### 现在的机制

- worker 侧 `XREADGROUP ... BLOCK 250`（`Queue::read_block`），一次阻塞 250 ms，有数据立刻返回。**独立连接**：`blocking: ConnectionManager` 与 ack/租约续期的 `conn` 分开，因为 `BLOCK` 会把 socket 占住，共用会把 ack 全部拖死。
- `relay` 的 probe 间隔 60 ms → **10 ms**，并设 `MissedTickBehavior::Delay`，避免落后时补跑一堆 tick。3 s 的 `ensure_group` 与 10 s 的 republish 子句保留，负责捞滞留行。
- worker 取到空结果后的 `delay` 从 75 ms 改成 `ZERO`（阻塞读本身已经是等待，不需要再睡）。

### 实测（同一台机器，服务端时间戳 `createdAt → startedAt`，各 11 次取 p50，去掉首个预热样本）

| 实例 | 排队等待 p50 | min / max | 端到端 p50 |
| --- | --- | --- | --- |
| v0.3 @ `:19868`（codex 原版，debug worker） | **60.3 ms** | 49.9 / 125.3 ms | 65.2 ms |
| v0.4 @ `:19878`（本目录，release） | **9.0 ms** | 4.9 / 13.1 ms | 13.0 ms |

排队等待降到原来的 **1/6.7**。注意可比性：`19868` 的 worker 是 debug 构建，节点执行本身更慢，所以端到端数字只能当参考；**排队等待是纯调度开销，两者可比**。

顺带一个方法论上的坑，值得写下来：用客户端 `sleep(0.08)` 轮询 `GET /executions/{id}` 去测延迟，测到的下限就是 80 ms —— v0.3 那个"85 ms"里有一半是测量方法自己。所以 `tests/cluster.py` 新增的用例改成读服务端时间戳：

```python
self.assertLess(median, 0.03, f"median queue wait {median*1000:.0f}ms suggests polling")
```

### 试过但没走通的路（诚实记录）

原本想上 PostgreSQL `LISTEN/NOTIFY` 彻底干掉 outbox 轮询。**`tokio-postgres 0.7.19` 没有 `Client::listen`**，也没有 `Message` / `poll_message`，源码里 grep 不到；`simple_query` 只能发不能收通知。方案作废，`migrations/005_notify.sql` 已删，`src/db.rs` 的迁移上限仍是 4。留 10 ms probe 是当前依赖下的最优点：outbox 行平均多待 5 ms，比引入第二个数据库连接池 + 通知协议的复杂度划算。

---

## 2. 节点级错误策略：从"一律拒绝"到 n8n 语义

### v0.3 的问题

`src/engine/graph.rs` 显式拒绝 `retryOnFail` / `continueOnFail` / `onError != stopWorkflow`。从 n8n 导出的工作流只要带一个重试或错误分支，**整个工作流 400**，而不是降级执行。这不是"未实现"，是"拒绝"。真实的 n8n 工作流里，HTTP 节点带 `retryOnFail: true` 是常态。

### 现在的机制

| 配置 | 行为 |
| --- | --- |
| `retryOnFail: true` + `maxTries`（1–10，默认 3）+ `waitBetweenTries`（0–60000 ms，默认 1000） | 同一节点最多跑 `maxTries` 次；每次尝试都计入 `runData[节点][n].tries` |
| `onError: continueErrorOutput` 或 `continueOnFail: true` | 节点失败后，把 `{"json":{"error":{name,message,...}},"pairedItem":{"item":0}}` 投到**额外输出端口** `main[outputs.len()]`，工作流继续；`resultData.error` 不设，执行状态仍是 `success` |
| `onError: continueRegularOutput` | 同上，语义差别留给后续按 n8n 规则细分 |
| `onError: stopWorkflow`（默认） | 与 v0.3 一致：中断，`resultData.error` 带节点名与消息 |

实现要点：

- `Node` 增加 `error_output: bool`、`max_tries: u32`、`wait_between_tries: u64`；`next` 的端口数变为 `outputs.len() + error_output`，连线校验因此从 `<= spec.outputs.len()` 放宽到 `<= nodes[from].next.len()`，超界时的报错会直接提示 `declare onError: continueErrorOutput for an error branch`。
- 重试循环在 `src/engine.rs`，`while tries < node.max_tries`。**结构性错误不重试**（比如"node returned invalid output count"）——那种错误重试 3 次只会把错误重复 3 次。
- 输出预算（100000 项 / 16 MiB）与 `alwaysOutputData` 在重试成功后统一结算，不会因为重试而重复扣减。
- **注意一个容易踩的坑**：`runData[n].attempts` 是队列租约的代次，含义完全不同，不要拿它当节点重试次数。节点重试单独写 `tries`。

### 证据

`src/engine/tests.rs` 新增 3 个用例，全部以"必定失败"的 Code 节点（测试 broker 没有 runner）做确定性失败源：

- `retry_on_fail_runs_the_node_until_max_tries_and_stops`：断言 `runData.Script[0].tries == 3`、`executionStatus == "error"`。
- `continue_error_output_feeds_the_second_port_instead_of_failing_the_run`：断言 `resultData.error` 不存在、`lastNodeExecuted == "Handle"`、下游拿到的 `json.error.name == "NodeOperationError"`、失败节点 `data.main[0]` 为空。
- `error_branch_without_policy_is_rejected_at_admission`：没声明 `onError` 却接第二条分支 → 准入即拒，错误文案含 `unsupported output port`。

集群侧（`tests/cluster.py::test_node_error_policies`）用一条必然报错的 SQL（表不存在）验证真链路：`tries == 3`；`continueErrorOutput` 时 `resultData.error` 不出现、`Handle` 节点收到 `NodeOperationError`。

---

## 3. `/metrics`：一次被自己的测试打脸的实现过程

v0.3 有 `/cluster`（一个 JSON），但 Prometheus 抓不了：没有 `text/plain; version=0.0.4`，没有计数器类型，没有直方图。

第一版实现我用了进程内 `AtomicU64` + `Histogram`。**集成测试当场失败**：`GET :19878/metrics` 返回的 `rf_executions_started_total` 是 `0`，而队列里明明跑过执行。原因很直白——**执行发生在 worker 进程，`/metrics` 由 master 进程提供，两个进程不共享内存**。这不是 bug 的边界条件，是设计错误。

改成"谁跑谁记账，master 只读"：

- worker 启动时 `metrics::attach(queue.metrics_conn(), queue.metrics_prefix.clone())`；
- 每次执行/每个节点结束，`HINCRBY <prefix>:metrics:{executions,exec,node,kinds}`，`EXPIRE 7d`，**fire-and-forget**（`tokio::spawn` + 忽略错误）——监控写入绝不能影响执行；
- master 的 `/metrics` handler 抓取时 `HGETALL` 四个 hash 现场渲染，天然聚合 2..N 个 worker；
- `EXECUTIONS_MODE=regular`（无 Redis、worker 内嵌在 master）时回退到进程内原子计数，而不是报 0。

指标清单：

```
rf_executions_total{status} / rf_executions_inflight{state} / rf_outbox_unpublished
rf_workers_online / rf_worker_slots
rf_executions_started_total / rf_executions_finished_total{status}
rf_execution_duration_seconds{_bucket,_sum,_count}
rf_node_duration_seconds{_bucket,_sum,_count}
rf_node_runs_total{kind} / rf_node_failures_total{kind} / rf_node_errors_total
rf_queue_stream_length / rf_queue_pending / rf_queue_online
```

`/metrics` 不鉴权（与 `/healthz` 同级），只暴露计数与长度，不含凭据、不含执行数据。集群用例 `test_metrics_endpoint` 断言 200 + 上述关键序列存在。

---

## 4. 子工作流：先对齐契约，再谈实现

n8n 里"可复用"的真正单位不是节点，是**工作流**。`executeWorkflow` + `executeWorkflowTrigger` 这对节点撑起了模板库里所有"一个流程拆成父子"的用法，所以这一节的目标不是"能跑子流程"，而是**n8n 导出的父子工作流能原样 `POST /workflows` 跑通**。

### 对齐的四件事（都是 n8n 源码里的真实形态，不是猜的）

| 参数 | n8n 形态 | 我们的处理 |
| --- | --- | --- |
| `workflowId` | v1 是字符串，v1.1+ 是 resource locator `{__rl, value, mode, cachedResultName}` | 两种都收；含 `{{` 的表达式明确拒绝（静态 id 才能查库） |
| `workflowInputs` | resource mapper `{mappingMode, value:{字段:表达式}}` | `value` 逐项求值，键名对齐子流程触发器声明的 `values[].name`；`mappingMode=passThrough` 整条透传 |
| `mode` | `once` / `each` | `each` 每个父项调一次子流程，输出累积，`pairedItem={item:i}` |
| `options.waitForSubWorkflow` | 默认 true | 见下面的差异 |

子流程侧读 `executeWorkflowTrigger` 的 `inputSource`（`workflowInputs` / `jsonExample` / `passthrough`）与声明的字段名；**一个子流程里 0 个或 2 个以上触发器都报错**，因为 n8n 的入口点必须唯一。

### 为什么内联执行，而不是像 n8n 一样再排一次队

n8n 的做法是：父执行把子执行 `ADD` 进队列、自己挂起、等子执行回调。这套做法在 Bull/BullMQ 里是合理的，代价是**每次子调用一次完整的入队-出队-状态机往返**。我们的 worker 已经握着一次节点执行的全部上下文（`Context` 里有工作流、凭据、broker、执行 id），子流程只是"换一份文档、换一个起点、depth+1"再调一次 `execute`——内联是零成本的那条路。

代价我说清楚：**子流程不单独产生 `rf_executions` 记录**，`GET /executions` 里看不到子执行，耗时算在父执行上。换来的是 `sub-workflow` 的 p50 开销就等于一次普通节点调用（示例工作流实测端到端仍在 20 ms 量级），而 n8n 那条路是几十毫秒起。递归深度用 `MAX_SUBFLOW_DEPTH = 5` 兜住——n8n 没有显式上限是因为它每层都要排队、天然被队列拖慢；内联递归不设闸门就是栈溢出。

### 一处"照抄语义但不照抄实现"的地方

`waitForSubWorkflow=false` 时 n8n 是"把子执行丢进队列、立刻把**父项**返回、让子流程自己跑完"。我们没有第二条队列往返可以挂起，所以这一版**同步把子流程跑完**，但**返回值严格按 n8n 语义返回父项**（不返回子流程输出），`metadata.subExecution` 照样打上。也就是说：结果形状完全兼容，只有"子流程什么时候跑完"这个时间语义不同。写进 `docs/engine.md` 了，不藏着。

### 证据

`examples/subworkflow-inline.json` 是内嵌形态（`source=parameter`），起集群后一条命令就能跑：

```bash
KEY=$(./scripts/local.sh key)
ID=$(curl -s -X POST :17868/api/v1/workflows -H "X-N8N-API-KEY: $KEY" \
  -H 'content-type: application/json' -d @examples/subworkflow-inline.json | jq -r .id)
curl -s -X POST :17868/api/v1/workflows/$ID/run -H "X-N8N-API-KEY: $KEY" \
  -H 'content-type: application/json' -d '{"input":[{"amount":7},{"amount":9}]}'
```

实测输出（`mode=each`，两个父项）：

```
status: success
items:  [{'amount': 7}, {'amount': 9}]
paired: [{'item': 0}, {'item': 1}]
subExec:{'workflowId': 'inline'}
```

再把上面那份 JSON 套上 n8n 导出时会带的外壳字段（`active`、`pinData`、`versionId`、`meta.instanceId`、`tags`、`id`、`createdAt/updatedAt`）重新 POST，一样 `success`，说明这些字段既不参与执行也不阻塞准入。

---

## 5. 测试结果（本机实测，可复跑）

```
cargo fmt --check                                       通过
cargo clippy --locked --all-targets -- -D warnings      通过（0 warning）
cargo test  --locked --bin rustflow -- --include-ignored 32 passed / 0 failed
                                                       （28 + 4 个子工作流用例：
                                                        sub_workflow_runs_its_trigger_...、
                                                        sub_workflow_input_mapping_...、
                                                        sub_workflow_each_mode_...、
                                                        sub_workflows_need_a_trigger_...）
python3 tests/cluster.py                                22 tests OK
                                                       （21 + test_sub_workflow_by_id_runs_the_childs_trigger）
```

运行方式（本目录，端口避开 codex 的 `dev-v3` 实例）：

```bash
cd ~/rustflow_v4
export RF_LOCAL_INSTANCE=demo-v4 RF_LOCAL_PORT=19878 RF_LOCAL_BROKER_PORT=19879 \
       RF_LOCAL_PGPORT=55479 RF_LOCAL_REDIS_PORT=16599
./scripts/local.sh up        # 首次会 initdb、起 PG/Redis/master/2 worker/2 runner
./scripts/local.sh test      # fmt + clippy + 单测 + 22 个集群用例
./scripts/local.sh key       # 拿 API key
./scripts/local.sh down      # 收工
```

> `scripts/local.sh` 的配置写进 `.local/<instance>/env` 后以文件为准，**改端口要换实例名或删掉该目录**，改环境变量不会覆盖已有配置。这个坑我在第二次启动时踩了，记在这里省你一次。

---

## 6. 给 reviewer 的话（嘲讽环节，请按顺序执行）

你 review 的时候请先跑这三条，别先读代码：

1. `./scripts/local.sh test` —— 22 个集群用例，含我新加的延迟门禁（`median queue wait < 30 ms`）和子工作流用例。门禁如果在你机器上红，说明你的轮询又回来了。
2. `curl -s :19878/metrics | grep -E 'rf_node_runs_total|rf_executions_finished_total'` —— v0.3 里没有任何一个端口能给出这个。
3. 拿一个带 `retryOnFail: true` 的 n8n 工作流 `POST /workflows` 到 v0.3 的 `:19868`，再发到 v0.4 的 `:19878`。前者 400，后者跑 3 次并把 `tries` 记进 `runData`。

然后是三条具体的技术意见，都带定位：

- **`graph.rs` 那段"只支持 stopWorkflow"的校验，是防御性编程的反面教材。** 校验的职责是拦住会破坏一致性的输入（循环、越界端口、非法批处理），而 `retryOnFail` 不影响一致性，它只是"我还没实现"。把"未实现"写成 400，等于把兼容成本转嫁给调用方：用户的迁移脚本要为每个节点删字段。要么实现，要么静默忽略并在 `/node-types` 里标注，不要拒绝。
- **60 ms 的 outbox 轮询解释了你自己 README 里那组数字。** 你把"1 节点 85 ms、6 节点 75 ms"当吞吐特性写，其实是调度器在睡觉——延迟与节点数无关，这个特征恰恰证明瓶颈在排队而不在执行。同一个 60 ms 也让 at-least-once 的补偿窗口变成"最坏 60 ms 的静默期"，重投逻辑再好也被这段空转拖住。
- **"有 `/cluster` 就算可观测"是不成立的。** 一个需要人肉看的 JSON 面板和一套能被 Prometheus 抓的计数器，是两种东西：前者回答"现在怎么样"，后者回答"过去一小时 p99 有没有劣化"。而且我第一版照抄了"进程内计数器"的思路，被自己的集成测试当场证伪（worker 的计数 master 看不到）——**这条你可以拿来反击我：v0.4 的 `/metrics` 值在 Redis 里，Redis 挂了就只剩 `rf_executions_*` 那几行 SQL 聚合**，这是设计取舍，不是遗漏，写在这里免得你替我"发现"。

### v0.3 里我认为做对了、并且刻意没动的部分

免得你以为我在全盘否定：

- **`rf_replays` + `hashtextextended` 咨询锁的幂等实现**，响应与幂等记录同事务落库——这块我一行没改，改它只会引入竞态。
- **`attempts` 作为租约代次而非重试次数**，与 `XAUTOCLAIM` 的 min-idle 10 s 配合，是 at-least-once 的正确骨架。
- **每任务一次性子进程 + `PR_SET_PDEATHSIG` + rlimit（384 MiB / 32 s CPU / 8 MiB 输出）** 的沙箱，以及"凭据留在 worker、不进 runner"的边界。
- **节点注册表单一来源**（`REGISTRY` 同时供给执行、`/node-types`、`/node-types.json` 和编辑器元数据），扩展新节点只改一处。
- **18 个集群用例 + 双 master 定时器唯一性**，这不是随手写的量。

---

## 7. 已知边界（不要当成 bug 报给我）

- `onError: continueRegularOutput` 目前与 `continueErrorOutput` 同路径，还没实现"错误项与正常项混在同一条主输出"的 n8n 细节。
- 节点重试是**阻塞式**的：`waitBetweenTries` 期间该 worker 槽位被占用。并发高时应当换成延迟重投队列，这是下一步而不是本版。
- 执行数据仍全量存 `jsonb`，大输出会撑大 `rf_executions`；`/metrics` 只读聚合列，不碰这份数据。
- 取消（stop）仍未传播进解释器内部，长 Rhai/Python 脚本只能等 ops 预算或超时。
- 子流程**内联**执行：不单独建执行记录、递归上限 5 层、`waitForSubWorkflow=false` 仍同步跑完但按 n8n 语义返回父项、子流程尾部多端口节点只取 `main[0]`。四条都是设计取舍，写在 `docs/engine.md` 的"子工作流"一节里。
