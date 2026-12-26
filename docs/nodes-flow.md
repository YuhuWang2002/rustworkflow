# Transform 与流控节点：参数对照与差异

本文覆盖 0.8.0 的十个节点：`filter`、`sort`、`aggregate`、`limit`、`removeDuplicates`、`splitOut`（`src/engine/nodes/data.rs`）与 `switch`、`merge`、`wait`、`stopAndError`（`src/engine/nodes/flow.rs`）。

参数名与形状对齐 n8n 真实导出（`packages/nodes-base/nodes/Transform/*`、`Merge/v2`、`Switch/V3`），因此**从 n8n 导出的工作流可以直接导入运行**；不支持的分支一律在准入期（`POST /workflows`、`PUT /workflows/{id}`、`/run`）返回明确错误，不做静默回落。

## splitOut

| 参数 | 取值 | 行为 |
| --- | --- | --- |
| `fieldToSplitOut` | 路径 | 必填。数组逐元素展开；对象取 `Object.values`；标量包成一条 |
| `include` | `noOtherFields`（默认）/`allOtherFields`/`selectedOtherFields` | 新 item 是否携带原 item 的其他字段 |
| `fieldsToInclude` | 逗号串或字符串数组 | `include=selectedOtherFields` 时生效，最多 32 个 |
| `options.destinationFieldName` | 字符串 | 也接受顶层 `destinationFieldName`。省略时字段名等于 `fieldToSplitOut`；显式空串且元素是对象时把元素字段**并进** item（n8n 行为） |

- 字段缺失或为 `null`：该条 item 不产出任何输出，也不报错。
- 单节点最多产出 100 000 条，超出即报错（防爆内存）。
- `options.disableDotNotation` 置 true 会被拒绝。

## removeDuplicates

| 参数 | 取值 |
| --- | --- |
| `operation` | `removeDuplicateInputItems`（默认）/`removeDuplicates`（别名）/`removeConsecutiveDuplicates` |
| `compare` | `allFields`（默认）/`selectedFields`（别名 `specifiedFields`）/`allFieldsExcept` |
| `fieldsToCompare` | 逗号串或字符串数组，`selectedFields` 用 |
| `fieldsToExclude` | 逗号串或字符串数组，`allFieldsExcept` 用 |
| `options.removeOtherFields` | true 时输出只留被比较字段 |

`removeItemsSeenInPreviousExecutions`、`clearDeduplicationHistory`、`logic` 需要历史存储，未实现，会拒绝。

## aggregate

| 参数 | 取值 |
| --- | --- |
| `aggregate` | `aggregateIndividualFields`（默认，与 n8n 一致）/`aggregateAllItemData` |
| `destinationFieldName` | 默认 `data`，`aggregateAllItemData` 用 |
| `include` + `fieldsToInclude` / `fieldsToExclude` | `allFields`（默认）/`specifiedFields`/`allFieldsExcept`，只在 `aggregateAllItemData` 下生效 |
| `fieldsToAggregate.fieldToAggregate[]` | 每项 `fieldToAggregate`、`renameField`、`outputFieldName`；`renameField=false` 时忽略 `outputFieldName` |

`options` 里 `includeBinaries`、`mergeLists`、`keepOnlyUnique`、`keepMissing`、`disableDotNotation` 置 true 都会拒绝。

## filter / sort / limit

- `filter`：n8n v2 条件文法（`conditions.options.version=2`），与 `if`、`switch` 共用 `RuleSet`。
- `sort`：`type ∈ {simple, random}`；`sortFieldsUi.sortField[].fieldName` + `order`(asc/desc)，最多 8 个字段；排序稳定，`pairedItem` 跟着走。
- `limit`：`maxItems`（≥0）+ `keep ∈ {firstItems, lastItems}`；`pairedItem` 保留原始索引。

## switch

| 参数 | 取值 |
| --- | --- |
| `mode` | `rules`（默认）。`expression` 未实现，准入期拒绝 |
| `rules.values[]` | 1..16 条，每条是一个 v2 条件组；**规则数即端口数** |
| `options.fallbackOutput` | `none`（默认，不匹配即丢弃）/`extra`（追加一个兜底端口） |
| `options.allMatchingOutputs` | true 时一条数据可发往多个匹配端口 |
| `renameOutput` / `outputKey` | 只影响编辑器显示，运行时忽略 |

端口数由 `NodeSpec::outputs_of` 在构图时算出来，所以 `connections` 里的 port 数与规则数对不上会导致准入失败——与 n8n 行为一致。

## merge

`mode` 只有三种（n8n v2 的 `append | combine | chooseBranch`）：

| mode | 关键参数 | 行为 |
| --- | --- | --- |
| `append` | `numberInputs` 2..=10 | 按端口顺序拼接，`pairedItem` 各自保留 |
| `chooseBranch` | `output ∈ {input1, input2, empty}` | 输出所选端口的全部 item；`empty` 输出**一条空 item**，`pairedItem` 挂上两侧全部 item（`{"item":i,"input":port}`），这样 `$('上游节点').item` 还能继续解析 |
| `combine` | 见下 | |

