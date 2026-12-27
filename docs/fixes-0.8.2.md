# 0.8.2 · 对 `rustflow-0.8.1-review.zip` 的核实与修复

评审对象：`038776f`（v0.8.1）。评审包：`rf081_accept/`（`ACCEPTANCE.md` + `verify_pairing.py` + `check.py` + `probes.py` + `tests/two-pins.mjs` + `evidence/*`）。
本轮结论：**5 条里 4 条成立、已修；1 条是已知行为，保留并在下面写清楚口径。** 另有 1 处评审的严重性描述与实际证据不符，一并说明。

## 一句话结论表

| # | 评审结论 | 核实 | 处置 |
|---|---|---|---|
| ① P0 | 同一输入端口收到多批/多来源数据时，Merge 追溯错记录 | **成立**（`verify_pairing.py` 10 例里 7 例失败，稳定复现） | 已修，10/10 通过 |
| ② P0 | 只连 Merge 输入 1 时报 `source[1] is missing` | **成立** | 已修，`input-gap` 场景 `(A,A)(B,B)` |
| ③ P1 | 同一输出接同一 Merge 两个输入端口被拒 `duplicate connection`，保存后只剩输入 0 | **成立** | 已修，`two-pins` 建/跑/保存/重开全对 |
| ④ P1 | Aggregate 汇总 A、B 后 `$('Start').item` 安静返回 A | **成立**（与 n8n 不一致） | 已修，改为报歧义 |
| ⑤ — | Code 倒序按序号回退、`{{ }}` 不带 `=` 仍求值、字面量内缺字段降级 | 前两条**是设计选择**，第三条是 JS `JSON.stringify` 语义 | 不改，口径见文末 |

评审说"真实 SQL 演示 A 被写成 B"——它给的 `evidence/sql.log`、`sqlcheck.py` 里全是 `SELECT`，**没有一条写库语句**，所以不存在"已经写错行"的事实；错的是**配对推导**，一旦下游换成 `UPDATE ... WHERE id = {{ $('Start').item.json.id }}` 就会写错行。这个风险判断成立，只是证据只能证明配对错，不能证明库被写坏。修完之后同一条链路推出来的是 `('A','A')`。

## 🔴 P0-1 同一端口多批数据时 Merge 追溯错记录

**现象**：`Start → IF → {Left, Right} → Merge → Set`，输入 A、B 各走一支，Merge 后 `{{ $('Start').item.json.id }}` 得到 A、A（应为 A、B）；`sql-multi-run-left/right` 直接报 `Route run 0 port 1 item 0 is out of bounds`。

**根因**（0.8.1 的实现）：合流缓冲按端口把行**追加成一个平铺列表**统一编号，而 `source` 每个端口只留"最后一次到达的节点 + run"。同一个端口被喂第二批数据时，后一批把前一批的来源覆盖掉，于是 `pairedItem {item:0, input:0}` 被解析到别人的行上——这在写库场景就是拿 B 的 key 去改 A 的行。

**改法**（`src/engine.rs`）：
- `type JoinBuffer = (Vec<Value>, Vec<usize>, Vec<Vec<Value>>)`，第三项从"每端口一个 `Option` 来源"改成"每端口**逐行**来源列表"；空端口默认 `vec![Vec::new(); expected.len()]`，端口下标不再被压缩。
- 缓冲每一行时按 `offset` 记 `{previousNode, previousNodeRun, previousNodeOutput, item: offset}`，行与来源一一绑定。
- 合流时 `source[i]` 写成 `{"previousNode": 首行…, "previousNodeRun": …, "previousNodeOutput": …, "rows": [每行来源]}`；该端口没数据就写 `Value::Null`（**不再 `flatten`**，端口 0/1 的位置必须保住）。

**改法**（`src/engine/lineage.rs`）：新增 `source_for(task, input, item) -> Result<(&Value, usize), String>`——有 `rows` 就按 `item` 取那一行自己的来源和**它原来的行号**，越界报 `source[{port}] has no record for item {item}`；`trace_targets` 用它返回的 `item` 继续向上走。

**复验**：

```
$ python3 verify_pairing.py --port 17868
PASS v0 sql-control / sql-incorrect / sql-multi-run / sql-multi-run-left / sql-multi-run-right
PASS v1 sql-control / sql-incorrect / sql-multi-run / sql-multi-run-left / sql-multi-run-right
0 of 10 failed          # 0.8.1 是 7 of 10 failed
```

```
$ python3 check.py
same-port        success  [('A','A'), ('B','B'), ('A','A'), ('B','B')]   # 0.8.1: (A,B)…
same-port-first  success  [('A','A')]                                   # 0.8.1: (A,B)
multi-run-first  success  [('A','A')]                                   # 0.8.1: (A,B)
```

## 🔴 P0-2 只连一个输入端口时 `source[1] is missing`

**根因**：`join_source = sources.into_iter().flatten()` 把空槽压掉了，端口 1 的来源落到下标 0，端口 1 变成缺失。

**改法**：`source` 数组固定按 `expected.len()` 生成，没数据的端口放 `Value::Null`；`source_for` 只在端口显式有行时才走逐行分支。这同时修掉了"只有一个分支连 Merge 就报错"的可用性问题。

**复验**：`input-gap success [('A','A'), ('B','B')]`（0.8.1 是 `source[1] is missing`）。

## 🟠 P1-3 同一输出接同一 Merge 的两个输入端口

**根因**：`graph.rs` 的连线去重只比"目标节点"，`Start → Merge:0` 和 `Start → Merge:1` 被判成重复。

**改法**：连线身份改成 `(源, 输出端口, 目标, 输入端口)`，只有四元组完全一致才报 `duplicate connection: {source} -> {target} input {n}`。

