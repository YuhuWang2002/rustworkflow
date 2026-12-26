# 表达式语言

节点参数里以 `=` 开头的字符串是表达式（`{{ }}` 可省略：`=$json.name` 与 `={{ $json.name }}` 等价）。RustFlow 0.6 的表达式是**自研的受限文法**，由 `src/engine/params/expr.rs` 解析成语法树后在 worker 内求值：不发请求、不起脚本进程、不做字符串拼接 SQL。它不是 JavaScript 解释器，也不是 `eval`。

从头到尾只有三件事：解析、取值、绑定成 `$n` 参数。SQL 里的 `{{ }}` 永远不会被拼进语句文本。

0.6 的两处语义变化：**缺失字段不再静默变 NULL，而是报错**（`undefined` 语义）；**补上了 `$now` / `$today` / `$env` / `$items()` / 箭头函数与集合方法**。

## 两种上下文

| 上下文 | 入口 | 规则 |
| --- | --- | --- |
| 单值属性（`Set` 的值、`If` 的左右值、`HTTP` 的 `jsonBody` 与 `url`、子流程的 `workflowInputs.value`） | `Parameters::fields` | 一个属性只产出一个值。**不会**把数组摊平成多个参数 |
| SQL 参数（`options.queryReplacement`） | `Parameters::parse` | 支持 `a, b` 逗号列表、`[...]` JSON 数组，以及 `{{ }}` 逐项展开；SQL 模式才是“多条参数”的唯一入口 |

同一句 SQL 的两个绑定值不能靠数组变多——那是 `field_mode_does_not_expand_syntactic_list` 这条单测在守的边界。

## 语法

字面量：`12`、`1.5`、`"text"`、`'text'`（含 `\n`、`\uXXXX` 转义）、`true`、`false`、`null`、`[a, b]`、`{"key": value}`。

对象字面量的键可以是带引号的字符串，也可以是裸标识符（`{id: $json.id}` 等价于 `{"id": $json.id}`）；需要非标识符字符（空格、`-`、中文）时才必须加引号。

数组与对象都支持展开（0.7 起）：

```
={{ [...$json.tags, "extra"] }}          // 数组展开
={{ {...$json.bag, "b": 9} }}            // 对象展开，后者覆盖前者
={{ {id: $json.id, ...$json.bag} }}       // 裸键 + 展开混用
```

运算符优先级从低到高：

| 级别 | 运算符 | 说明 |
| --- | --- | --- |
| 1 | `r => expr`、`(a, b) => expr` | 箭头函数，只能作为数组方法的实参（最多 2 个形参） |
| 2 | `cond ? a : b` | 三元，`cond` 为真取 `a` |
| 3 | `??` | 左值为 `null` **或未定义**时取右值 |
| 4 | `\|\|` | 左值真则返回左值，否则返回右值（返回**值**，不是布尔） |
| 5 | `&&` | 同上，短路 |
| 6 | `==` `!=` `===` `!==` | `==` 宽松比较，`===` 严格比较 |
| 7 | `<` `<=` `>` `>=` | 两侧都是字符串按字典序，否则转数字 |
| 8 | `+` `-` | `+` 任一侧是字符串则拼接，否则数值相加 |
| 9 | `*` `/` `%` | 除数为 0 直接报错（不像 JS 得到 `Infinity`） |
| 10 | `!` `-` `+` | 一元 |
| 11 | `.name` `[expr]` `(args)` `?.name` `?.[expr]` `?.(args)` | 后缀，支持可选链 |

示例：

```
={{ $json.price * $json.qty }}
={{ $json.id.toUpperCase() + "-" + $itemIndex }}
={{ $json.customer ? $json.customer.name : "匿名" }}
={{ $json.note ?? "" }}
={{ $json.rows[0]['商品 名'] }}
={{ $json.body?.items?.[0]?.sku }}
={{ $json.rows.filter(r => r.qty > 1).map(r => r.sku).join("-") }}
={{ $json.items.reduce((acc, i) => acc + i.amount, 0) }}
```

SQL 参数模式还支持数组与列表写法（单值属性不支持）：

```
=[{{ $json.id }}, 42]
={{ $json.id }}, {{ $json.status }}
```

注意 `=[...]` 在 **SQL 参数属性**里是"列表展开"语法，会变成多个 `$n`。因此数组字面量请放在字段模式（`jsonBody`、Set 值、HTTP 参数值）里；在 `queryReplacement` 里写 `=[1,2]` 得到的是两个参数，不是数组（`=[{{ [...$json.tags,'z'] }}]` 同理）。

## `$if` 与 `$jmespath`（0.7）

