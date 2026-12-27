# RustFlow

**用 Rust 写的数据库工作流引擎，对外按 n8n 的公共 API 说话。**

把「读库 → 计算 → 写库 → 调接口」这类重复劳动画成一张图，然后定时跑、Webhook 触发跑、或者被别的系统用一次 HTTP 调用跑起来。
一个二进制同时扮演控制面、执行面和脚本沙箱，只依赖 PostgreSQL 和 Redis 两样东西。
工作流 JSON 与 n8n 同构——n8n 导出文件可以直接预览、导入、运行。

| | |
|---|---|
| 版本 | **0.8.3**（[0.8.3 修复记录](docs/fixes-0.8.3.md)） |
| 运行时 | Rust（`rust-toolchain.toml` 固定）+ tokio 多线程 |
| 存储 | PostgreSQL 16（元数据）、Redis 7（Streams 队列） |
| 对外接口 | 25 条 REST 路径 / 32 个操作，OpenAPI 3.0 契约 |
| 节点 | 22 种：触发器、数据库、数据处理、转换、控制流、子流程 |
| 门禁 | rustfmt + clippy `-D warnings` + 101 项 Rust 测试（含真库 105 项）+ 27 项集群黑盒测试 |

![在画布中为订单配置两个条件分支](ui/editor.png)

## 为什么又造一个轮子

因为它想解决的三件事，现有方案各缺一块：

- **延迟**：编排一次 SQL 的排队开销应该是个位数毫秒，而不是让用户在页面上等一次刷新。同机实测，一次「提交 → 排队 → 执行 → 落库」的端到端 P50 从 60 ms 量级降到 6–8 ms。
- **部署**：不想为一条数据管道拉 Node 运行时、npm 依赖树和一堆 sidecar。这里是 1 个静态二进制 × 3 种角色，加两个有成熟运维方案的基础设施。
- **SQL 安全**：SQL 正文里永远只有 `$1`、`$2` 占位符，值走独立参数通道绑定，不拼字符串；用户脚本跑在独立进程的沙箱里，不碰主进程内存。

## 能力

| 能力 | 说明 |
| --- | --- |
| **n8n 公共 API 兼容** | 工作流、凭据、执行记录都按 n8n 的请求/响应形状收发；`X-N8N-API-KEY` 鉴权；导出的工作流 JSON 可直接 POST 上来跑 |
| **22 种节点** | 触发 `manualTrigger` `webhook` `scheduleTrigger`；数据库 `postgres` `mySql`；处理 `set` `code` `httpRequest`；转换 `filter` `sort` `aggregate` `limit` `removeDuplicates` `splitOut`；控制流 `if` `switch` `merge` `wait` `stopAndError` `noOp`；子流程 `executeWorkflow` `executeWorkflowTrigger` |
| **参数化 SQL** | `$1/$2` 占位符 + `options.queryReplacement` 绑定；支持批量、事务批处理；只接受静态 SQL 正文 |
| **表达式引擎** | 自研文法：算术、比较、三元、`??`、可选链 `?.`、下标、展开 `[...a, x]` / `{...a, k}`、箭头函数与集合方法（含 `slice` `concat` `sort` `reverse` `flat`）、`$if()`（惰性）、`$jmespath()`（JMESPath 子集，18 个函数）、`$now`（含 `setZone` / `zone` / `toFormat(pattern, zone)`）/ `$today` / `$items()` / `$env`、方法白名单、跨节点 `$node["X"]`、模板插值；`=` 前缀是表达式、`{{ }}` 可省略（`=$json.name` 与 `={{ $json.name }}` 等价，n8n 同语义）；缺失字段直接报错（带路径），不再静默写 NULL。不是 JS 运行时，语法的边界写在[表达式语言](docs/expressions.md)里，前端准入即校验（400 带精确原因），不等到运行时才炸 |
| **节点级错误策略** | `onError`（停止 / 继续常规输出 / 继续错误输出）、`continueOnFail`、`retryOnFail` + `maxTries` + `waitBetweenTries`，端口语义与 n8n 一致 |
| **子工作流** | `executeWorkflow` 支持按 ID 或内嵌参数调用，`executeWorkflowTrigger` 接收父流程输入，递归上限 5 层 |
| **数据溯源** | 引擎按 n8n 的 `pairedItem` 语义在节点间对齐数据，多分支、多输入、一对多展开时不会串行；歧义时明确报错而不是猜 |
| **脚本沙箱** | Code 节点支持 QuickJS（进程内）、Python（独立进程 + seccomp）、Rhai（进程内），独立 Task Runner 通过 WebSocket 领取任务，与编排进程隔离 |
| **可观测** | `/healthz`、`/healthz/readiness`、`/cluster`（worker / runner / 槽位 / 队列深度）、Prometheus `/metrics`（4 个指标：执行耗时、节点耗时、节点执行数、节点失败数） |
| **导入预览** | `POST /workflows/import/preview`：把 n8n 导出文件只读换算成当前版本（升级旧版 Set / If、剥只读字段、移便签、校验触发器），返回错误与告警，**不落库** |

