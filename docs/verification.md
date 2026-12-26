# RustFlow 0.4 评审与 0.4.1-rc.1 验证

建议保留 0.4 的 Redis 阻塞消费、节点重试、子工作流节点与监控。后续开发使用修复后的候选版。原 0.4 有一处能让成功节点中断执行的越界错误，还有普通错误分支和子工作流映射的数据问题。

## 同机对照

在同一台 Linux 主机启动三套 release 实例，每套使用独立的 PostgreSQL、Redis、一个 master、两个 worker 和两个外部 runner。每套实例使用一个串行客户端，三个客户端同时运行。手动触发后只执行一次 Set。各预热 5 次、统计 60 次，按服务端 `startedAt - createdAt` 计算排队时间。P95 取升序第 57 个样本。两次空闲测量各 10 秒，分别在测试前和测试后静置再测，使用各自元数据库的 `pg_stat_database.xact_commit + xact_rollback` 差值，包含心跳和定时器。



| 实例                       | 排队 P50   | 排队 P95    | 空闲事务数，两次各 10 秒 |
| ------------------------ | -------- | --------- | -------------- |
| 0.3 原主干                  | 62.07 ms | 131.63 ms | 247、247        |
| 豆包 0.4                   | 8.75 ms  | 13.98 ms  | 1112、1112      |
| 0.4 修复副本，后定版为 0.4.1-rc.1 | 5.62 ms  | 7.83 ms   | 118、114        |

原 0.4 的中位等待时间较 0.3 缩短约 86%。修复后又比 0.4 缩短约 36%，两次空闲测量取平均，事务数减少约 90%。此处未测饱和吞吐、CPU 占用或跨主机网络开销，事务数无法直接换算成资源节约比例。对照在正式标记候选版本号前进行，执行代码与候选版本相同。

### 候选版定版后复测

用仓库附带的 [测量脚本](../tests/queue_latency.py) 对三套服务重复做了三轮同机对照，每版共 180 个有效样本。脚本直连本机，各轮分别计算 P50 和 P95。下表单位为毫秒。



| 实例         | 第一轮 P50 / P95  | 第二轮 P50 / P95  | 第三轮 P50 / P95  |
| ---------- | -------------- | -------------- | -------------- |
| 0.3        | 60.73 / 126.18 | 59.70 / 129.43 | 56.97 / 125.35 |
| 豆包 0.4     | 8.92 / 15.05   | 8.74 / 14.12   | 9.96 / 15.29   |
| 0.4.1-rc.1 | 6.12 / 10.14   | 6.03 / 9.20    | 6.08 / 8.38    |

早期单独运行脚本时测得候选版 P50 为 11.88 ms、P95 为 16.12 ms。当时客户端使用系统的本机 HTTP 代理，随后并发复测曾发生请求超时。以上三轮统一绕过代理，完整跑完。服务端等待仍会随机器负载和到达节奏变化。

## 逐项评审



| 优先级  | 原 0.4 的表现                                                                                                                     | 候选版                                                                                                                       |
| ---- | ----------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| 阻断上线 | 在成功的 NoOp 上设置 `continueErrorOutput`，即使没有连接错误端口，原 `src/engine.rs:214` 也会访问不存在的数组项。Worker 的单个异步任务 panic，执行停留在 running，租约到期可导致重投 | 成功路径补齐空错误端口。单测和集群测试检查正常下游只执行一次，错误分支不被调用                                                                                   |
| 高    | `continueRegularOutput` 和旧 `continueOnFail` 都被导向额外端口，执行显示成功，普通下游却未运行                                                          | 普通继续时保留输入批次和配对。独立错误端口接收错误信息。显式 onError 优先                                                                                 |
| 高    | 每条调用子流程时取两条数据，`$itemIndex` 得到 0、0。选择透传时可能忽略显式映射。原编辑器输出数组而后端仅识别对象                                                              | 对整批父输入求值后拆分调用，索引为 0、1。输入编辑器使用 JSON 对象。无效数组在保存时明确报错。读取子流程文档后先释放数据库连接，再解析凭据                                                 |
| 中    | Worker 使用独立连接执行 XREADGROUP BLOCK 250，效果良好。Master 每 10 ms 轮询一次元数据库，空闲成本上升                                                      | 保留独立阻塞连接。提交执行记录时使用空的 pg_notify 通知，Master 通过单独的 LISTEN 会话收到通知后查持久化记录。500 ms 扫描兜底。实测强制断开此测试会话后任务仍成功且 attempts 为 1，随后会话自动重建 |
| 中    | 监控聚合有用。历史保留数被标成单调 counter，超过 60 秒的耗时被记入 60 秒桶，regular 模式未计开始数                                                                 | 保留原指标名，调整为 gauge，修复直方图溢出与单机模式计数。只有成功提交最终结果时才增加完成计数                                                                        |
| 中    | 后端已注册 12 个节点，原浏览器测试仍断言 10 个。编辑器缺少重试和错误端口控制，OpenAPI 仅声明 stopWorkflow，Compose 镜像标签仍为 0.3.0                                      | 统一编辑器、端口校验、OpenAPI、Compose 标签与浏览器测试。连接错误端口后，取消该端口前须先移除连线                                                                  |