```
={{ $if($json.status === "ok", $json.body, null) }}   // 惰性三元，只有被选中的分支求值
={{ $jmespath($json.rows, '[?qty > `1`].sku | [0]') }}
```

`$jmespath(data, query)` 是 JMESPath 子集，实现在 `src/engine/params/jmespath.rs`，不依赖外部运行时：

| 类别 | 支持 |
| --- | --- |
| 取值 | 标识符、`"quoted keys"`、`.链`、`@` |
| 下标与切片 | `[0]`、`[-1]`、`[1:3]`、`[::-1]` |
| 投影 | `[*].field`、`.*`、`[]`（flatten）、`[?cond]` 过滤 |
| 组合 | `\|` pipe、`&&` `\|\|` `!`、比较、括号 |
| 字面量 | `` `json` `` 反引号、`'raw string'` 单引号 |
| 函数 | `length` `keys` `values` `type` `sort` `reverse` `max` `min` `sum` `avg` `contains` `starts_with` `ends_with` `to_string` `to_number` `join` `merge` `not_null` |

不支持：`&expr` 表达式引用（因此 `sort_by` / `max_by` / `min_by` 不可用）、多选哈希 `{a: x, b: y}`、多选列表 `[a, b]` 作为投影结果。上限：query 1024 字符、语法步数 64、嵌套深度 32、函数实参 8 个。语法错在执行期报 `$jmespath: ...`，和 n8n 的报错位置一致（表达式整体在保存时只校验外形）。

## 未定义值（0.6 的语义）

取一个不存在的字段、越界下标、`find()` 没有命中、`first()` 取空列表，得到的都是**未定义**，不是 `null`。

未定义一路传到绑定点就会报错，错误信息带完整路径：

```
$json.absent 不存在（可用 ?? 提供默认值）
$json.body 不存在，无法继续取 .name（可用 ?? 提供默认值）
$json.rows[9] 不存在（可用 ?? 提供默认值）
```

于是 `INSERT ... VALUES ($1)` 不会再因为字段拼错而写进一行 NULL 却报 success——这类事故在 0.5 里是静默的。

三条配套规则：

1. **JSON 里显式的 `null` 仍然绑定成 NULL。** 只有"根本没有这个键"才报错。`{"a": null}` 与 `{}` 是两件事。
2. `??` 和可选链 `?.` 把"未定义"和"null"都当空值处理，所以 `$json.absent ?? 0`、`$json.a?.b` 都是安全的。
3. 布尔语境按 JS 处理未定义：`$json.absent || 'alt'` 得 `'alt'`，`$json.absent ? a : b` 走 `b`，`!$json.absent` 为 `true`，`$json.absent == null` 为 `true`（`=== null` 仍为 `false`）。唯一例外是 `&&`：它返回的是"未定义"本身，绑定点照样报错，不会被悄悄写成 NULL。

想在结果里保留一个可空列，就显式写 `null` 或 `?? null`，不要把"忘了这个字段"交给运气。

## 内置变量

| 写法 | 含义 |
| --- | --- |
| `$json` | 当前项的数据对象（`$json.a.b`、`$json.rows[0].name`） |
| `$itemIndex` | 当前项在本次节点输入批次中的下标，从 0 开始 |
| `$runIndex` | 当前节点在该次执行中的第几次运行，从 0 开始 |
| `$workflow.id` / `$workflow.name` | 当前工作流 |
| `$execution.id` | 当前执行 ID |
| `$input.item.json` / `$input.first()` / `$input.last()` / `$input.all()` | 本节点输入批次；`.all()[i]` 按下标取 |
| `$items()` | 本节点输入的全部项，元素是 `{json}`，可继续 `.map()` / `.filter()` / `.length` |
| `$items("节点名")` / `$items("节点名", 输出端口, 运行序号)` | 指定上游节点某次运行的产出 |
| `$node["节点名"].json` / `.item` | 上游节点的输出。取值走配对关系（见下节） |
| `$( "节点名" ).json` | 与 `$node["节点名"]` 等价 |
| `$now` | 当前 UTC 时间，见下方日期方法 |
| `$today` | 当前日期，`yyyy-MM-dd` 字符串 |
| `$env.NAME` | 环境变量，**默认全部拒绝**，需白名单 |
| `$response` | **只在 HTTP 节点的分页表达式里**存在：`{body, headers, statusCode}`。写在别处会在执行期报错 |
| `Number(x)` / `String(x)` | 显式转换 |

### `$now` 与日期

`$now` 是 DateTime 值，不参与 `+` 运算，用方法读：

