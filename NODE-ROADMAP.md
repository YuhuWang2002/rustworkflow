# 节点补齐路线：先算清楚"节点数"到底值多少

结论先放这里：**不要按 n8n 的 300 个节点清单去抄。** 一份对 n8n.io 全部 10,957 个公开模板的普查给出了很硬的分布——1,064 种节点类型里，**前 10 种占了全部节点实例的 49.5%，前 20 种占 65.2%，其余 1,044 种共享剩下的 34.8%**。而且排名第一的不是任何集成节点：

| 节点类型 | 出现在多少模板里 | 总使用次数 |
| --- | --- | --- |
| `code`（手写 JS） | 54.1% | 16,628 |
| `set`（改字段） | 52.5% | 12,806 |
| `httpRequest` | 50.3% | 15,182 |
| `if` | 45.1% | 9,099 |
| `agent`（LangChain） | 33.9% | 5,657 |
| `googleSheets` | 33.0% | 8,494 |
| `lmChatOpenAi` | 23.6% | 4,254 |
| `gmail` | 20.5% | 3,627 |
| `merge` | 19.6% | 3,139 |
| `webhook` | 18.1% | 2,341 |
| `slack` | 14.9% | 2,599 |

也就是说：**"很多节点可复用"这个优势，真正被用到的部分只有二三十种，其中一半是通用能力，不是集成。** 竞争力不在节点数量，在四个地方：通用能力的完备度、一个能顶几百个集成的带认证 HTTP、少数高价值垂直集成（对中国用户不是 Google 全家桶）、AI 编排。

## 我们现在的位置

对照上表，rustflow 0.4 的 12 种节点：

| n8n 高频节点 | 我们 | 说明 |
| --- | --- | --- |
| `code` 54.1% | ✅ | JS / Python / Rhai 三种，沙箱 + ops 预算 |
| `set` 52.5% | ✅ | 绑定表达式 |
| `httpRequest` 50.3% | ⚠️ **不可用** | `src/engine/nodes/http.rs` 直接拒绝 `sendHeaders` / `sendQuery` / 任何 `authentication` / 任何凭据，只能"无认证静态 URL" |
| `if` 45.1% | ✅ | 两个输出端口 |
| `webhook` 18.1% | ✅ | 白名单请求头、三种响应模式 |
| `merge` 19.6% | ✅ 0.8.0 | `append` / `chooseBranch` / `combine`（`mergeByFields`、`mergeByPosition`、`multiplex`）+ 五种 `joinMode`、`outputDataFrom`、`multipleMatches`、`clashHandling`（2–10 输入端口，等齐所有分支再执行，`pairedItem` 溯源延续） |
| `agent` 33.9% / `lmChatOpenAi` 23.6% | ❌ | 无 |
| `googleSheets` 33% / `gmail` 20.5% / `slack` 14.9% | ❌ | 无，且不建议自己写（见下） |
| `filter` / `sort` / `aggregate` / `limit` / `removeDuplicates` / `splitOut` | ✅ 0.8.0 | Transform 六件套，纯 JSON 变换，参数形状对齐 n8n 导出格式（`nodes-base/nodes/Transform/`） |
| `switch` | ✅ 0.8.0 | 规则数即输出端口数，支持 fallback 端口与 allMatchingOutputs，与 `if` 共用 v2 条件文法 |
| `wait` | ✅ 0.8.0 | 阻塞 ≤ 30 秒（timeInterval / specificTime）；更长等待需要调度器唤醒，暂未实现 |
| `splitInBatches` | ❌ | 依赖执行挂起/唤醒机制（`wait_till` + scheduler），随 P0 第 4 条的完整版一起做 |
| `executeWorkflow` | ✅ | 参数对齐 n8n 导出格式（`__rl` id、`workflowInputs` 映射、`mode`、`waitForSubWorkflow`），内联执行、递归上限 5 层 |

**最重要的一条判断：`httpRequest` 的认证是当前性价比最高的一个改动。** n8n 自己也是这么定位的——没有专用节点时，"一次配置好的请求"就能接任何 REST API。我们把认证、header、query 全禁掉，等于把 n8n 500+ 集成的兜底路径砍了，用户遇到没实现的 SaaS 就只能放弃。修这一处，比新写 20 个集成节点有用。

## 分四层补，按收益排序

### P0 · 引擎能力（1–2 周）：让画布能表达真实逻辑 —— 0.8.0 已落地大半

都是纯数据处理或引擎小改，复用现有 `NodeSpec` 注册表，单个节点 60–150 行 + 单测：

1. **Transform 六件套** ✅：`filter`、`sort`、`aggregate`、`limit`、`removeDuplicates`、`splitOut`（`src/engine/nodes/data.rs`）。
2. **`switch`** ✅：if 的多路版本（n8n 里按规则集输出 N 路），端口数由规则数决定；引擎新增 `NodeSpec::outputs_of` 动态端口。
3. **显式 `merge`** ✅：`append` / `chooseBranch` / `combine`（`mergeByFields` / `mergeByPosition` / `multiplex`，五种 `joinMode`、`outputDataFrom`、`multipleMatches`、`clashHandling`），引擎新增 `inputs_of` + `join_inputs`（等齐所有输入再执行），`pairedItem` 溯源延续（`src/engine/nodes/flow.rs`，参数对照见 `docs/nodes-flow.md`）。
4. **`wait`** ⚠️ 部分：秒级/到时间点的阻塞等待（上限 30 秒）已实现；"超过则落 `wait_till` 由 scheduler 唤醒"暂缓，与已有 `rf_executions.wait_till` 列对齐后再补。
5. **`splitInBatches`** ❌：分批，依赖 4 的唤醒机制，随完整版一起做。
6. **`executeWorkflow`** ✅：已在 0.7 之前完成（子流程调用，递归深度与执行预算有上限）。
7. **`stopAndError`** ✅ / **`errorTrigger`** ❌：stopAndError 按 `errorMessage` 终止执行；errorTrigger 需要 master 侧失败钩子，暂缓。

