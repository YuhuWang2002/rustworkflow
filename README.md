# RustFlow 0.5.0

0.5 在 0.4 基础上合入三块改造：**表达式语言**（算术、方法调用、三元、`??`、跨节点 `$node[]`，见[表达式语言](docs/expressions.md)）、**导入预览接口**（`POST /workflows/import/preview`，只读换算 n8n 导出文件）、**投递改为 PostgreSQL 通知唤醒**（另有 500 毫秒兜底扫描），并修掉 0.4 的若干缺陷。变更明细与实测数据见[评审和验证记录](docs/verification.md)。

Rust 实现的 SQL 工作流服务。用中文编辑器拖拽连线，或用 n8n 公共 API 的请求格式创建、发布和执行工作流。master 接收请求和调度，Redis Streams 分发执行 ID，worker 编排流程并直接执行 SQL、HTTP 和数据处理，独立的 Rust Task Runner 执行用户脚本。PostgreSQL 保存工作流、凭据和运行记录。前端打包进同一个二进制文件。

[IMPROVEMENTS.md](IMPROVEMENTS.md) 是 0.4 的历史记录。

![在画布中为订单配置两个条件分支](ui/editor.png)

## 本机快速体验

本工作区已编译 release 版本，准备了仅监听本机的 PostgreSQL 16、Redis 7.4 和独立的业务库。以下命令可重复执行。

```bash
cd ~/rustflow_v4_candidate
./scripts/v4.sh up
./scripts/v4.sh showcase
./scripts/v4.sh status
./scripts/v4.sh key
```