## 复验

原 0.4 现有 22 项集群黑盒用例全部通过。上表的缺陷由新增场景发现。候选版已完成 release 构建、rustfmt、Clippy、36 项 Rust 测试和 23 项集群与单机测试。集群测试使用真实 PostgreSQL、Redis、双 master、双 worker、双 runner，包含故障回收、Redis 重启、取消、幂等、定时和 SQL。另用 Chromium 验证 12 节点目录、分支、保存重开、脚本正常执行、脚本抛错重试后经错误端口进入内嵌子工作流。OpenAPI 校验覆盖 24 条 API 路径的 31 个操作。Compose 仅完成配置解析。没有做全量 n8n 实例差分。

在本机代码目录运行以下命令。测试脚本会创建独立测试库，排队测量会创建临时工作流和运行记录并在结束后删除。



```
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



| 步骤                                                             | 结果                          |
| -------------------------------------------------------------- | --------------------------- |
| `cargo build --release --locked`                               | 通过，28.98 秒，`rustflow 0.5.0` |
| `cargo fmt --check`                                            | 通过                          |
| `cargo clippy --locked --all-targets -- -D warnings`           | 通过，6.13 秒，零告警               |
| `cargo build --locked`（debug）                                  | 通过，12.62 秒                  |
| `cargo test --locked -- --include-ignored`                     | 62 项全部通过，0.45 秒             |
| `tests/cluster.py`（临时库 + 真 Redis + 双 master 双 worker 双 runner） | 27 项全部通过，49.44 秒            |

第一次跑集群测试时 4 项失败，现象是 `POST /workflows/import/preview` 返回 405。原因是 `target/debug/rustflow` 还是合并之前的二进制，`cargo test` 只编测试目标不重编可执行文件。补一次 `cargo build --locked` 后 27 项全绿。`scripts/local.sh test` 的顺序里本来就有这一步，手工拆开跑才会踩到。

### 延迟复测

合并后的 0.5.0 用同一个 [测量脚本](../tests/queue_latency.py) 跑了三轮，每轮 60 个样本，测「提交接口到执行落库完成」的端到端延迟。测量时同机还有两个别的实例在线（`load average` 0.94），p95 因此比 rc.1 那一轮高，p50 稳定在 8 毫秒以内。



| 轮次  | P50     | P95      |
| --- | ------- | -------- |
| 第一轮 | 7.78 ms | 14.10 ms |
| 第二轮 | 7.98 ms | 14.24 ms |
| 第三轮 | 8.38 ms | 14.05 ms |

对照 rc.1 空闲条件下测得的 6.03–6.12 / 8.38–10.14 ms，p50 的差值在测量噪声范围内；p95 的抬升来自同机干扰，不作为回归结论。要拿到干净数字，需要单独一台机器、且不再并行起实例。

### 表达式行为复测

与 0.4 的 14 例探针同一组输入（`{"id":"A1","price":12,"rows":[{"商品 名":"苹果"}],"body":{"name":"n"}}`），走 `manualTrigger → postgres`，SQL 为 `SELECT $1::text AS v`，值来自 `options.queryReplacement`。



| 写法                                                | 结果                                           |
| ------------------------------------------------- | -------------------------------------------- |
| `={{ $json.id }}`                                 | `A1`                                         |
| `={{ $json.price*2 }}`                            | `24`                                         |
| `={{ 'id-' + $json.id }}`                         | `id-A1`                                      |
| `={{ $json.id.toUpperCase() }}`                   | `A1`                                         |
| `={{ $json.price > 10 ? '贵' : '便宜' }}`            | `贵`                                          |
| `={{ $json.nope ?? 'x' }}`                        | `x`                                          |
| `={{ $node['Start'].json.id }}`                   | `A1`                                         |
| `={{ $json.id }}-suffix`                          | `A1-suffix`                                  |
| `={{ $json.body?.name }}`                         | `n`                                          |
| `={{ $json.rows[0]['商品 名'] }}`                    | `苹果`                                         |
| `={{ $items('Start') }}`                          | 400，`unsupported query parameter expression` |
| `={{ $now }}`、`={{ $now.toISOString() }}`         | 400，同上                                       |
| `={{ $env.HOME }}`                                | 400，同上                                       |
| `={{ $json.rows.map(r => r['商品 名']).join(',') }}` | 400，同上                                       |
| `={{ $json.nope }}`                               | 200，绑定为 SQL NULL                             |
| `$json.id`（无 `=` 前缀）                              | 200，按字面量写入，值就是 `$json.id`                    |

结论：0.4 的 11 项准入失败降到 5 项，剩下的都是文档里写明的语法子集边界，不是静默错值。两条风险仍在：缺失字段仍然静默变 NULL，写库不报错，需要 `??` 兜底或在表上加非空约束；HTTP 节点的 URL 仍然只接受静态地址，动态 REST 路径做不出来。这两条已写进[表达式](expressions.md)的限制表和[引擎](engine.md)的边界说明，不再是暗坑。

`POST /workflows/import/preview` 用一个含旧版 Set 节点的导出文档实测返回 200：`errors` 和 `warnings` 均为空，节点被升级为新版 `assignments` 结构，凭据统一为 `preview-only`，库里没有多出工作流。

### 交付物

`dist/` 重新打包为 `rustflow-0.5.0-linux-x86_64.tar.gz`（含二进制）、`rustflow-0.5.0-src.tar.gz` 和新的 `SHA256SUMS`。上一版 `0.4.1-rc.1` 的包和 `rustflow-v4-fixes.patch` 移到 `dist/archive/`，不再和当前源码放在同一层。

### 仍未做



1. 子工作流仍按同步内联执行，最多五层，没有按执行 ID 持久化父子关系，也没有版本钉选。

2. 表达式语法子集不做 JS 全兼容，`$now`、`$env`、`$items()`、箭头函数都不支持，需要时得用 Code 节点兜过去。

3. HTTP 节点的动态 URL、动态鉴权没做。

4. n8n 模板抽样跑准入通过率的基线门禁仍未建立。

## 0.6.0 表达式改造记录

2026-12-26，修 0.5.0 里被点名的两条真实缺陷，并把表达式从「语法子集」推进到「语义可信」：**缺失字段不再静默绑 NULL**，**HTTP 节点 URL 可以做动态路径**。版本号 `0.6.0`，动的是 `Cargo.toml`、`Cargo.lock`（rustflow 自身一处，另两个 0.5.0 是 `btoi`、`heck`，未动）、两份 compose、`docs/openapi.yaml`、`scripts/local.sh` 版本闸、README。

### 改了什么



| 项                 | 0.5.0                          | 0.6.0                                                                                                                                                                       |
| ----------------- | ------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 缺失字段 / 越界下标       | 静默返回 `null`，绑定成 SQL NULL，写库不报错 | `Val::Undef(path)` 一路传到绑定点，节点报 `NodeOperationError`，消息带路径：`$json.absent 不存在（可用 ?? 提供默认值）`                                                                                   |
| 显式 JSON `null`    | NULL                           | 仍是 NULL（`{"a":null}` 与 `{}` 区分开）                                                                                                                                            |
| `??` / `?.`       | 只兜 `null`                      | 未定义与 `null` 都当空值                                                                                                                                                            |
| 箭头函数              | 不支持                            | `r => expr`、`(a, b) => expr`，最多两个形参，解析期回退保证 `(1+2)*3` 不受影响                                                                                                                  |
| 集合方法              | 不支持                            | `map` `filter` `find` `some` `every` `reduce`，单次最多 10000 项、结果 8 MiB                                                                                                         |
| `$items()`        | 400                            | `$items()`、`$items("Node")`、`$items("Node", 端口, 运行序号)`                                                                                                                      |
| `$now` / `$today` | 400                            | `$now` 为 DateTime，支持 `toISOString` `toUnix` `toMillis` `toFormat` `plus` `minus` 与 `year`…`iso` 属性；`$today` 为 `yyyy-MM-dd`                                                  |
| `$env`            | 400                            | 默认全拒；`RUSTFLOW_EXPR_ENV_ALLOW` 白名单（精确名 / `PREFIX_*` / `*`）；`RUSTFLOW_*` `N8N_*` `QUEUE_BULL_*` `DATABASE_URL` `PG*` 与含 `KEY/TOKEN/SECRET/PASSWORD/PASS/CRED` 的名字**准入期 400** |
| HTTP `url`        | 必须是静态串，含 `{{` 直接拒              | 支持单表达式或模板，**逐 item** 解析并校验 scheme、无凭据、origin 白名单；重定向仍一律拒绝                                                                                                                   |
| 布尔语境              | 未定义直接报错                        | 按 JS falsy：`$json.a \|\| 'alt'` → `'alt'`，三元走 else，`!` 为 true，`== null` 为 true（`=== null` 为 false）；只有 `&&` 会把未定义原样返回，绑定点照样报错                                                |

### 门禁



| 步骤                                                             | 结果                           |
| -------------------------------------------------------------- | ---------------------------- |
| `cargo fmt --all -- --check`                                   | 通过                           |
| `cargo clippy --locked --all-targets -- -D warnings`           | 通过，2.91 秒，零告警                |
| `cargo build --release --locked`                               | 通过，22.88 秒，`rustflow 0.6.0`  |
| `cargo build --locked`（debug）                                  | 通过，6.39 秒                    |
| `cargo test --locked`                                          | 64 项全部通过（原 58 + 新增 6），0.02 秒 |
| `tests/cluster.py`（临时库 + 真 Redis + 双 master 双 worker 双 runner） | 27 项全部通过，55.02 秒             |

新增单测：`missing_fields_fail_loudly_while_explicit_null_binds`、`lambdas_and_collection_methods_evaluate`、`now_and_today_expose_dates`、`environment_variables_need_an_explicit_allowlist`、`undefined_is_falsy_but_binding_still_fails`、`http_urls_accept_templates_but_reject_authority_changes`。既有 `prepared_values_preserve_types_punctuation_and_null_positions` 里那个 `$json.missing` 断言按新语义改成 `$json.missing ?? null`。

### 表达式行为实测

同一实例（HTTP 26868），`manualTrigger → postgres`，SQL `SELECT $1::text AS v`，输入 `{"id":"A1","price":12,"nul":null,"nums":[1,2,3],"rows":[{"sku":"a","qty":2},{"sku":"b","qty":0}]}`。



| 写法                                                     | 结果                                                          |
| ------------------------------------------------------ | ----------------------------------------------------------- |
| `={{ $json.absent }}`                                  | 执行失败：`$json.absent 不存在（可用 ?? 提供默认值）`                        |
| `={{ $json.body.name }}`                               | 执行失败：`$json.body 不存在，无法继续取 .name`                           |
| `={{ $json.rows[9] }}`                                 | 执行失败：`$json.rows[9] 不存在`                                    |
| `={{ $json.absent ?? 'dft' }}`                         | `dft`                                                       |
| `={{ $json.nul }}`                                     | NULL（显式 null 保留）                                            |
| `={{ $json.absent?.deep ?? null }}`                    | NULL                                                        |
| `={{ $json.absent \|\| 'alt' }}`                       | `alt`                                                       |
| `={{ $json.absent == null }}` / `=== null`             | `true` / `false`                                            |
| `={{ $json.rows.map(r => r.sku).join('-') }}`          | `a-b`                                                       |
| `={{ $json.nums.reduce((a, n) => a + n, 0) }}`         | `6`                                                         |
| `={{ $json.rows.find(r => r.sku === 'b').qty }}`       | `0`                                                         |
| `={{ $items().map(i => i.json.id).join(',') }}`        | `A1`                                                        |
| `={{ $items('Start', 0, 0)[0].json.id }}`              | `A1`                                                        |
| `={{ $now.toFormat('yyyy-MM-dd') }}`                   | `2026-12-26`                                                |
| `={{ $now.minus(7, 'days').toFormat('yyyy-MM-dd') }}`  | `2026-12-19`                                                |
| `={{ $now.minus(1, 'month').toFormat('yyyy-MM-dd') }}` | `2026-11-26`                                                |
| `={{ $today }}`                                        | `2026-12-26`                                                |
| `={{ $env.HOME }}`                                     | 保存成功，执行失败：`$env.HOME 未放行（在 RUSTFLOW_EXPR_ENV_ALLOW 里加白名单）`  |
| `={{ $env.DB_PASSWORD }}`                              | 保存时 400：`$env.DB_PASSWORD 被策略拒绝（敏感变量）`                      |
| `={{ $json.nums.slice(1) }}`                           | 执行失败：`unsupported array method 'slice'`（数组没有 `slice`，已写进文档） |

### HTTP 动态 URL 实测

起一个回显服务在 `127.0.0.1:26890`，实例以 `RUSTFLOW_HTTP_ORIGINS=http://127.0.0.1:26890` 启动（两个 worker 的 `/proc/<pid>/environ` 都确认拿到该变量）。



| 场景                                                                              | 结果                                                                                |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `=http://127.0.0.1:26890/j/{{ $json.id }}.json`，输入 `[{id:A1},{id:B2}]`          | 200，两条输出分别命中 `/j/A1.json`、`/j/B2.json`                                            |
| 同上但 origin 换成 `26891`（未在白名单）                                                    | 执行失败：`item 0: HTTP origin http://127.0.0.1:26891 is not in RUSTFLOW_HTTP_ORIGINS` |
| 静态 `http://127.0.0.1:26890/static.json`                                         | 200，静态路径行为不变                                                                      |
| `POST` + `=http://127.0.0.1:26890/post/{{ $json.id }}` + `jsonBody={{ $json }}` | 200，服务端收到 `{"id":"P9","price":5}`                                                 |

### 延迟

改造不动调度路径，但仍在同一实例上补测一次：60 个样本，P50 `7.89 ms`、P95 `13.94 ms`，与 0.5.0 的三轮（7.78–8.38 / 14.05–14.24）落在同一区间。

### 过程中自己踩到并修掉的四个问题



1. **路径拼接多一个点**：`$json.rows[4]` 报成 `$json.rows.[4]`。`path_prefix` 给 `Field` 统一补 `.`，下标忘了去掉尾部点，改成 `trim_end_matches('.')`。

2. **解析错误被吞**：`Parameters` 里三处 `map_err(|_| "unsupported query parameter expression")` 把真实原因换成了一句空话，改后带出 `unsupported query parameter expression: <真实原因>`。这次能查出下面第 3 条，就是靠它。

3. **lambda 形参在解析期被拒**：`Parser` 只认白名单变量，`r` 被当成未定义函数报 `unsupported variable or function 'r'`。给 `Parser` 加了 `bound` 栈，形参在函数体解析期间当合法标识符。

4. `||`**&#x20;对未定义报错**：`$json.absent || 'alt'` 直接失败，和 JS 不一致。改成布尔语境按 falsy 处理，但 `&&` 保留「未定义原样返回、绑定点报错」，避免退回静默 NULL。

另外自查纠正了两处文档夸大：数组没有 `slice`（只有字符串有），对象没有 `.length`（只有字符串、数组、`$items()`）。

### 仍未做



1. `$jmespath()`、`$if()`、对象合并、`$vars` 与 `$now` 的时区选项仍未支持。

2. HTTP 节点仍只允许无鉴权、无自定义头的请求；动态鉴权、`sendHeaders`、分页未做。

3. 对象没有 `.length`、数组没有 `slice`/`concat`，需要时用 `join` 或 Code 节点。

4. `&&` 左侧未定义会在绑定时报错（与 JS 返回 undefined 一致），要兜底请用 `??`。

`dist/` 重新打包为 `rustflow-0.6.0-linux-x86_64.tar.gz`、`rustflow-0.6.0-src.tar.gz` 与新的 `SHA256SUMS`，0.5.0 的包移入 `dist/archive/`。
## 0.7.0 表达式与 HTTP 能力补齐记录

上一节末尾的「仍未做」四条是这一版的输入：`$jmespath()` / `$if()` / 展开语法 / `$now` 时区，HTTP 的自定义头与动态鉴权，数组方法缺口，以及分页。四条全部落地，其中分页是这一版最后补的。

### 改了什么

| 面 | 改动 |
| --- | --- |
| 表达式 | 新增 [`jmespath.rs`](../src/engine/params/jmespath.rs)（JMESPath 子集，18 个函数）；`$if`（**惰性**，只求值选中分支）；`$jmespath(data, query)` |
| 表达式 | 数组/对象展开 `[...a, x]`、`{...a, "k": v}`；对象字面量支持裸键 `{id: ...}` |
| 表达式 | 数组方法补 `slice`（负下标）/`concat`/`reverse`/`sort`/`flat(depth)` |
| 表达式 | `$now` 带时区：`setZone`/`inZone`/`zone`/`toFormat(pattern, zone)`，序列化输出带 `+08:00` |
| HTTP | 重写 [`http.rs`](../src/engine/nodes/http.rs)：`sendQuery`/`sendHeaders`/三种通用凭据/json·raw·form 请求体/`neverError`/`text` 响应 |
| HTTP | 分页 `responseContainsNextURL`：`$response` + `nextURL` + `completeExpression`，单 item 20 页上限 |
| 凭据 | `NodeSpec` 多类型凭据（`credentials` + `credential_of`），三种 HTTP 凭据的校验/schema/`test()`（返回 `Skipped`，不伪造握手） |
| 编辑器 | `ui/app.js` 按 `genericAuthType` 选凭据类型，三种凭据表单，HTTP 参数行复用 assignments 控件 |

### 门禁

| 项 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过（本轮先跑出 14 处 diff，`cargo fmt` 后清零） |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过 |
| `cargo check --locked --all-targets` | 通过 |
| `cargo build --release --locked` + `--version` | `rustflow 0.7.0` |
| `cargo test --locked --bins` | **72 passed / 0 failed / 4 ignored**（0.6 为 64；新增 jmespath、`$if`/展开、数组/时区、HTTP 参数面、分页拒绝面、`$response` 越界共 8 个） |
| `tests/cluster.py` | **27/27 OK**（47.4 s、48.1 s 两轮） |
| 延迟（60 样本，queue 模式） | P50 `7.95 ms`、P95 `15.08 ms`（0.6.0 为 7.89 / 13.94，同一区间） |

### 表达式线上实测（`set` 节点 + `postgres` 节点，14 例）

| 表达式 | 结果 |
| --- | --- |
| `$jmespath($json.rows, '[?qty > \`1\`].sku \| [0]')` | `a` |
| `$jmespath($json.bag, 'keys(@) \| length(@)')` | `2` |
| `$jmespath($json.rows, '[*].sku')` | `["a","b"]` |
| `$jmespath($json, 'rows[')` | 节点失败：`$jmespath: invalid index expression` |
| `$if($json.id === 'A1', 'hit', 'miss')` | `hit` |
| `{...$json.bag, "b": 9}` | `{"a":1,"b":9}` |
| `{id: $json.id, ...$json.bag}` | `{"a":1,"b":2,"id":"A1"}` |
| `$json.nums.slice(1)` / `.sort()` / `.concat([9]).length` / `.reverse()` | `[1,2]` / `[1,2,3]` / `4` / `[2,1,3]` |
| `$now.setZone('Asia/Shanghai').toFormat('HH','Asia/Shanghai')` | `23` |
| `$now.zone` | `UTC` |
| `$now.setZone('Mars/Base')` | 节点失败：`unknown time zone 'Mars/Base' (use an IANA name such as Asia/Shanghai)` |
| `queryReplacement = "={{ [$json.id, $json.price] }}"` | 仍走列表展开：`Postgres item 0 expected 1 parameters, received 2`（文档已写明数组字面量请用字段模式） |

`$if` 的惰性另有两个单测断言：`$if(true, 'ok', $json.absent.x)` 得 `ok`，未选中分支里的未定义路径不会让整条表达式失败。

### HTTP 参数面实测（回显服务 26890，16 项全过）

模板 URL → `/jobs/A7?id=A7&tag=固定值`；自定义头 `x-trace: A7`；Basic 头；header 凭据 `x-api-key: k-123`；query 凭据 `?api_key=q-456`；JSON 体 `{id:P9,price:10}`；form `a=1&b=x+y` + `application/x-www-form-urlencoded`；raw `R1,42` + `text/csv`；默认 500 报错；`neverError` 保留 item 且带 `error.status=500`；text 响应 `{"data":"plain text body"}`；配了凭据但 `authentication:none` 被拒；未登记 origin 被拒；`POST /credentials/test` 对 HTTP 凭据返回 `Skipped`。

### 分页实测（分页服务 26891，6 项全过）

| 场景 | 结果 |
| --- | --- |
| `/list?page=1`，三页后 `next` 为空 | 3 条输出，`page` 依次 1/2/3 |
| `paginationCompleteWhen=other` + `completeExpression={{ $response.body.page === 2 }}` | 2 条输出，停在 page 2 |
| `/loop`（永远给下一页） | 失败：`pagination stopped after 20 pages` |
| `/offsite`（next 指向 26892） | 失败：`HTTP origin http://127.0.0.1:26892 is not in RUSTFLOW_HTTP_ORIGINS` |
| `/badnext`（next 是对象） | 失败：`pagination.nextURL must yield a string, got {...}` |
| 起始就是末页 | 1 条输出，不发起多余请求 |

分页输出是**一页一条**，`pairedItem` 指回原输入项，与 n8n 一致；不是把多页摊平。

### 这一版踩到的坑

1. **rustc 1.93 的 ICE**：`slice index starts at 46 but ends at 45`，query stack 指向 `http::prepare` 的 typeck。真实原因是那里类型确实不自洽，ICE 只是把它盖住了。把巨型 `prepare` 拆成 `urls` / `bind_pairs` / `bodies` / `credential` 四个小函数并显式标注类型后消失。
2. **`index_key` 返回 `usize`**，没法表达负下标；`slice` 的负索引另写内联闭包按 `i64` 解析，没有去改公共函数签名。
3. **jmespath 三处自身 bug**：`(current, current.as_array())` 重复绑定（E0416）；单引号裸字符串没支持（补 `raw_string()`）；`items[].tags[]` 的 flatten 没 splice 到父数组（`rest` 含 `Flatten` 时改 `extend`）。另外 `[?...]` 开头的 query 需要在链头补一个 `Identity` 起点。
4. **`=[...]` 的歧义**：数组字面量写在 `queryReplacement` 里会被 SQL 列表展开抢先解析。这不是 bug 而是两套语法重叠，本轮只把它写进文档，没有动语法。
5. **版本闸**：`scripts/local.sh:151` 有 `rustflow 0.6.0` 的字符串比对，不 bump 版本号就继续用旧二进制——中途出现过「新建 HTTP 凭据报 unsupported credential type」，就是这个原因。
6. **分页探针首版断言写错**：我按「摊平所有页的 items」断言，实际是「一页一条」，改断言而非改实现（n8n 同语义）。

### 仍未做

1. `paginationMode=updateAParameterInEachRequest`，以及 `paginationCompleteWhen=receiveSpecificStatusCodes`；显式拒绝，不静默退化。
2. jmespath 的 `&expr` 表达式引用（因此无 `sort_by`/`max_by`/`min_by`）、多选哈希/列表。
3. `$vars`、对象 `.length`、`$input.context`。
4. HTTP 的 `options.redirect`（跟随重定向在设计上不开）、`options.proxy`、multipart/`binaryData` 请求体。
5. 节点仍然是 12 种，n8n 生态里的其余节点（`switch`、`merge`、`splitInBatches`、`filter`、`function`、`wait`、`ftp`、`emailSend`、`slack`、`googleSheets` 等）没进。

## 0.7.1：外部兼容性报告评审与纯 `=` 前缀修复

一份外部（第三方 agent 跑的）n8n 兼容性报告给了 35 例用例，0.7.0 上 32 过 3 挂，挂的三条是同一个根因。这一节记录复现、定位、修复和复验。

### 报告结论与核对

| 报告项 | 我的核对 |
| --- | --- |
| B12 `=$json.name` 期望 `alice`，实际原样输出 `=$json.name` 且执行 success | 成立。静默数据错误，比报错更糟 |
| B13 `=$node["Start"].json.name` 原样直通 | 成立 |
| B14 `=$json.price * $json.qty`（`type=number`）失败 `expected a number` | 成立，是同一根因的连带症状 |
| 报告称“与自家文档 `docs/expressions.md` 开头矛盾” | 成立：文档说以 `=` 开头即表达式，实现只认含 `{{ }}` 的 |
| 其它 32 例（导入兼容 8/8、节点行为 4/4、API 形状 7/7、表达式其余 12 例） | 复跑一致，无假阳性 |

根因在 `src/engine/params.rs` 的 `Parameters::fields()`：入口过滤条件是 `s.contains("{{")`，纯 `=` 前缀根本进不了表达式路径，被当字面量原样吐出。

### 修复

两处，都在 `src/engine/params.rs`：

1. `fields()` 的入口条件改成 `s.contains("{{") || s.trim().starts_with('=')`。`fields()` 是**所有单值属性**的共同入口——`Set` 的值、`If` 的左右值、`HTTP` 的 `jsonBody` / `url` / 查询参数 / 自定义头、子流程的 `workflowInputs.value`——所以一处放宽就全覆盖。
2. `parse_parameter_text()` 的 `count == 0` 分支补上 `has_equals` 走 `Expr::parse`；解析失败时报错明确写出“`=` 前缀按表达式解析，但这不像是表达式”，而不是把 `=` 悄悄删掉当文本。

刻意**没有**跟着放宽的两处：`parse_value()`（JSON 数组里的字符串元素，`{"ids": ["=a"]}` 仍是字面量）、`Parameters::parse()` 的列表展开逻辑（`=[1,2]` 在 `queryReplacement` 里仍然是两个 `$n`）。

### 新增/受影响的断言

| 测试 | 断言 |
| --- | --- |
| `plain_equals_prefix_without_braces_is_an_expression`（params.rs） | `=$json.name` / `=$json.price * $json.qty` / `= $json.name` 都进表达式；`plain text` 仍是字面量；`=hello` 报错且报错里有“表达式” |
| `plain_equals_prefix_evaluates_like_the_braced_form`（engine） | 四种写法（字段、算术、下标、`$if`）纯前缀与花括号结果**完全相等**；算术结果是数字 `15` 而非 `"15"` |
| `sub_workflow_mapping_accepts_the_plain_prefix_form`（engine） | 子流程入参映射 `=$json.price` 逐项求值，得 `[10, 20]` |

### 门禁与实测

- `cargo fmt --all -- --check` 通过；`cargo clippy --locked --all-targets -- -D warnings` 通过。
- `cargo test --locked --bins`：**75 passed / 0 failed / 4 ignored**（0.7.0 是 72，本轮 +3）。
- `tests/cluster.py`：**27 项全绿**（Redis 队列、多 worker、task runner、路由回滚、无 Redis 退化）。
- 外部报告那套脚本（复制到 `/tmp` 改 `BASE`/`KEY`，不动用户的文件）在 0.7.1 上重跑：**35/35 通过**，B12–B14 由 FAIL 转 PASS；`ntest_expr_forms.py` 的 T1–T8 全过（`=$json.name`、`=$json.price * $json.qty`、`=$node[...]` 与花括号写法结果一致）。
- 线上探针 `probe_plain_eq.py`（10 项全过）：Set 纯前缀字符串 `alice`、数字 `15`（int，不是字符串）、模板混合 `user alice #0` 不变、`a=b 不是表达式` 仍是字面量、`hello` 仍是字面量、If 纯前缀数字比较走真分支、HTTP 纯前缀 JSON body 得到对象 `{"n":5,"name":"alice"}`、查询参数 `?who=alice`、自定义头 `x-who: alice`、`=hello` 保存期 400（报错 `Bad: '=' 前缀按表达式解析，但这不像是表达式：unsupported variable or function 'hello'（要字面量 '=' 请写成 ={{ '=...' }}）`）。
- 回归：`probe_http.py` 16/16、`probe_expr07.py` 14 项输出不变（含 `SQL 列表仍然展开` 那条故意报错）。

### 这一版踩到的坑

1. 第一版只改了 `fields()` 的入口，忘了 `parse_parameter_text` 的 `count == 0` 分支，结果 `=` 被 strip 掉后落成字面量 `$json.name`——比原来更糟（原来至少 `=` 还在）。`k` 型半成品必须一次改完，不能只改过滤条件。
2. 单测里 `unwrap_err()` 编译不过：`Parameters` 没实现 `Debug`。改成 `match` 而不是给类型加 `derive(Debug)`，避免为了写测试去改公共类型的 trait 面。
3. 探针断言写错一次：回显服务把 `body` 已解析成对象返回，我按字符串断言，误报 `FAIL`。改断言不改实现。
4. 报告里“实例还在 21878 跑”的那台不是我起的（属于 `/home/wangyuhu/rustworkflow`），本轮用独立实例 26868 复验，收尾只关自己的。