## 架构

三个角色，一套代码，靠子命令切换：

```text
   编辑器 / curl / CI / 上游系统
              │  REST（X-N8N-API-KEY）
              ▼
   ┌──────────────────────────────┐
   │ Master —— 控制平面            │  axum：工作流增删改查、版本与发布、
   │                              │  凭据加解密、执行调度、Webhook 入口
   └──────┬────────────────┬──────┘
          │ 事务写入        │ XADD 执行 ID（同事务内的 outbox）
          ▼                ▼
   ┌──────────────┐  ┌──────────────────┐
   │ PostgreSQL 16│  │ Redis 7 Streams  │
   │ 元数据库      │  │ 消费组 + 租约      │
   │ outbox 通知表 │  │ PEL 负责重投       │
   └──────┬───────┘  └────────┬─────────┘
          │ LISTEN/NOTIFY     │ XREADGROUP BLOCK 250（常驻连接，不轮询）
          │ （500 ms 兜底扫）  │
          ▼                   ▼
   ┌──────────────────────────────────┐
   │ Worker —— 数据平面 × N            │  DAG 拓扑调度、表达式求值、配对溯源、
   │                                  │  错误策略、子流程内联、租约续期
   └──────┬──────────────────┬────────┘
          │ 直连业务库         │ WebSocket 任务协议（认证令牌）
          ▼                  ▼
   ┌──────────────┐  ┌──────────────────────┐
   │ 业务数据库     │  │ Task Runner × N      │
   │ PostgreSQL    │  │ QuickJS / Python /   │
   │ MySQL         │  │ Rhai 沙箱，可水平扩   │
   └──────────────┘  └──────────────────────┘
```

设计取舍，逐条对应到代码：

- **控制面与数据面分离**。Master 不执行任何节点，只做校验、版本、调度和状态机；节点执行全部在 Worker。扩容 Worker，Master 不动。
- **队列用 Redis Streams，不用轮询**。消费组 `XREADGROUP BLOCK 250` 常驻阻塞读，空闲时零请求；未确认消息留在 PEL，Worker 掉线后由租约超时回收重投（至少一次交付）。
- **元数据与队列事务一致靠 outbox**。执行记录与待投递消息在同一事务里落库，Master 用 `LISTEN/NOTIFY` 唤醒（专用连接，另加 500 ms 兜底扫描），不靠每 10 ms 轮询数据库。
- **数据库连接串不外泄**。凭据用 XChaCha20-Poly1305 加密存储，只在执行瞬间解密进内存；返回给 API 的永远是脱敏结构。
- **脚本与编排隔离**。Code 节点不在 Worker 进程里跑，交给独立 Runner；Runner 只是执行器，拿不到元数据库连接。
- **一处定义，三处消费**。节点目录、默认参数、端口数量都在后端注册表里，前端菜单、OpenAPI 校验、导入预览共用同一份定义。

## 一次执行的生命周期