| 成员 | 结果 |
| --- | --- |
| `$now.toISOString()` | `2026-12-26T14:57:03.912Z` |
| `$now.toUnix()` / `$now.toMillis()` | 秒 / 毫秒时间戳 |
| `$now.toFormat("yyyy-MM-dd HH:mm")` | 按 token 格式化：`yyyy` `SSS` `MM` `dd` `HH` `mm` `ss` |
| `$now.plus(7, "days")` / `$now.minus(1, "month")` | 平移，单位 `second/minute/hour/day/week/month/year`（可带复数 `s`），月份走自然月加减 |
| `$now.setZone("Asia/Shanghai")` / `$now.inZone(...)` | 换时区，返回带时区的日期；非法时区报 `unknown time zone` |
| `$now.toFormat("HH:mm", "Asia/Shanghai")` | 第二个参数临时指定时区，不改动 `$now` 本身 |
| `$now.zone` | 当前时区名，未设置时为 `UTC` |
| `$now.toISOString()` / `.toISODate()` 等 | 换区后输出带偏移（`+08:00`），不再是硬编码 `Z` |
| `$now.year` `month` `day` `hour` `minute` `second` `timestamp` `iso` | 只读属性，都按该日期自己的时区取值 |

### `$env` 白名单

默认一律拒绝。放开某个变量要在 worker 上配 `RUSTFLOW_EXPR_ENV_ALLOW`，逗号分隔，支持精确名、`PREFIX_*` 前缀和 `*`：

```
RUSTFLOW_EXPR_ENV_ALLOW="REGION,SHOP_*,CURRENCY"
```

即便写进白名单，以下也永远拒绝：`RUSTFLOW_*`、`N8N_*`、`QUEUE_BULL_*`、`DATABASE_URL`、`PG*`，以及名字里含 `KEY` / `TOKEN` / `SECRET` / `PASSWORD` / `PASS` / `CRED` 的变量。这类名字在**保存工作流时**就 400，不会等到执行。凭据仍然只走凭据，不进表达式。

## 方法与属性

只认白名单，其余一律报 `unsupported method`：

| 类别 | 成员 |
| --- | --- |
| 字符串 | `toLowerCase` `toUpperCase` `trim` `trimStart` `trimEnd` `includes` `startsWith` `endsWith` `indexOf` `slice` `substring` `split` `replace` `replaceAll` `concat` `charAt` `padStart` `padEnd` `toString` `join` |
| 数组 | `map` `filter` `find` `some` `every` `reduce` `join`（前六个收箭头函数）；`slice` `concat` `reverse` `sort` `flat`（0.7 补齐） |
| 批次 | `first()` `last()` `all()` `item`（`first`/`last`/`all` 可带下标参数） |
| 日期 | `toISOString` `toUnix` `toMillis` `toFormat` `plus` `minus` `setZone` `inZone` |
| 长度 | `.length`（字符串、数组、`$items()`；对象没有 `.length`） |

参数个数按上表校验，超了报 `wrong number of arguments`。集合方法每次调用最多迭代 10000 项、结果最大 8 MiB，超了直接报错而不是把 worker 拖死。

## 跨节点取值与配对

`$node["Read"].json` 不是"取那个节点的第一项"，而是按 `pairedItem` 溯源：上游第 3 条产出，取的就是上游第 3 次运行的第 3 条。链路实现是 `src/engine/lineage.rs`，上限 100000 个状态。

如果上游存在多条输出且**无法唯一确定**对应关系（例如多个起点各自汇入同一节点），取值会直接报错要求改用显示配对，不猜。对应单测：`linked_follows_runs_ports_and_pair_shapes`、`linked_rejects_ambiguous_paths`。

## 模板字符串

`=` 前缀的字符串可以混排文本和表达式：

```
=Bearer {{ $json.token }}
={{ $json.id }}-{{ $json.region }}
```

整个模板是**一个**参数。单引号、`=` 出现在中间都不会被当成新表达式（`mixed_equals_template_is_one_parameter`）。没有 `=` 前缀却在文本里夹 `{{ }}` 会被拒绝（`bare_mixed_template_suffix_is_rejected`），这与 n8n 要求 `=` 前缀一致。

## 纯 `=` 前缀（0.7.1 起的语义）

`{{ }}` 只是“把表达式嵌进文本”的标记，**不是**表达式本身的必要条件。`=` 后面没有 `{{ }}` 时，整段按表达式解析，和 n8n 一致：