做完这一层，`code + set + http + if + merge + switch + transform` 这套组合已覆盖普查里约 65% 的节点实例所表达的流程形状。

### P1 · 通用集成（2–3 周）：一个顶一片

1. **HTTP 解锁**（最高优先）：`sendHeaders`、`sendQuery`、`authentication ∈ {headerAuth, bearer, basicAuth, queryAuth, oAuth2}`，复用已有凭据加密表；OAuth2 需要 refresh token 轮换 + 并发刷新去重（`hashtextextended` 咨询锁那套现成的）。
2. **HTTP 的分页与治理**：`pagination ∈ {page, offset, cursor}` + `retryOnFail`（已支持）+ 429/Retry-After 退避 + 每秒请求上限。这是把"能调 API"变成"能同步一整张表"的关键。
3. **`redis`**：get / set / incr / publish / subscribe（我们自己的队列就是 Redis，协议现成）。
4. **S3 兼容对象存储**：一套 S3 协议覆盖 AWS S3 / 阿里云 OSS / 腾讯云 COS / MinIO。
5. **`emailSend`（SMTP）+ `emailReadImap` 触发**：普查里 `emailSend` 5.3%、`gmailTrigger` 3.5%，通用协议一次覆盖。
6. **`mongoDb`**、**`graphQl`**：文档型与 GraphQL 是剩下的高频形态。
7. **通用轮询触发器（Generic Polling Trigger）**：任意 REST + 游标字段 + 去重键，替代"每个 SaaS 一个 trigger 节点"的长尾，把 `googleSheetsTrigger` 这类需求压到一个节点里。

### P2 · 中国区差异化（3–4 周）：n8n 的空白，我们的主场

这一层才是"竞争力"三个字真正的落点——上面那些是追赶，这一层是对手不会做：

- **飞书**：发消息、多维表格读写、审批发起/查询、日历、云文档。我们这套系统本身就跑在豆包/飞书场景里，用户手上就是这些。
- **企业微信 / 钉钉**：群机器人 + 应用消息 + 审批。
- **抖音开放平台 / 抖店**：订单、商品、退款事件（配合 webhook 触发）。
- **微信支付 / 公众号**：支付回调、模板消息。
- **高德 / 百度地图、阿里云 OSS、腾讯云 COS**。
- **豆包 / 火山方舟（Ark）**：LLM 与向量化，见 P3。

价格：每个 2–5 天，成本大头不在协议而在错误码映射与文档。

### P3 · AI（2–3 周，但要先改端口模型）

普查里 55.5% 的模板含 LangChain 节点，`agent` 一个类型就占 33.9%。但 n8n 的 agent 不是"一个节点"，是**子节点拓扑**：模型、工具、记忆、输出解析器各自作为节点，连到 agent 的 `ai_languageModel` / `ai_tool` / `ai_memory` 输入端口。我们的引擎目前只有 `main` 一种端口，先做端口类型扩展，否则做出来只能是一次性 prompt 节点。

顺序：

1. 端口类型（`main` + `ai_languageModel` / `ai_tool` / `ai_memory`），3–5 天，是这一层的前置。
2. **Chat Model 节点（OpenAI 兼容）**：`base_url` + `model` + `apiKey`，一套代码覆盖豆包 / DeepSeek / Qwen / Ollama。这比"给每个厂商写一个节点"高一个数量级。
3. **Agent + Tool**：把任意已注册节点暴露成 tool（用 `NodeSpec` 的 editor 元数据自动生成 tool schema，这是注册表设计的红利）。
4. **Text Splitter + Embeddings + pgvector 检索**：我们已经有 Postgres，pgvector 是零新增依赖的向量库。

## 不建议做的（明确写下来，省得以后争论）

- **Google Sheets / Gmail / Slack / Telegram / Notion / Airtable 的完整节点**：这些是 n8n 的存量优势，用户迁移成本低、OAuth 应用审核周期长，我们做出来也只是"平替"。用 P1 的 HTTP + OAuth2 兜住 80% 场景即可。
- **长尾 SaaS（Salesforce / HubSpot / Jira / Zendesk 这类）**：n8n 社区三个月从 1,075 个节点涨到 1,357 个（平均每天新增 6.6 个），长尾靠生态而不是靠我们写。
- **抄 300 个节点目录本身**：节点数是最容易被"看起来很强"骗过去的指标，而普查数据说明 1,044 种类型只占 34.8% 的使用量。

## 真正的护城河：外部节点协议，而不是节点数量

既然长尾必须靠生态，那要做的不是节点，是**让别人能写节点**：

- 把现有的 task-runner 协议（子进程 + JSON 帧 + 沙箱）升级成通用的 **node runner 协议**：输入 `items + parameters + credentials 句柄`，输出 `items`，节点用 Python / TS / WASM 写，声明式描述（类型、参数 schema、输出端口、凭据类型、editor 元数据）。
- 与 `REGISTRY` 对齐：外部节点和内置节点在 `/node-types`、编辑器、执行器里是同一等公民。
- 这样"节点数量"的问题就变成了"协议 + 文档 + 示例"的问题，社区能替我们长尾，我们只维护协议和 P0/P1 的核心。

我的建议是：**第一版 6 周只做 P0 + P1 的 1、2 两项 + P3 的 1、2，加上一个最小可用的外部节点协议**。这套组合打的是"能搭真实流程 + 能接任何 API + 能跑 AI + 长尾可扩展"，比补 50 个集成节点更能拉开差距。