**复验**：`two-pins success [('A','A'),('B','B'),('A','A'),('B','B')]`；Chromium 里用评审自己的 `tests/two-pins.mjs` 跑：拖出第二条线 → 6 条边 → 保存 → `saved targets [ 0, 1 ]`（0.8.1 保存报错、重开只剩 `[0]`）。截图见 [`docs/evidence/two-pins-082.png`](evidence/two-pins-082.png)。

顺带把这条场景**写进自家回归**：`tests/ports.mjs` 增加"同一个输出拖到同一个 Merge 的第 2 个输入端口 → 边数 6→7 → 保存 → 重开仍是 7 条 → `connections.Left.main[0]` 里 `Merge` 的 index 为 `[0,1]`"。

## 🟠 P1-4 Aggregate 合流后静默取第一行

**根因**：`src/engine/nodes/data.rs` 的 Aggregate 固定写 `pairedItem: {item: 0}`，把 N 条输入压成"第 0 条"。

**改法**：按 n8n `nodes-base/nodes/Transform/Aggregate/Aggregate.node.ts`（`aggregateIndividualFields` 与 `aggregateAllItemData` 两个分支）的写法，输出 `pairedItem = [{item:0} … {item:n-1}]`（只有 1 条输入时仍是对象，保持老行为）。链路上行时 `linked()` 报 `ambiguous lineage for Start: 2 possible items`，并带上可操作提示：改用 `$('Start').all()` 或先按记录拆开。

**复验**：`aggregate-link error ambiguous lineage for Start: 2 possible items（这一行合并了多条记录，`$('Start').item` 指向不唯一；改用 `$('Start').all()` 或先按记录拆开）`（0.8.1 是安静返回 A）。

## ⑤ 三条"已知行为"的处置口径

- **Code 节点倒序返回、按序号回退**：不修。n8n 在 `pairedItem` 缺失时同样按当前 item 下标回查，`Rev` 输出的 B 在第 0 行 → 追溯 Start 第 0 行的 A 是 n8n 原生语义，不是配对丢失。要精确配对就靠节点显式写 `pairedItem`：Merge/Union/Aggregate/SplitOut 这些都是显式写的，Code 节点没有显式 `pairedItem` 时按 n8n 同款下标回退。
- **`{{ }}` 不带 `=` 也求值**：不修，属于有意兼容。n8n 的 `expression-helpers.ts` 只认 `=`；本引擎两种都认，是为了吃下社区里大量省略 `=` 的导出文件。严格对齐只需删掉 `src/params.rs` 里 `Parameters::fields` 的 `s.contains("{{")` 分支，代价是存量工作流大面积失效，所以保留，并且这里写明。
- **字面量内缺字段降级**：不修。`[$json.x]` 里 `undefined → null`、`{a: $json.x}` 里整键丢弃，是 JS `JSON.stringify` 的语义；节点字段参数本身仍然严格报 `$json.missing 不存在（可用 ?? 提供默认值）`。

## 本轮新增回归测试（`src/engine/tests.rs`，5 个）

| 测试 | 覆盖 |
|---|---|
| `merge_traces_rows_when_one_input_port_receives_several_batches` | 同端口两批（v0/v1 双跑），期望 `["A","B","A","B"]` |
| `merge_traces_rows_through_a_node_that_ran_twice` | 中间节点跑两次 + `Limit 1`，期望 `seen = A`（v0/v1） |
| `merge_with_only_the_second_input_connected_keeps_the_port_index` | 端口 1 单独接入不被压成端口 0 |
| `aggregate_reports_ambiguous_source_instead_of_the_first_row` | 断言错误含 `ambiguous` 与 `Start` |
| `same_output_may_feed_two_input_ports_of_one_merge` | 合法拓扑 `validate` 通过；四元组完全重复仍报 `duplicate connection` |

## 回归全量

```
cargo fmt --check                                    # FMT_OK
cargo clippy --all-targets -- -D warnings            # Finished（无告警）
cargo test --bins                                    # 101 passed; 0 failed; 4 ignored
PGUSER=rfdata … cargo test --bins -- --include-ignored  # 105 passed; 0 failed
probe_p0.py           20/20
n8n_fixtures.py       25/25
transform_fixtures.py  5/5
tests/editor.mjs      通过（节点目录 ≥22）
tests/ports.mjs       通过（含"同一输出接两个输入端口"新断言）
reviewer/two-pins.mjs 通过（saved targets [0, 1]）
verify_pairing.py     0 of 10 failed
check.py              15 组探针全部符合预期（含 9 个合流拓扑），aggregate-link 报歧义
```

## 环境与复验命令

```bash
cd ~/rustflow_v4_candidate
RF_LOCAL_INSTANCE=rf082 bash scripts/local.sh up       # 17868 / 17869 / 55449 / 16389
. .local/rf082/env
export BASE=http://127.0.0.1:$HTTP_PORT/api/v1 N8N_API_KEY=$N8N_API_KEY
unset http_proxy https_proxy all_proxy
python3 tests/n8n-conformance/probe_p0.py
python3 /tmp/accept082/verify_pairing.py --port $HTTP_PORT   # 评审脚本副本
ln -sfn /tmp/ui/node_modules node_modules
RF_URL=http://127.0.0.1:$HTTP_PORT node tests/ports.mjs
RF_LOCAL_INSTANCE=rf082 bash scripts/local.sh down
```

评审包里 `probes.py` 把端口和 key 写死成 `24868` / `scripts/review08.sh`，跑之前把 `API(24868,'scripts/review08.sh')` 换成 `API(int(os.environ['HTTP_PORT']),'scripts/local.sh')`、`self.key` 读 `N8N_API_KEY` 即可，其余一字未改。