```
=$json.name                 ≡ ={{ $json.name }}          → "alice"
=$json.price * $json.qty    ≡ ={{ $json.price * $json.qty }} → 15（数字，不是 "15"）
=$node["Start"].json.name   ≡ ={{ $node["Start"].json.name }}
=$json.name.toUpperCase()   ≡ ={{ $json.name.toUpperCase() }}
```

三条边界：

- **`=` 后面必须是合法表达式。** `=hello` 会被拒（保存工作流时 400，报错里写明“`=` 前缀按表达式解析”）。0.7.0 及更早把这类串当字面量、悄悄把 `=` 吃掉，属于静默数据错误，已修。
- **要输出以 `=` 开头的文本**，写成表达式返回字符串：`={{ "=raw" }}`。`a=b`（`=` 不在开头）不受影响，仍是字面量。
- **JSON 数组里的元素不跟着放宽**：`{"ids": ["=a"]}` 里的 `["=a"]` 还是字面量，只有“整个字段值以 `=` 开头”才进表达式路径（`plain_equals_prefix_without_braces_is_an_expression`、`plain_equals_prefix_evaluates_like_the_braced_form`）。


## 限制

| 项 | 上限 | 触发后果 |
| --- | --- | --- |
| 单条表达式长度 | 10000 字符 | 准入失败 |
| AST 深度 | 32 层 | 准入失败 |
| 运算符/括号类字符 | 256 个 | 准入失败 `expression too complex` |
| 模板预扫描的括号与访问链深度 | 64 层 | 准入失败 |
| 一个模板串内的 `{{ }}` | 64 个 | 准入失败 |
| 箭头函数形参 | 2 个 | 准入失败 |
| 单次集合方法迭代 | 10000 项 | 执行失败 |
| 单次绑定 | 256 个参数、1024 个表达式、100000 个值、8 MiB | 准入或执行失败 |
| 单条求值结果 | 序列化后 8 MiB | 执行失败 |
| `$jmespath` query | 1024 字符、64 步、32 层、8 个实参 | 执行失败 |

所有语法错误在**保存工作流时**报 400，不会留到执行期才炸。运行期才会出现的是值相关错误：未定义路径、除零、下标非整数、`$env` 未放行。

## 与 n8n 的差异

表达式是子集，不是兼容层。已知差异：

| 项 | n8n | RustFlow 0.7 |
| --- | --- | --- |
| 引擎 | 真 JS（沙箱 + `tournament` 改写） | 自研文法 + 白名单 |
| 日期时间 | `$now`、`$today`、`$now.minus(7,'days')`、`setZone` | 支持同一组写法，含 `setZone` / `inZone` / `toFormat` 第二参 |
| 环境变量 | `$env`、`$vars` | 支持 `$env`，但默认全拒、要白名单，敏感名准入即拒；无 `$vars` |
| 集合函数 | `$items("Node")`、`$jmespath()`、`$if()` | 支持 `$items()` / `$jmespath()`（子集，无 `&expr`）/ `$if()`（惰性） |
| 数组方法 | 任意 JS 数组方法 | 白名单：`map/filter/find/some/every/reduce/join/slice/concat/reverse/sort/flat` |
| 缺失字段 | 得到 `undefined`，多数节点报错 | **报错**（带路径），`??` / `?.` 可兜底 |
| HTTP URL | 支持 `{{ }}` 插值 | 支持单表达式或模板，每个 item 各自校验来源 |
| `+`、`/` 边界 | 除 0 得 `Infinity` | 除 0 报错 |
| 变量赋值 | Code 节点里任意 JS，另有 `$vars` 全局 | 不支持，表达式无副作用 |

缺失字段报错这一条是 0.6 的核心取舍：宁可让一次执行红掉，也不要往库里写一行 NULL。对"确实可能没有"的字段写 `?? 默认值`，对"必须有"的字段让它报错。

需要真正的任意计算时，用 Code 节点（QuickJS / Python / Rhai），不要指望表达式。

## 迁移建议

1. SQL 里不要拼字符串，保留 `$1, $2`，值走 `options.queryReplacement`。
2. 从 0.5 升上来时先搜 `={{ $json.`，把可能缺失的字段补 `??`；剩下的报错就是原来被静默写进 NULL 的那些。
3. 跨节点引用优先 `$node["上游"].json`；需要整批数据时 `$node["上游"].all()` 或 `$items("上游")`。
4. 日期算账直接用 `$now.minus(7, "days").toFormat("yyyy-MM-dd")`，不必再绕 SQL `now()`。
5. HTTP 动态路径可以直接写 `=https://api/jobs/{{ $json.id }}`，但每条解析出来的 origin 都必须在 `RUSTFLOW_HTTP_ORIGINS` 里。