1. `POST /workflows/{id}/run`（或 Webhook、Cron 触发）进入 Master，校验输入、写入 `execution` 记录并发布投递事件。
2. 同一事务写 outbox，`pg_notify` 唤醒 Master 的专用 `LISTEN` 会话，Master 把执行 ID `XADD` 进 Redis Stream。
3. Worker 阻塞读取到任务，`claim` 执行行（写租约与 owner），按 `connections` 建图、做拓扑排序与环检测。
4. 每次节点入队前检查所有上游是否完成；多输入节点等齐再执行，输入按端口归并。
5. 节点参数在准入期已编译成模板；执行期只做变量替换与绑定，SQL 走参数通道，HTTP 走独立超时与来源白名单。
6. 节点产出写回执行上下文，按 `pairedItem` 维护数据溯源；失败按 `onError` / `retryOnFail` 决定走错误端口、重试还是中止。
7. `executeWorkflow` 节点把子流程内联执行（读最新保存版本，递归计数），输入映射支持显式映射与整批透传。
8. 执行结束写 `resultData.runData`（每个节点、每个端口的输出），状态落到 `success` / `error` / `canceled`，`XACK` 消息。
9. 查询侧 `GET /executions/{id}?includeData=true` 一次拿全量结果；`/metrics` 增加计数与耗时直方图。

## 性能

同机（WSL2 / Ubuntu、本机 PostgreSQL 16 + Redis 7.4、release 构建），单实例、单 worker，`tests/queue_latency.py` 每轮 60 个样本，测「提交接口 → 执行落库完成」的端到端延迟：

| 版本 | P50 | P95 |
| --- | ---: | ---: |
| 0.3（轮询 + 10 ms 扫描） | 56.97 – 60.73 ms | 125.35 – 129.43 ms |
| 0.4（阻塞读 + 独立连接） | 8.74 – 9.96 ms | 14.12 – 15.29 ms |
| 0.4.1-rc.1（+ `LISTEN/NOTIFY` 唤醒） | 6.03 – 6.12 ms | 8.38 – 10.14 ms |
| **0.5.0**（0.5 轮实测，同机另有 2 个实例在线） | 7.78 – 8.38 ms | 14.05 – 14.24 ms |
| **0.6.0**（表达式改造后复测，同机干扰相同） | 7.89 ms | 13.94 ms |
| **0.7.0**（HTTP 重写 + 分页后复测） | 7.95 ms | 15.08 ms |

0.5 的 P95 比 rc.1 高一档，是本轮测量时同机还有两个别的实例在跑、负载不均导致的；P50 仍在 8 ms 以内。0.6.0 只动表达式和 HTTP 节点的准入/取值，0.7.0 加了 HTTP 参数面与分页循环，两者都没碰调度路径，复测落在同一区间。方法、原始数据和干扰说明都在[评审和验证记录](docs/verification.md)。

## 快速开始

本机（Linux / WSL，需要 Rustup、PostgreSQL 16 与 Redis 7.4 客户端工具、Python 3）：

```bash
git clone git@github.com:YuhuWang2002/rustworkflow.git && cd rustworkflow
./scripts/v4.sh up        # 建隔离库、生成随机密钥、起 1 master + 2 worker + 2 runner、跑示例
./scripts/v4.sh showcase  # 一次跑完三条示例工作流
./scripts/v4.sh key       # 拿 API Key
```

打开 <http://127.0.0.1:20868>，点右上角「连接 Master」粘贴密钥，进「工作流」打开 **RustFlow Demo** 直接执行。
示例链路是「参数化 SELECT → INSERT … ON CONFLICT → 回读校验」，主键相同会更新，不是只读演示。

Docker Compose（7 个服务：Redis、PostgreSQL、master、2 对 worker / runner）：

```bash
./scripts/compose-env.sh
docker compose up -d --build
grep '^N8N_API_KEY=' .env    # 入口 http://127.0.0.1:20878
```

用 API 跑一次，不需要打开浏览器：

```bash
api=http://127.0.0.1:20868/api/v1
key=$(./scripts/v4.sh key)
id=$(curl --noproxy '*' -fsS -H "X-N8N-API-KEY: $key" "$api/workflows?name=RustFlow%20Demo" \
     | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][0]["id"])')
job=$(curl --noproxy '*' -fsS -H "X-N8N-API-KEY: $key" -H 'Content-Type: application/json' \
     -d '{"input":{"event_id":"A-104","message":"已送达"}}' "$api/workflows/$id/run" \
     | python3 -c 'import json,sys; print(json.load(sys.stdin)["executionId"])')
curl --noproxy '*' -fsS -H "X-N8N-API-KEY: $key" "$api/executions/$job?includeData=true" | python3 -m json.tool
```