`combine` 的 `combinationMode`：

- `mergeByFields`（默认）
  - `mergeByFields.values[]`：每行 `{field1, field2}`，两侧字段名可以不同；旧版 `fieldsToMatchString`（逗号分隔、同名）仍兼容。最多 8 对。
  - 匹配字段缺失的那条直接算"不匹配"（n8n 语义）。
  - `joinMode`：`keepMatches`（默认）/`keepNonMatches`/`keepEverything`/`enrichInput1`/`enrichInput2`。
  - `outputDataFrom`：`both`（默认）/`input1`/`input2`。
  - `options.multipleMatches`：`all`（默认）/`first`。
  - `options.clashHandling.values.resolveClash`：`preferInput2`（默认）/`preferInput1`；`addSuffix` 会改写字段名，**拒绝**。`enrichInput2` 未显式指定时偏向输入 1（同 n8n）。
  - `options.clashHandling.values.mergeMode`：`deepMerge`（默认，对象递归、数组按下标对齐）/`shallowMerge`；`overrideEmpty` 保留目标值不被空串/null 覆盖。
  - 一侧完全没数据：`keepMatches` 输出 0 条，`keepNonMatches` 在看的那一侧为空时输出 0 条，`enrichInput1/2` 被补齐侧为空时输出 0 条，其余把有数据那侧**原样**吐出（n8n 早退，不合并、也不加 `_source`）。
  - 两侧都有数据时，`keepNonMatches` + `outputDataFrom=both` 会给每条加 `_source: "input1"|"input2"`。
- `mergeByPosition`：按下标配对；任一侧为空直接返回两侧拼接；`options.includeUnpaired` 控制取 min（默认）还是 max。
- `multiplex`：笛卡尔积，上限 100 000 条。`resolveClash=preferInput1` 时按 n8n 的做法先把两侧换位再套「外层输入 1、内层输入 2」双循环，所以输出顺序也是 `[a, b, a, b]` 而不是 `[a, a, b, b]`。
- `alwaysOutputData: true` 的节点（节点级开关，不是 merge 参数）在 0 条输出时会像 n8n 一样补一条空 item。

0.8.0 早期版本自造的 `combineByFields` / `combineByPosition` / `combineAll` 与 `fieldsToMatchString` 仍作别名保留，但请按上表书写。

引擎侧：merge 是 join 节点（`NodeSpec { join_inputs: true }`），**所有输入端口都到齐**（含"该端口 0 条"的到达信号）才执行，所以 `If` 的某一分支过滤空了也不会把 merge 悬死。runData 里每个输入端口都会留下自己的 `source` 记录（`source[port]`），`$('上游节点').item` 才能顺着 `pairedItem.input` 找到正确的那条数据；没有 `pairedItem` 的行是溯源终点而不是错误。

## wait

| 参数 | 取值 |
| --- | --- |
| `resume` | `timeInterval`（默认）/`specificTime`；`webhook`、`form` 需要持久化唤醒，**拒绝** |
| `amount` + `unit` | `unit ∈ {seconds, minutes, hours, days}`；`amount` 可以是表达式（`={{ $json.secs }}`），非数字报错而不是静默按 1 秒 |
| `dateTime` | `specificTime` 用，ISO 8601 或表达式 |

阻塞上限 30 秒：字面量在准入期就算出来并报错，表达式在执行期算出来再报错。更长的等待要等 `wait_till` + scheduler 唤醒（未实现）。

## stopAndError

`errorType` 只支持 `errorMessage`；`errorObject` 会显式拒绝（本引擎的错误是字符串，不能携带任意对象）。`errorMessage` 支持表达式，缺省文案与 n8n 一致：`This execution was stopped!`。

## 顺带兼容的旧导出形状

- **「编辑字段」(set) 的 pre-1.0 形状**：`parameters.fields.values[]` + `stringValue` / `numberValue` / `booleanValue` / `arrayValue` / `objectValue`，`keepOnlySet` 取反映射到 `includeOtherFields`。n8n 自己靠节点版本迁移在加载时转换，我们直接在准入期认，公开模板里大量老工作流因此能原样导入（`src/engine/nodes/fields.rs::legacy_set`）。

## 已知差异（结构性的，不是缺参数）

1. **对象键顺序**：`serde_json` 未开 `preserve_order`，`Map` 是 `BTreeMap`。`splitOut` 拆对象时按字典序而非插入序输出。开全局 feature 影响所有 JSON 路径，故只在文档记录。
2. **merge 深合并**：对齐 lodash `merge` 的语义（对象递归、数组按下标），但 `addSuffix`（给冲突字段加 1/2 后缀）未实现，准入期显式拒绝而不是静默当 `preferInput2`。
3. **去重的跨执行历史**：`removeItemsSeenInPreviousExecutions` 需要执行历史存储，未实现。
4. **超过 30 秒的等待**：需要持久化唤醒，未实现。
5. **item 的 `json` 必须是对象**：n8n 的测试夹具里有 `{"json": "data"}` 这种字符串 item，本引擎在 code 节点就拒绝（`$json.x` 之类表达式全线按对象语义实现）。
