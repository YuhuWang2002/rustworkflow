# 0.8.1：0.8.0 评审 5 个缺陷的修复与复验

`rf08_review/REVIEW.md` 对 `205e104`（tag `v0.8.0`）提了 5 个缺陷。逐条根因、改法、复验命令如下，全部有实测输出。

## 🔴 P0-1 Merge 合流后配对错误

**现象**：`Start → IF → (Left | Right) → Merge(append) → Set(={{ $('Start').item.json.id }})`，输入 `A`、`B` 两行，输出两行都追溯到 `A`。

**根因**：`src/engine/nodes/flow.rs` 旧的 `wrap()` 只做 `first.or(second)`，直接抄上游行自带的 `pairedItem`——那是**上游自己的输入下标**，不是 Merge 的输入端口号。两行合并进同一个输出端口后，端口号与行号信息全丢，`lineage` 只能退化成 `{item:0}`。

n8n 的语义（`packages/core/src/execution-engine/workflow-execute.ts::addPairedItemLineage`）是执行前给每个 item 盖 `{item, input}`，Merge 的 append 直接透传、combine 显式写 `[{item,input},{item,input}]`。

**改法**：`PortItem { idx, json }`（`idx` = 该行在**本输入端口**内的下标）+ `stamp(port, idx)` + `row(json, paired)`（一个来源写对象、多个写数组）。append / chooseBranch / byPosition / multiplex / byFields 全部改成按 `(port, idx)` 逐行重建，不再沿用上游 `pairedItem`。

**复验**（`/tmp/probes_fixed.py`，评审同款工作流）：

```
split-append success ['After','Left','Merge','Right','Route','Start']
  Merge  [{'json':{'id':'A'},'pairedItem':{'input':0,'item':0}}, {'json':{'id':'B'},'pairedItem':{'input':1,'item':0}}]
  After  seen=A / seen=B
```

单元测试 `merge_append_pairs_every_row_with_its_own_input_row`、`merge_position_rows_trace_both_inputs`（合并行 `pairedItem` 同时含 input 0 与 1，`$('Left')`/`$('Right')` 都解析得到）。

## 🔴 P0-2 分支没有数据时下游被静默跳过

**现象**：只喂 1 条满足 IF 的数据，`Merge`、`After` 都不执行，状态仍是 `success`。

**根因**：`src/engine.rs` 展开下游时 `if !has_rows && nodes[next].join.is_none() { return None; }` —— 空端口只通知**直接相连**的 join 节点；中间隔着 noOp/filter 时信号就断了。join 需要几个输入是 `graph.rs::own_runs` 静态预算出来的，凑不齐永远不触发，收尾也没有"还有 join 在等"的检查。

**改法**：
- 待执行队列元素加 `empty` 标志；空分支不执行节点，而是沿该节点**所有输出端口**继续往下投递（`empty_hops` 上限 100000 防环）。
- 下游展开由 `filter_map` 改成 `map`：每个目标、每个端口都收到通知，空端口带 `empty`。
- 循环结束仍有 join 残留 → 报错 `「{node} never ran: input {port} ({got}/{want} arrivals) did not deliver every input」`，不再假 `success`。

**复验**：

```
one-sided success ['After','Left','Merge','Route','Start']   # 0.8.0 是 ['Left','Route','Start']
```

单元测试 `empty_branch_still_reaches_the_join_through_intermediate_nodes`。

## 🟠 P1-3 画布打不开后端能建的多端口工作流

**现象**：多输出 Switch / 双输入 Merge 由 API 创建成功，前端打开报"来源节点或输出端口无效""无效的目标节点或输入端口"。

**根因**：`ui/app.js` 用静态 `nodes[type].outputs` 算端口，导入校验写死 `edge.index === 0`，输入 pin 只渲染一个；后端 `NodeSpec::outputs_of` / `inputs_of` 是动态的。