一次跑完全部门禁：`./scripts/v4.sh test`（格式检查 + Clippy `-D warnings` + Rust 单测 + 双 master 双 worker 集群测试）。

## 节点

![节点选择器](ui/catalog.png)

| 分类 | 节点 | 说明 |
| --- | --- | --- |
| 触发 | `manualTrigger` / `webhook` / `scheduleTrigger` | 手动、HTTP 回调、Cron 表达式；Webhook 用独立密钥 `X-RustFlow-Webhook-Key`，只对已发布版本生效 |
| 数据 | `postgres` / `mySql` | `executeQuery` 为主，参数化绑定、批量、多语句事务 |
| 处理 | `set` / `code` | 字段赋值与改写；Code 支持 QuickJS / Python / Rhai 三种语言 |
| 转换 | `filter` / `sort` / `aggregate` / `limit` / `removeDuplicates` / `splitOut` | n8n Transform 六件套：条件过滤（与 `if` 同一套 v2 条件文法）、多字段排序、聚合、限量、去重（全量/连续）、按数组或对象键值拆分；参数形状与 n8n 导出一致 |
| 控制流 | `if` / `switch` / `merge` / `wait` / `stopAndError` / `noOp` | 条件分流（真/假端口）、多路分支（规则数即端口数，支持 fallback）、多输入合并（`append` / `chooseBranch` / `combine`：按字段、按位置、笛卡尔积，五种 `joinMode` + `outputDataFrom` + 多匹配策略 + 冲突解决，等齐所有输入再执行）、阻塞等待（上限 30 秒，`amount` 支持表达式）、按指定错误信息终止、占位节点。逐参数对照见 [docs/nodes-flow.md](docs/nodes-flow.md) |
| 子流程 | `executeWorkflow` / `executeWorkflowTrigger` | 内联调用子流程，或作为子流程入口接收父输入 |
| 出站 | `httpRequest` | 需要配置 `RUSTFLOW_HTTP_ORIGINS` 白名单；URL 可静态或 `=https://api/jobs/{{ $json.id }}`；支持查询参数、自定义头、Basic / Header / Query 三种凭据、json / raw / form 请求体、`neverError`、text 响应，以及 `responseContainsNextURL` 分页（`$response` + `nextURL`，单 item 最多 20 页，每跳 origin 单独校验） |

新增一种节点只需要动三个地方——在 `src/engine/nodes/` 加执行器、在注册表登记参数与端口、在 OpenAPI 补类型枚举，前端菜单自动出现。完整步骤见[引擎与扩展](docs/engine.md)。

## 兼容边界

诚实地说清楚「能直接用」和「需要改」的界线：

| 维度 | 现状 |
| --- | --- |
| n8n 公共 API | 工作流 / 凭据 / 执行记录 / 节点目录 / 集群状态，25 条路径 32 个操作 |
| n8n 工作流 JSON | 可导入；旧版 `Set`、`If` 自动升级；未知节点在导入预览里报错，不静默丢弃 |
| 表达式 | 自研子集：`$now`（含时区）/ `$today` / `$items()` / `$env`（白名单）/ `$if()` / `$jmespath()`（子集，无 `&expr`）/ 箭头函数与 `map` `filter` `find` `some` `every` `reduce` `slice` `concat` `sort` `reverse` `flat` / 数组与对象展开；HTTP URL 与分页 `nextURL` 可插值；**缺失字段报错而不是绑 NULL**，显式 `null` 仍为 NULL，`??` / `?.` 兜底 |
| HTTP 节点 | 参数面按 n8n v4.2 实现常用子集；`paginationMode=updateAParameterInEachRequest` 与 `receiveSpecificStatusCodes` 未实现，保存时显式报错 |
| 队列协议 | 自有实现（Redis Streams + 自定义任务协议），**不能**与 n8n 的 Bull 队列或官方 Runner 混跑 |
| 未覆盖 | n8n 私有编辑器 API、用户与项目级权限、`AI Agent` / `splitInBatches`（分批循环）/ `errorTrigger`（执行失败触发器）等进阶节点；`wait` 只做阻塞 ≤ 30 秒，更长的等待需要调度器唤醒 |
| 交付语义 | 至少一次：业务库提交与队列确认分开，写入请自带唯一业务键；一个节点的事务不回滚别人已提交的写入 |

