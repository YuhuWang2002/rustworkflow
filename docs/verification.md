# RustFlow 0.4 评审与 0.4.1-rc.1 验证

建议保留 0.4 的 Redis 阻塞消费、节点重试、子工作流节点与监控。后续开发使用修复后的候选版。原 0.4 有一处能让成功节点中断执行的越界错误，还有普通错误分支和子工作流映射的数据问题。

## 同机对照

在同一台 Linux 主机启动三套 release 实例，每套使用独立的 PostgreSQL、Redis、一个 master、两个 worker 和两个外部 runner。每套实例使用一个串行客户端，三个客户端同时运行。手动触发后只执行一次 Set。各预热 5 次、统计 60 次，按服务端 `startedAt - createdAt` 计算排队时间。P95 取升序第 57 个样本。两次空闲测量各 10 秒，分别在测试前和测试后静置再测，使用各自元数据库的 `pg_stat_database.xact_commit + xact_rollback` 差值，包含心跳和定时器。

| 实例 | 排队 P50 | 排队 P95 | 空闲事务数，两次各 10 秒 |
| --- | ---: | ---: | ---: |
| 0.3 原主干 | 62.07 ms | 131.63 ms | 247、247 |
| 豆包 0.4 | 8.75 ms | 13.98 ms | 1112、1112 |
| 0.4 修复副本，后定版为 0.4.1-rc.1 | 5.62 ms | 7.83 ms | 118、114 |

原 0.4 的中位等待时间较 0.3 缩短约 86%。修复后又比 0.4 缩短约 36%，两次空闲测量取平均，事务数减少约 90%。此处未测饱和吞吐、CPU 占用或跨主机网络开销，事务数无法直接换算成资源节约比例。对照在正式标记候选版本号前进行，执行代码与候选版本相同。

### 候选版定版后复测

用仓库附带的 [测量脚本](../tests/queue_latency.py) 对三套服务重复做了三轮同机对照，每版共 180 个有效样本。脚本直连本机，各轮分别计算 P50 和 P95。下表单位为毫秒。

| 实例 | 第一轮 P50 / P95 | 第二轮 P50 / P95 | 第三轮 P50 / P95 |
| --- | ---: | ---: | ---: |
| 0.3 | 60.73 / 126.18 | 59.70 / 129.43 | 56.97 / 125.35 |
| 豆包 0.4 | 8.92 / 15.05 | 8.74 / 14.12 | 9.96 / 15.29 |
| 0.4.1-rc.1 | 6.12 / 10.14 | 6.03 / 9.20 | 6.08 / 8.38 |

早期单独运行脚本时测得候选版 P50 为 11.88 ms、P95 为 16.12 ms。当时客户端使用系统的本机 HTTP 代理，随后并发复测曾发生请求超时。以上三轮统一绕过代理，完整跑完。服务端等待仍会随机器负载和到达节奏变化。

## 逐项评审

| 优先级 | 原 0.4 的表现 | 候选版 |
| --- | --- | --- |
| 阻断上线 | 在成功的 NoOp 上设置 `continueErrorOutput`，即使没有连接错误端口，原 `src/engine.rs:214` 也会访问不存在的数组项。Worker 的单个异步任务 panic，执行停留在 running，租约到期可导致重投 | 成功路径补齐空错误端口。单测和集群测试检查正常下游只执行一次，错误分支不被调用 |
| 高 | `continueRegularOutput` 和旧 `continueOnFail` 都被导向额外端口，执行显示成功，普通下游却未运行 | 普通继续时保留输入批次和配对。独立错误端口接收错误信息。显式 onError 优先 |
| 高 | 每条调用子流程时取两条数据，`$itemIndex` 得到 0、0。选择透传时可能忽略显式映射。原编辑器输出数组而后端仅识别对象 | 对整批父输入求值后拆分调用，索引为 0、1。输入编辑器使用 JSON 对象。无效数组在保存时明确报错。读取子流程文档后先释放数据库连接，再解析凭据 |
| 中 | Worker 使用独立连接执行 XREADGROUP BLOCK 250，效果良好。Master 每 10 ms 轮询一次元数据库，空闲成本上升 | 保留独立阻塞连接。提交执行记录时使用空的 pg_notify 通知，Master 通过单独的 LISTEN 会话收到通知后查持久化记录。500 ms 扫描兜底。实测强制断开此测试会话后任务仍成功且 attempts 为 1，随后会话自动重建 |
| 中 | 监控聚合有用。历史保留数被标成单调 counter，超过 60 秒的耗时被记入 60 秒桶，regular 模式未计开始数 | 保留原指标名，调整为 gauge，修复直方图溢出与单机模式计数。只有成功提交最终结果时才增加完成计数 |
| 中 | 后端已注册 12 个节点，原浏览器测试仍断言 10 个。编辑器缺少重试和错误端口控制，OpenAPI 仅声明 stopWorkflow，Compose 镜像标签仍为 0.3.0 | 统一编辑器、端口校验、OpenAPI、Compose 标签与浏览器测试。连接错误端口后，取消该端口前须先移除连线 |

