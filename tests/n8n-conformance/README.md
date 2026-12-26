# n8n 一致性测试（p0 节点）

这三个脚本不是"我相信它应该这样"的自言自语，而是拿 **n8n 自己的源码与官方测试工作流** 当基准，把真实 JSON 灌进 RustFlow 跑。0.8.0 分支第一版提交在这套东西下是 **15/20 失败**，修完才是全绿。

## 前置

```bash
# 1) 一份 n8n 源码（只要 packages/nodes-base 里的节点定义与测试工作流）
git clone --depth 1 https://github.com/n8n-io/n8n /path/to/n8n

# 2) 起一个 RustFlow 实例（脚本会自己拉起 PG/Redis/worker）
RF_LOCAL_INSTANCE=conformance bash scripts/local.sh up

# 3) 每个脚本都读这两个环境变量
export N8N_API_KEY=$(RF_LOCAL_INSTANCE=conformance bash scripts/local.sh key)
export BASE=http://127.0.0.1:20868/api/v1
export N8N_SRC=/path/to/n8n
```

## 三个脚本

| 脚本 | 输入 | 覆盖 | 当前结果 |
| --- | --- | --- | --- |
| `probe_p0.py` | 手写的最小工作流，参数形状逐字抄 n8n 导出 | splitOut(5) / removeDuplicates(3) / merge(5) / aggregate / stopAndError / wait / switch / sort / limit | **20/20** |
| `n8n_fixtures.py` | `n8n/packages/nodes-base/nodes/Merge/test/node/workflow.*.json`，原样导入 | append / chooseBranch(含 `output=empty` 的下游 pairedItem) / mergeByFields 七种 joinMode 与输出面 / mergeByPosition / multiplex / keepNonMatches 空输入 / addSuffix 拒绝 | **25/25** |
| `transform_fixtures.py` | `n8n/packages/nodes-base/nodes/Transform/*/test/workflow.*.json` | Aggregate 四种形态、Limit、RemoveDuplicates 四种 compare、SplitOut 数组与对象 | **5/5** |

唯一的改动是把 n8n 测试专用的 `n8n-nodes-testing.testData` 节点换成等价的 `code` 节点（n8n 运行时也没有这个节点类型），其余节点、连接、参数一个字节都不改。脚本失败时以非 0 退出码结束，可以直接挂 CI。

## 这套测试逼出来的真实缺陷（都已修）

| # | 现象 | 根因 | 修法 |
| --- | --- | --- | --- |
| 1 | merge 收到 `combineByFields` 以外的真实 `combinationMode` 全部按 by-fields 处理 | 自造模式名，与 n8n v2 的 `append|combine|chooseBranch` × `mergeByFields|mergeByPosition|multiplex` 不对齐 | 重写 merge 的解析与执行 |
| 2 | `joinMode=keepNonMatches`、`outputDataFrom`、`multipleMatches`、`clashHandling` 被静默忽略 | 同上 | 全量实现，`addSuffix` 显式拒绝 |
| 3 | 一侧输入整条为空时 merge 直接把节点挂死 | join 节点只等"有数据"的到达 | 引擎对 join 节点空批次也投递（已有测试 `merge_append_joins_branches_even_when_one_is_empty`） |
| 4 | `chooseBranch output=empty` 的下游 `$('上游节点').item` 报 `pairedItem is missing` | 空 item 没挂 pairedItem；且 join 节点 runData 的 `source` 只记最后一次到达 | 空 item 挂两侧全部 `pairedItem`（带 `input` 端口）；`source` 按端口各记一条；没有 pairedItem 的行按"溯源终点"处理而不是报错 |
| 5 | `splitOut` 拆对象字段输出 `{"key":..,"value":..}` | 自造形状 | 改为 n8n 的 `Object.values` + `destinationFieldName` 语义（含空串时并进 item） |
| 6 | `splitOut` 字段缺失直接报错 | 与 n8n 的"该 item 消失、不报错"相反 | 改为产出 0 条 |
| 7 | `removeDuplicates` 只认自造的 `operation`/`compare: allFields` | n8n v2 默认 `removeDuplicateInputItems`，`selectedFields`/`allFieldsExcept` 才是常用路径 | 三种 compare + 别名全部支持 |
| 8 | `aggregate` 的 `include` 三态被忽略；`aggregate` 默认值写成了 `aggregateAllItemData` | 默认值抄错 | 默认 `aggregateIndividualFields`（与 n8n 一致），`include` 三态 + 逐字段 rename |
| 9 | `stopAndError errorType=errorObject` 静默回落成 `errorMessage` | 未校验 | 显式拒绝 |
| 10 | `wait amount` 写成表达式时静默按 1 秒 | build 期直接 `as_f64()` | 改成用 `Parameters` 求值，非数字报错 |
| 11 | 老模板（pre-1.0 set 节点 `fields.values` + `stringValue`）导入被拒 | n8n 靠节点版本迁移转换，我们没有迁移层 | `fields.rs::legacy_set` 直接认老形状 |

## 还没覆盖的

- n8n 的 `nodes-base` 之外（AI/LangChain、集成类节点）不在范围内。
- item 的 `json` 必须是对象：n8n 夹具里存在 `{"json": "data"}` 这种字符串 item，本引擎在 code 节点就拒绝。