## 代码地图

```text
src/
├── main.rs              # 角色子命令：master / worker / task-runner
├── api/                 # 控制平面：工作流、凭据、执行、Webhook、OpenAPI
│   └── import.rs        #   导入预览（863 行）：换算、校验、告警，不落库
├── engine/              # 数据平面：建图、调度、节点执行
│   ├── params/expr.rs   #   表达式解析与求值（2296 行，11 级优先级、箭头函数、日期与环境变量）
│   ├── params/jmespath.rs #   JMESPath 子集（935 行，投影 / 过滤 / 管道 / 18 个函数）
│   ├── params.rs        #   参数编译（572 行）：准入期编译成模板，执行期只绑定
│   ├── lineage.rs       #   配对溯源（481 行）
│   └── nodes/           #   12 个节点的执行器，含 http.rs 分页与 subflow.rs 子流程内联
├── tasks/               # Task Runner：任务协议、沙箱、三种语言运行时
├── queue.rs             # 消费组、租约、重投
├── stream.rs            # Redis Streams 封装
└── metrics.rs           # Prometheus 指标（383 行）

ui/                      # 前端：HTML + 原生 JS，零构建，编译期嵌入二进制
```

| 指标 | 数值 |
| --- | --- |
| Rust 源码 | 13,951 行 / 37 个文件 |
| 测试代码 | 1,256 行（`tests/*.py`，27 项集群黑盒用例；另有 72 项 Rust 单测） |
| 前端 | 1,611 行（零构建，产物内嵌） |
| 文档 | 2,049 行（6 篇 Markdown + OpenAPI 契约，均在 `docs/`） |

## 文档

| 文档 | 内容 |
| --- | --- |
| [引擎与扩展](docs/engine.md) | 节点参数、端口、错误策略、新增节点步骤 |
| [表达式语言](docs/expressions.md) | 语法、优先级、内置变量、方法白名单、与 n8n 的差异表 |
| [接口兼容](docs/api.md) | API 覆盖范围、导入换算流程、边界 |
| [SQL 节点](docs/sql.md) | 占位符、批量、事务、PostgreSQL 与 MySQL 差异 |
| [集群与运维](docs/operations.md) | 部署拓扑、扩容、故障恢复、密钥治理 |
| [评审和验证](docs/verification.md) | 三轮同机测量、缺陷台账、测试与故障演练记录 |
| [OpenAPI 契约](docs/openapi.yaml) | 可直接导入 Postman / Apifox |
| [节点规划](NODE-ROADMAP.md) | 按 n8n 模板普查得出的节点补齐优先级 |
| [改进记录](IMPROVEMENTS.md) | 0.4 那轮的改造过程与实测（历史归档） |

可直接导入的示例工作流：[manual.json](examples/manual.json)、[read-calc-write.json](examples/read-calc-write.json)（读库 → 计算 → 写库闭环）、[branch-code.json](examples/branch-code.json)（Code + IF 分流）、[subworkflow-inline.json](examples/subworkflow-inline.json)（自包含子流程）。

## 路线图

节点不是越多越好：对 n8n.io 全部 10,957 个公开模板的普查显示，1,064 种节点类型里前 10 种占了 49.5% 的节点实例、前 20 种占 65.2%，其余 1,044 种共享 34.8%。补齐顺序按这个分布排，不按节点编号排，详见[节点规划](NODE-ROADMAP.md)。

- 子流程按执行 ID 持久化父子关系，固定版本，支持异步与取消传播。
- 补齐 `Merge`、`Loop`、`Switch`、`Wait` 等控制流节点，向 n8n 节点库的常用子集靠拢。
- 表达式继续向 n8n 靠：JMESPath 补齐 `&expr`（`sort_by` / `max_by` / `min_by`）与多选哈希、`$vars`、对象 `.length`。
- HTTP 分页补齐 `updateAParameterInEachRequest` 与按状态码结束；`multipart` / `binaryData` 请求体。
- 用 n8n 模板抽样做准入通过率基线，把「兼容到什么程度」变成可持续测量的数字。
- 多机长时间压测与重复写入演练，出正式的交付语义说明。

---

内部项目，未附带开源许可证。使用前请联系维护者。
