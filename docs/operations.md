# 集群设计和运维

## 对照 n8n

架构依据 [n8n 队列模式](https://docs.n8n.io/hosting/scaling/queue-mode/) 和 [Task runners](https://docs.n8n.io/hosting/configuration/task-runners/)。RustFlow 默认 queue 模式下所有工作流均使用队列，包括手动运行。master 不编排业务流程。每个 worker 内置任务代理，外部 Rust runner 通过 WebSocket 主动接入。

| 职责 | n8n | RustFlow 0.2 |
| --- | --- | --- |
| 主服务 | Main 负责 API、编辑器、定时、Webhook | master 提供中文编辑器、公开 API 子集、版本和触发器 |
| 排队和通知 | Redis 队列传递执行 ID 并通知完成 | Redis Streams 消费组，Pub/Sub 通知完成 |
| 数据库 | 保存执行数据和工作流 | PostgreSQL 存版本快照、加密凭据、投递状态、租约、节点结果 |
| 执行器 | worker 取出 ID 并编排节点 | Rust worker 认领执行、调度分支、绑定参数、续租并写回结果 |
| 任务代理 | 实例提供 broker，节点作为 requester | 每个 worker 提供独立 broker，Code 节点发出类型化任务 |
| 任务进程 | 外部 runner 主要用于 Code 节点，队列模式下每个 worker 配套 runner | Rust runner 启动临时子进程执行 JavaScript、Python、Rhai |
| 内部协议 | Bull 和官方 runner 线协议 | Redis Streams 和版本化 Rust 任务协议，整组使用同一 RustFlow 版本 |

```mermaid
flowchart LR
    UI[浏览器或 API 客户端] --> M[Master A / B]
    M -->|执行快照与投递状态| P[(PostgreSQL 元数据库)]
    M -->|XADD 执行 ID 与代次| R[(Redis Streams)]
    R -->|消费组 workers| W1[Worker 1 + Broker]
    R --> W2[Worker 2 + Broker]
    W1 <-->|任务与结果| T1[Task Runner 1]
    W2 <-->|任务与结果| T2[Task Runner 2]
    W1 --> D[(业务 PostgreSQL 或 MySQL)]
    W2 --> D
    W1 <-->|快照、租约与执行结果| P
    W2 <--> P
    W1 -->|XACK 与完成事件| R
    W2 --> R
    R -->|Pub/Sub| M
```

## 单机与队列两种模式

默认 `EXECUTIONS_MODE=queue`。使用单机模式时只启动下方命令，提供 DATABASE_URL、N8N_ENCRYPTION_KEY、N8N_API_KEY。无需 Redis，也无需单独的 worker。内置 worker 通过 PostgreSQL 的 FOR UPDATE SKIP LOCKED 领取任务，继承同一套尝试次数、取消和过期恢复机制。不要让两种模式同时消费一个元数据库。

```bash
EXECUTIONS_MODE=regular rustflow main --bind 127.0.0.1:20868 --concurrency 4
```

单机模式如需 Code，给 main 与独立 task-runner 设置同一 N8N_RUNNERS_AUTH_TOKEN，按下文启动 Runner。缺少该变量或配置 N8N_RUNNERS_ENABLED=false 时仅关闭脚本能力。可通过 /api/v1/cluster 的 mode 字段检查当前模式。单机下 Redis 统计的 backend 为 postgres。

从 0.2 升级前先停收请求，排空执行并备份元数据库与密钥。停用旧进程再执行新版本 migrate。迁移 004 为旧凭据补充 postgres 类型。协议版本已升级到 2，worker 与 runner 须一起更新。回退老版本需要恢复备份。使用独立的 v4.sh 体验无需迁移旧库。

## 部署和扩容

[本地脚本](../scripts/local.sh) 和 [Compose](../compose.yaml) 已包含各自的配置。直接部署二进制时，先准备空的 PostgreSQL 元数据库、专属数据库用户及 Redis 7.4。以下命令在同一台机器的不同终端执行，远端部署时各进程由服务管理器分别注入必要的环境变量。

```bash
# 首次生成一次，各实例从同一秘密管理服务获取对应值
openssl rand -hex 32

# 先配置 master 和 worker 共享的 DATABASE_URL、N8N_ENCRYPTION_KEY 和 Redis 连接
rustflow migrate
# master 另需 N8N_API_KEY，建议启用 RUSTFLOW_WEBHOOK_KEY
rustflow master --bind 127.0.0.1:17868
# 下面两个进程配置相同的 N8N_RUNNERS_AUTH_TOKEN
rustflow worker --id worker-a --broker-port 17869 --concurrency 4
rustflow task-runner --id runner-a --broker-uri http://127.0.0.1:17869 --concurrency 4
```

| 进程 | 环境变量 | 说明 |
| --- | --- | --- |
| master、worker、migrate、prune | DATABASE_URL | 元数据库连接 URI。公网或跨主机用 sslmode=require 和可校验的证书 |
| 同上 | N8N_ENCRYPTION_KEY | 64 个十六进制字符，首次启动绑定元数据库，密钥不匹配拒绝启动 |
| master、worker | REDIS_URL 或 QUEUE_BULL_REDIS_HOST、PORT、USERNAME、PASSWORD、DB | URI 优先，分字段时各项都带 QUEUE_BULL_REDIS_ 前缀，默认 127.0.0.1、6379、DB 0。使用隔离的受信网络 |
| master、worker | QUEUE_BULL_PREFIX | 默认 rustflow。同一部署必须相同。流名称还包含元数据库中的队列 UUID |
| master | N8N_API_KEY、RUSTFLOW_WEBHOOK_KEY | 管理和 Webhook 分开认证，各至少 16 个可见 ASCII 字符。管理密钥必填 |
| master | RUSTFLOW_BIND、RUSTFLOW_WEBHOOK_TIMEOUT | 默认 127.0.0.1:17868、30 秒 |
| worker | RUSTFLOW_WORKER_ID、RUSTFLOW_CONCURRENCY、RUSTFLOW_LEASE_SECONDS | ID 默认随机，需集群内唯一。默认并发 4、租约 30 秒，最短 6 秒 |
| worker 或单机 main | RUSTFLOW_HTTP_ORIGINS | HTTP 出站白名单，多个来源用逗号隔开，默认关闭 |
| worker | N8N_RUNNERS_BROKER_LISTEN_ADDRESS、N8N_RUNNERS_BROKER_PORT | 默认 127.0.0.1 和 17869。只对配套 runner 开放 |
| worker、runner | N8N_RUNNERS_AUTH_TOKEN、N8N_RUNNERS_TASK_TIMEOUT | 每对共享至少 24 个可见 ASCII 字符。默认等候槽位和处理单任务各限 120 秒 |
| task-runner | N8N_RUNNERS_TASK_BROKER_URI、RUSTFLOW_RUNNER_ID、N8N_RUNNERS_MAX_CONCURRENCY | 默认 http://127.0.0.1:17869、随机 ID、4 个槽位 |
| 所有进程 | RUST_LOG | 默认 rustflow=info |

- **增加执行能力**。在另一台机器上启动一对 worker 和 task-runner，连接相同元数据库和 Redis。每个 runner 的一个槽位占一个长连接，每次处理一个任务。多个 runner 可连接同一个 broker。脚本的实际并行上限取 worker 并发和可用任务槽数的较小者。Worker 启动后即可执行普通任务。
- **增加 master**。复制 master，使用相同密钥，前置负载均衡。各 master 通过 PostgreSQL 锁协调发布、定时器和投递。每次定时投递连同下次时间一起提交。相同 Webhook 方法和路径只能注册一次。无需会话粘连。
- **Kubernetes**。一个 worker Pod 包含 worker 和 task-runner 两个容器，通过回环地址连接。只给 worker 注入元数据库、Redis 和加密密钥。只将 master 的服务端口接到 Ingress。扩容时增加整个 Pod 副本数。Compose 是单机示例，Redis 和 PostgreSQL 各一个实例，生产高可用需另配存储服务。
- **隔离**。执行节点可运行授权范围内的任意 SQL。业务库连接由 worker 建立，Code 任务只发送脚本、输入项、工作流 ID、名称和执行 ID。上游 SQL 的输出会作为输入项传递，注意裁剪敏感列。只对可信 runner 开放 WebSocket。HTTP 对应明文 ws，跨主机请在私有网络使用 TLS 代理与 wss 入口。runner 无需访问元数据库或 Redis，建议网络策略只允许访问 broker。业务用户只授予必要表权限。Web UI 和 API 放在 HTTPS 网关后，限制来源和速率。

## 故障语义

1. master 先提交执行记录及输入，状态为 new。投递器读取未投递的记录，把执行 ID 和代次放入 Redis。Redis 故障时已启动的 master 可以保留新任务。启动新进程要求 Redis 可连接。投递阶段只协调投递者，无需跨网络持有执行记录行锁。
2. worker 用 XREADGROUP 领取消息，凭快照 ID、代次和状态做条件更新。重复消息只有一个能获得执行权。工作流运行期间每秒续租和检查取消。没有 runner 时 Code 会返回明确错误，其他节点仍可处理。正常结果先写入 PostgreSQL，再在 Redis 确认、删除消息并通知 master。同步 Webhook 等待完成通知，漏掉通知时会回查数据库。
3. worker 失联后其他在线 worker 回收过期租约。旧 worker 的结果无法覆盖新尝试。连续 3 次失联后终态为 crashed。XAUTOCLAIM 处理已领取但没有完成认领或确认的遗留消息。每约 10 秒复查仍处于 new 的已投递记录，恢复 Redis 丢失的消息。
4. 默认配置下，SQL 报错、超时或 runner 在任务执行期间掉线，流程进入 error，避免自动重复不确定的写入。runner 自动重连。取消 Code 会断开当前槽位并终止脚本进程，取消 SQL 时 worker 尽力中断查询。排队时取消的旧消息可能暂留 Redis，消费时会被丢弃。
5. **至少一次交付**。worker 可能在业务提交之后、结果落库之前退出。接管时从起点重跑。用独立事件 ID、唯一约束和幂等 SQL 保护每个写节点。跨节点没有统一事务，手动 retry 会生成新的执行 ID。

## 日常检查

- master 的 `/healthz` 检查存活，`/healthz/readiness` 检查元数据库和 Redis。worker 的 broker 同样提供这两个路径，就绪检查反映任务类型是否全部接入。管理 API 的 `/cluster` 与集群页面显示 Redis 待确认数、未投递数、worker 心跳、runner 能力和槽位。
- 本机日志位于 `.local/demo-v4/`（v4.sh），按 master、worker、runner 分文件。先看 queue.outbox 是否增长，再检查 redis.online、workers[].runners 和槽位占用。执行详情的 workerId 与 attempts 可用于关联日志。
- 流程默认 300 秒超时，settings.executionTimeout 可设 1 至 3600。worker 收到 SIGTERM 后停止接新任务，待现有任务结束后关闭。滚动升级时先排空 worker 再停配套 runner。
- 使用 `rustflow prune --days 30` 删除超过 30 天的终态执行。按需定期执行。备份元数据库和加密密钥，业务数据库另行备份。执行快照和结果可能有业务敏感数据，凭据单独加密并不覆盖所有执行数据。

## 0.4.1 候选版

每个队列模式 master 额外使用一个 PostgreSQL 会话监听 `rustflow_outbox`。事务提交时发送空通知，唤醒投递器。连接池代理需要支持会话级 LISTEN。断开时每 2 秒尝试重连。即使收不到通知也每 500 毫秒扫描一次。已投递但仍未领取的记录仍遵循约 10 秒的补投规则。通知中没有任务内容。

`rf_executions_total` 表示当前保留的记录数，按状态统计，删除执行会使数值下降。计算处理速率请使用 `rf_executions_finished_total`。开始计数按尝试累计，最终完成计数只在成功写回执行结果时增加。Redis 汇总的性能指标为尽力写入，故障恢复后可能丢失，不用于计费。

启用节点重试、错误分支或子工作流前请核实写入幂等性。某个子节点的写入成功后，下一个节点的错误仍可能触发整段子工作流重试。