## 复验

原 0.4 现有 22 项集群黑盒用例全部通过。上表的缺陷由新增场景发现。候选版已完成 release 构建、rustfmt、Clippy、36 项 Rust 测试和 23 项集群与单机测试。集群测试使用真实 PostgreSQL、Redis、双 master、双 worker、双 runner，包含故障回收、Redis 重启、取消、幂等、定时和 SQL。另用 Chromium 验证 12 节点目录、分支、保存重开、脚本正常执行、脚本抛错重试后经错误端口进入内嵌子工作流。OpenAPI 校验覆盖 24 条 API 路径的 31 个操作。Compose 仅完成配置解析。没有做全量 n8n 实例差分。

在本机代码目录运行以下命令。测试脚本会创建独立测试库，排队测量会创建临时工作流和运行记录并在结束后删除。

```bash
./scripts/v4.sh up
./scripts/v4.sh test
RF_URL=http://127.0.0.1:20868 N8N_API_KEY="$(./scripts/v4.sh key)" python3 tests/queue_latency.py
```

## 下一步

1. 将子工作流按执行 ID 持久化，记录父子关系、版本和取消规则。当前同步内联执行，最多五层。关闭等待只会改变返回内容，与 [n8n 的异步子执行](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.executeworkflow/) 有差异。通过 ID 调用会读取最新保存版本，生产发布应能固定版本。
2. 按真实导出文件建立兼容样本，重点覆盖 [节点错误策略](https://docs.n8n.io/workflows/components/nodes/)、多项输入、条件分流和表达式。现有实现是公共 API 和节点行为的子集，不能与 n8n 的 Bull 消费者或官方 Runner 混用。
3. 上线前做多机长时间负载与重复写入测试。Redis 投递和业务 SQL 提交分离，重试存在重复副作用的可能。用唯一业务键约束写入，在网关限制公开的 `/metrics` 访问。

## 0.5.0 合并记录

2026-12-26，把 `rustflow_accept`（第二轮评审树）的全部代码合入 `rustflow_v4_candidate`，并把 candidate 定为唯一在用的树。合并前备份为 `rustflow_v4_candidate-premerge-20261226-215112.tar.gz`。

合并范围：`src/`、`tests/`、`ui/` 三处整目录覆盖，覆盖后 `diff -rq` 无差异。新增模块三个：`src/engine/params/expr.rs`（表达式解析与求值，1444 行）、`src/api/import.rs`（导入预览，863 行）、`src/engine/lineage.rs`（配对溯源，481 行）；对 `params.rs`、`api/mod.rs`、`api/workflows.rs`、`engine.rs`、`engine/nodes/subflow.rs`、`tasks/script.rs`、`tests/cluster.py`、`ui/app.js` 的改动随目录一并带入。版本号从 `0.4.1-rc.1` 提到 `0.5.0`，涉及 `Cargo.toml`、`Cargo.lock`（只改 rustflow 自身一处）、两份 compose、`docs/openapi.yaml`、`scripts/local.sh` 的版本闸和 README 标题。`docs/verification.md` 里三处 `0.4.1-rc.1` 是历史测量，保留原样。

文档补齐：新增[表达式](expressions.md)，`engine.md` 的参数表加了示例并指向它，`api.md` 增加「导入预览」一节，`openapi.yaml` 增加 `/workflows/import/preview` 路径，README 同步 12 节点和新三块改造。新代码合进来时没有任何文档，这一版补上了。

### 门禁

以下数字来自本机独立实例（HTTP 26868、broker 26869、PostgreSQL 55889、Redis 17189），不与演示实例共用端口和数据库。

| 步骤 | 结果 |
| --- | --- |
| `cargo build --release --locked` | 通过，28.98 秒，`rustflow 0.5.0` |
| `cargo fmt --check` | 通过 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过，6.13 秒，零告警 |
| `cargo build --locked`（debug） | 通过，12.62 秒 |
| `cargo test --locked -- --include-ignored` | 62 项全部通过，0.45 秒 |
| `tests/cluster.py`（临时库 + 真 Redis + 双 master 双 worker 双 runner） | 27 项全部通过，49.44 秒 |

第一次跑集群测试时 4 项失败，现象是 `POST /workflows/import/preview` 返回 405。原因是 `target/debug/rustflow` 还是合并之前的二进制，`cargo test` 只编测试目标不重编可执行文件。补一次 `cargo build --locked` 后 27 项全绿。`scripts/local.sh test` 的顺序里本来就有这一步，手工拆开跑才会踩到。

### 延迟复测

合并后的 0.5.0 用同一个 [测量脚本](../tests/queue_latency.py) 跑了三轮，每轮 60 个样本，测「提交接口到执行落库完成」的端到端延迟。测量时同机还有两个别的实例在线（`load average` 0.94），p95 因此比 rc.1 那一轮高，p50 稳定在 8 毫秒以内。

| 轮次 | P50 | P95 |
| --- | ---: | ---: |
| 第一轮 | 7.78 ms | 14.10 ms |
| 第二轮 | 7.98 ms | 14.24 ms |
| 第三轮 | 8.38 ms | 14.05 ms |

对照 rc.1 空闲条件下测得的 6.03–6.12 / 8.38–10.14 ms，p50 的差值在测量噪声范围内；p95 的抬升来自同机干扰，不作为回归结论。要拿到干净数字，需要单独一台机器、且不再并行起实例。

### 表达式行为复测

与 0.4 的 14 例探针同一组输入（`{"id":"A1","price":12,"rows":[{"商品 名":"苹果"}],"body":{"name":"n"}}`），走 `manualTrigger → postgres`，SQL 为 `SELECT $1::text AS v`，值来自 `options.queryReplacement`。

| 写法 | 结果 |
| --- | --- |
| `={{ $json.id }}` | `A1` |
| `={{ $json.price*2 }}` | `24` |
| `={{ 'id-' + $json.id }}` | `id-A1` |
| `={{ $json.id.toUpperCase() }}` | `A1` |
| `={{ $json.price > 10 ? '贵' : '便宜' }}` | `贵` |
| `={{ $json.nope ?? 'x' }}` | `x` |
| `={{ $node['Start'].json.id }}` | `A1` |
| `={{ $json.id }}-suffix` | `A1-suffix` |
| `={{ $json.body?.name }}` | `n` |
| `={{ $json.rows[0]['商品 名'] }}` | `苹果` |
| `={{ $items('Start') }}` | 400，`unsupported query parameter expression` |
| `={{ $now }}`、`={{ $now.toISOString() }}` | 400，同上 |
| `={{ $env.HOME }}` | 400，同上 |
| `={{ $json.rows.map(r => r['商品 名']).join(',') }}` | 400，同上 |
| `={{ $json.nope }}` | 200，绑定为 SQL NULL |
| `$json.id`（无 `=` 前缀） | 200，按字面量写入，值就是 `$json.id` |

结论：0.4 的 11 项准入失败降到 5 项，剩下的都是文档里写明的语法子集边界，不是静默错值。两条风险仍在：缺失字段仍然静默变 NULL，写库不报错，需要 `??` 兜底或在表上加非空约束；HTTP 节点的 URL 仍然只接受静态地址，动态 REST 路径做不出来。这两条已写进[表达式](expressions.md)的限制表和[引擎](engine.md)的边界说明，不再是暗坑。

`POST /workflows/import/preview` 用一个含旧版 Set 节点的导出文档实测返回 200：`errors` 和 `warnings` 均为空，节点被升级为新版 `assignments` 结构，凭据统一为 `preview-only`，库里没有多出工作流。

### 交付物

`dist/` 重新打包为 `rustflow-0.5.0-linux-x86_64.tar.gz`（含二进制）、`rustflow-0.5.0-src.tar.gz` 和新的 `SHA256SUMS`。上一版 `0.4.1-rc.1` 的包和 `rustflow-v4-fixes.patch` 移到 `dist/archive/`，不再和当前源码放在同一层。

### 仍未做

1. 子工作流仍按同步内联执行，最多五层，没有按执行 ID 持久化父子关系，也没有版本钉选。
2. 表达式语法子集不做 JS 全兼容，`$now`、`$env`、`$items()`、箭头函数都不支持，需要时得用 Code 节点兜过去。
3. HTTP 节点的动态 URL、动态鉴权没做。
4. n8n 模板抽样跑准入通过率的基线门禁仍未建立。