打开 [中文编辑器](http://127.0.0.1:20868)，点击右上角「连接 Master」，粘贴最后一条命令显示的 API Key。进入「工作流」打开 **RustFlow Demo**，点「执行」。输入以下对象，或直接使用默认的 `{}`。

```json
{"event_id":"A-103","message":"订单已签收"}
```

在「执行记录」选择 Write 节点检查返回值。工作流从一条参数化 SELECT 开始，通过 INSERT … ON CONFLICT 写入业务表 `rf_demo_events`，最后返回已保存的字段。主键相同会更新留言。默认输入会使用 `from-ui` 和 `Hello RustFlow`。

| 本机命令 | 作用 |
| --- | --- |
| `./scripts/v4.sh up` | 首次创建隔离数据库、随机密钥、一个 master、两个 worker 和两个外部 task runner，加载并运行示例 |
| `./scripts/v4.sh demo` | 再次运行两条示例输入并核对 SQL 返回值 |
| `./scripts/v4.sh status` | 查看 Redis、worker、runner、槽位及任务数 |
| `./scripts/v4.sh webhook-key` | 查看仅用于 Webhook 的密钥 |
| `./scripts/v4.sh test` | 运行格式检查、Clippy、Rust 测试和双 master 双 worker 集成测试 |
| `./scripts/v4.sh down` | 停掉本地集群并保留数据库和密钥 |

从源码首次使用此脚本需要 Linux 或 WSL、非 root 用户、Rustup、C 编译工具、PostgreSQL 16 客户端和服务端工具、Redis 7.4 的 redis-server 和 redis-cli、Python 3、openssl、curl 和 setsid。工具链由 `rust-toolchain.toml` 固定。v4.sh 使用独立目录 `.local/demo-v4/`，HTTP、PostgreSQL、Redis、两个 Broker 分别监听 20868、55489、16789、20869 和 20870。原 `scripts/local.sh` 仍可管理 `.local/demo/`。Python Code 要求 Linux、/usr/bin/python3 和 libseccomp.so.2。修改代码后运行 `cargo build --release --locked`，再执行 down 和 up。

![Redis 与外部 Task Runner 实时监控](ui/cluster.png)

## 工作流节点

通过「添加节点」搜索并配置节点。节点菜单、默认值、参数控件和输出端口来自后端注册表。拖动输出圆点连接下游。选择 If 后点「添加节点」可以指定 True 或 False 分支。

![节点选择器](ui/catalog.png)

打开 **订单分流 · Code 与 IF**，点「执行」，输入以下数组。第一个订单走 Python 优先处理分支，第二个订单走透传分支。可以在执行记录中切换节点查看输出。[工作流 JSON](examples/branch-code.json) 可以直接导入。

```json
[{"order":"A-101","amount":125},{"order":"B-202","amount":60}]
```

## 使用 HTTP API

[OpenAPI 3.0 契约](docs/openapi.yaml) 可导入 Postman、Apifox 等工具。[接口兼容表](docs/api.md) 说明导入 n8n 工作流时的差异与导入预览接口。[表达式语言](docs/expressions.md) 列出语法、内置变量、上限和与 n8n 的差异清单。[SQL 节点](docs/sql.md) 和[引擎与扩展](docs/engine.md) 介绍凭据字段、参数、批处理、分支及新增节点方法。

以下命令运行本机的已有示例。工作流无需发布即可手动执行。执行接口异步返回 ID，执行结果从 `data.resultData.runData` 读取。

```bash
api=http://127.0.0.1:20868/api/v1
key=$(./scripts/v4.sh key)
rf_api() {
  curl --noproxy '*' -fsS --config - "$@" <<<"header = \"X-N8N-API-KEY: $key\""
}
id=$(rf_api "$api/workflows?name=RustFlow%20Demo" | python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][0]["id"])')
job=$(rf_api -H "Content-Type: application/json" \
  -d '{"input":{"event_id":"A-104","message":"已送达"}}' "$api/workflows/$id/run" \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["executionId"])')
rf_api "$api/executions/$job?includeData=true" | python3 -m json.tool
```

若状态仍为 `new` 或 `running`，稍后再查。Prometheus 抓取用 `GET /metrics`（在 `/api/v1` 之外，无需密钥）。

```bash
curl --noproxy '*' -s http://127.0.0.1:20868/metrics | grep rf_
```

使用 `POST /workflows` 创建新工作流时可直接提交 [manual.json](examples/manual.json)；[read-calc-write.json](examples/read-calc-write.json) 是「读库 → 代码计算 → 写库」的最小闭环（需要 `rf_t_items` / `rf_t_totals` 两张表）；子工作流的自包含示例是 [subworkflow-inline.json](examples/subworkflow-inline.json)（父流程用 `source=parameter` 内嵌子流程，不依赖任何 id 与凭据）。迁移真实工作流前需要在本服务重新建立凭据并修改节点引用。

## Docker Compose 部署

Docker 环境可直接用 [compose.yaml](compose.yaml) 构建。Compose 启动 7 个服务，包含 Redis、PostgreSQL、master 和两对 worker / runner。Compose 只初始化元数据库，真实的业务数据库由你在「凭据」里指定。请填写 master 和每个 worker 均可访问的业务主机名。容器内的 127.0.0.1 指向容器自身。

```bash
./scripts/compose-env.sh
docker compose up -d --build
docker compose ps
grep '^N8N_API_KEY=' .env
```

Compose 默认入口为 [127.0.0.1:20878](http://127.0.0.1:20878)，可用 `RUSTFLOW_PORT` 覆盖。本机脚本与 Compose 使用各自的数据库和密钥。扩容时成对增加 worker 和 runner，给每对设置不同的认证令牌。停止时用 `docker compose down`。保留命名卷和原来的 `.env`，丢失加密密钥后无法解密已有凭据。生产部署请参见[集群、故障恢复与运维](docs/operations.md)。

## 适用范围

- 支持手动触发、Webhook、定时触发、PostgreSQL、MySQL、Set、If、HTTP Request、Code、Execute Sub-workflow、Execute Workflow Trigger、NoOp 共 12 种节点。数据库节点支持 executeQuery。HTTP 需要配置 RUSTFLOW_HTTP_ORIGINS。Code 支持 QuickJS、Python 和 Rhai，子工作流按 n8n 的 `executeWorkflow` 参数语义执行（内联、递归上限 5 层），详见[兼容范围及扩展步骤](docs/engine.md)。
- 兼容 n8n 工作流、凭据和执行记录的常用公共 API。节点级支持 `onError`、`continueOnFail`、`retryOnFail` / `maxTries` / `waitBetweenTries`。提供手动运行、节点目录、导入预览、集群状态和 Prometheus 指标扩展。表达式是自研的受限文法，不是 JavaScript 运行时：日期（`$now`）、环境变量（`$env`）、集合函数（`$items()`）与箭头函数不支持，HTTP 节点的 URL 不能插值，完整差异见[表达式语言](docs/expressions.md)。未实现 n8n 私有编辑器 API、用户项目权限和全部节点。
- 使用 Redis Streams 消费组和 PostgreSQL 投递补偿。内部队列与任务协议为 RustFlow 自有实现，无法与 n8n 的 Bull 队列或官方 runner 混跑。
- 执行采用至少一次交付。业务库提交与队列确认分开进行。请为写入设计唯一业务键或去重表。一个节点的事务无法回滚其他节点已提交的写入。

[测试范围和故障演练记录](docs/verification.md)