**改法**：
- 节点元数据里声明 `ports` 规则（`switch` 的输出数 = `rules.values` 长度 + fallback；`merge` 的输入数 = `numberInputs`，仅 `mode=append`，其余 2），前端 `portCount()` 按规则算，**没写参数时回落到节点默认值**（n8n 导出常省略 `mode`）。
- 渲染多个 `.pin.in`（`data-in-port`），连线终点按 `edge.index` 落到对应 pin；拖拽松手落在哪个输入 pin 就连哪个端口，自动连接时选第一个空端口。
- `normalize()` 改为按 `portCount(target,'inputs')` 校验。

**复验**：`tests/ports.mjs`（3 输出 Switch + 2 输入 Merge，Chromium 真跑）：

```
动态端口：3 输出 Switch、2 输入 Merge、拖拽接第 2 个输入端口、保存重开、执行均通过
```

## 🟠 P1-4 真实库测试回归：空结果后下游 SQL 参数报错

**现象**：`sql_pairing_and_empty_results_across_two_stages` 失败，`$json.event_id 不存在（可用 ?? 提供默认值）`。

**根因**：`alwaysOutputData` 补的空 item 是 `{}`，`queryReplacement = {{ [$json.event_id, ...] }}` 里的字段缺失被表达式的"缺失字段报错"策略拦下。但 SQL 参数位就是 n8n 的 `undefined → NULL` 语义，两者冲突。

**改法**：新增 `Expr::eval_lenient` 与 `Parameters::bind_lenient`，**只**给 SQL 参数绑定用（`src/engine/postgres.rs`）。节点字段参数仍严格报错，拼写错误不会被吞掉。字面量内部的降级（`[$json.x]` 里 undefined → `null`、`{a: $json.x}` 里整键丢弃）按 JS `JSON.stringify` 语义处理。

**复验**：真库跑 `cargo test --bins -- --include-ignored`（PGUSER=rfdata / PGDATABASE=business）：

```
test result: ok. 100 passed; 0 failed; 0 ignored
```

## 🟠 P1-5 批量导入缺 name 的节点直接 panic

**现象**：一个批量文件里含有缺 `name` 的工作流，请求断连（`panicked at src/triggers.rs:74`）。

**根因**：`triggers.rs` 里 3 处 `unwrap()` 假定 `nodes` 是数组、每个节点有 `name`/`type`；`api/import.rs` 在图校验失败后仍然继续跑触发器校验。

**改法**：`registrations()` / `start_node()` 全部改 `anyhow!` 错误；preview 里图不合法就不再跑触发器校验，逐条返回 `执行图校验失败：node name must contain 1 to 256 bytes`。

**复验**：`preview` 探针 + 单元测试 `preview_reports_nodes_without_a_name_instead_of_panicking`：

```
{'data': [{... 'errors': [] ...}, {... 'errors': ['执行图校验失败：node name must contain 1 to 256 bytes'] ...}]}
```

## 回归

- `cargo fmt --check` / `cargo clippy --all-targets -D warnings` 干净；`cargo test --bins` **96 passed / 4 ignored**，加真库 `--include-ignored` **100 passed**。
- n8n conformance：`probe_p0 20/20`、`n8n_fixtures 25/25`、`transform_fixtures 5/5`。
- 画布：`tests/editor.mjs` 全过（节点目录断言改为 ≥22，不再锁死数字），新增 `tests/ports.mjs`。

## 仍未按评审口径改的两条（有意为之，写清楚免得被当成漏改）

- **`{{ }}` 不带 `=` 前缀也会求值**：n8n 的 `expression-helpers.ts` 只认 `=`。本引擎两种都认，是为了兼容社区里大量不带 `=` 的导出文件；要严格对齐就把 `Parameters::fields` 里的 `s.contains("{{")` 条件去掉。
- **Code 节点倒序、Aggregate 合流后的 `$('X').item`**：没有显式 `pairedItem` 时按"当前下标"回查，与 n8n 的 `pairedItem` 缺失回退一致（`Rev` 输出的 B 在第 0 行 → 追溯到 Start 第 0 行的 A），不是配对丢失。
