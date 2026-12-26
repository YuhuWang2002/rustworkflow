# PostgreSQL 读写节点

RustFlow 支持 [n8n Postgres 节点的 Execute Query 操作](https://docs.n8n.io/integrations/builtin/app-nodes/n8n-nodes-base.postgres/)。同一节点类型可以执行查询、插入、更新、删除、冲突更新和可在事务内执行的 DDL。导入 n8n 工作流前，请把表单式操作改为 `executeQuery`。每个节点只接受一条 SQL 语句。

## 配置业务库

用 `POST /api/v1/credentials` 保存类型为 `postgres` 的凭据。把响应中的 `id` 填入节点的 `credentials.postgres.id`。master 和每个 worker 都需要能解析示例中的主机名，密码请替换为实际值。

```json
{
  "name": "orders-db",
  "type": "postgres",
  "data": {
    "host": "db.example.com",
    "port": 5432,
    "database": "orders",
    "user": "workflow",
    "password": "<业务库密码>",
    "ssl": "require"
  }
}
```

- `host`、`database`、`user` 必填。仅支持 TCP 连接。端口默认 5432，密码默认空字符串。
- `ssl` 默认 `disable`，仅宜用于本地隔离测试。`allow` 优先使用 TLS，服务器不支持 TLS 时可能回退明文。`require` 强制 TLS 并校验证书和主机名，建议跨主机部署使用该模式。
- 默认使用内置公共 CA 列表。可以通过 `caCertificate` 提供一组受信任的 PEM 证书来替换它。客户端证书认证要求同时提供 PEM 格式的 `clientCertificate` 和未加密的 `clientPrivateKey`。不支持 `allowUnauthorizedCerts: true` 或 SSH 隧道。
- 连接权限来自业务库用户。读写节点可选不同凭据，请只授予必要的表级权限，避免授予工作流访问队列、凭据表或 PostgreSQL 管理功能的权限。只将编辑权限给可信用户。凭据创建时检查字段，实际连通性由 worker 执行时验证，也可以通过凭据测试接口在 master 上检查。
- 每次节点执行独占一个连接。不同节点间不共享会话或临时表。n8n 的 `maxConnections` 不控制这里的连接数，请根据 worker 并发度设置数据库的连接预算。

## 从输入到写入

假设业务表已存在，且 `order_id` 是主键。上一个节点输出 `{"order_id":42,"status":"paid"}` 时，下列节点可重复执行，重复投递相同内容不会增加行数。

```json
{
  "name": "保存订单",
  "type": "n8n-nodes-base.postgres",
  "typeVersion": 2.6,
  "position": [400, 240],
  "credentials": { "postgres": { "id": "<凭据 ID>", "name": "orders-db" } },
  "parameters": {
    "operation": "executeQuery",
    "query": "INSERT INTO orders (order_id, status) VALUES ($1::int, $2::text) ON CONFLICT (order_id) DO UPDATE SET status = EXCLUDED.status RETURNING order_id, status",
    "options": {
      "queryReplacement": "={{ [$json.order_id, $json.status] }}",
      "queryBatching": "transaction"
    }
  }
}
```

若数据来自 Webhook 的 JSON 正文，可使用 `$json.body.order_id`、`$json.body.status`。只读查询可以改写为 `SELECT order_id, status FROM orders WHERE order_id = $1::int`，并只绑定一个参数。SQL 正文中禁止嵌入 `{{ ... }}`。参数通过 PostgreSQL [预处理语句](https://www.postgresql.org/docs/current/sql-prepare.html) 绑定。将表名、列名和排序方向固定写在 SQL 中，值用不带引号的 `$1`、`$2` 等占位。参数类型推断不明确时应加显式类型转换。

## 事务和结果

| 设置 | RustFlow 的行为 |
| --- | --- |
| `queryBatching: "transaction"` | 每个输入项执行一次，同一批次在一个事务中按顺序执行。提交前任一项失败，整批回滚。 |
| `queryBatching: "single"` 或省略 | 同样按输入项绑定并在一次事务中提交，复用一条预处理语句。不会拼接 SQL 文本。 |
| `queryBatching: "independently"` | 每项单独提交。遇错停止，此前已成功的写入会保留。 |
| `largeNumbersOutput: "text"` 或省略 | BIGINT、NUMERIC 输出为字符串，以保留大整数和小数精度。设为 `"numbers"` 可输出数字，但高精度值可能舍入。 |
| `replaceEmptyStrings: true` | 空字符串参数转换为 SQL NULL。 |

事务范围限于**同一节点的本次调用**。某个节点已提交但 worker 未能写回状态时，任务可能被重新执行。建议用业务唯一键、幂等更新或唯一事件表处理重试。不要在节点中手动执行事务控制语句。工作流取消不会撤销已经提交的操作。

查询结果逐行输出。空查询结果和 `RETURNING` 未返回行时都产生零项。无返回列的写入每次产生 `{"success":true}`，即使影响行数为零。需要确认实际修改的数据时，请使用 `RETURNING`。同名列会覆盖前值，联表查询应为列指定唯一别名。

常用整数、浮点数、布尔值、文本、JSON、JSONB、UUID、日期时间、BYTEA、枚举和一维数组可直接读取。带时区的时间以 UTC 输出，BYTEA 为带 `\x` 前缀的十六进制字符串。自定义复合类型、多维数组等可在 SQL 中转为 `text` 或 `jsonb`。对象参数可使用 `$1::jsonb`，数组参数可使用 `$1::int[]` 或 `$1::jsonb`。

## 资源和排查

每次节点输出最多 5000 行，所有行序列化后的 JSON 合计不超过 4 MiB，单条原始行也受 4 MiB 限制。连接超时 10 秒，单条语句超时 60 秒，节点总超时 120 秒。大表应限制列和页大小，按稳定的主键分批读取。节点失败时优先检查执行记录中的 SQLSTATE 和字符位置。数据库原始错误可能包含输入值，因此只返回精简错误信息。

在测试库运行数据库集成测试时，先在环境中设置 `PGHOST`、`PGPORT`、`PGUSER`、`PGPASSWORD`、`PGDATABASE`，然后运行 `cargo test sqlnode -- --include-ignored`。测试使用临时表，覆盖类型转换、参数绑定、批次回滚、结果上限和取消正在执行的查询。

## MySQL

使用 `n8n-nodes-base.mySql` 和 `executeQuery`，凭据类型为 `mySql`，节点引用 `credentials.mySql.id`。连接参数包括 host、port、database、user、password 及 ssl，端口默认 3306。启用 TLS 可设置 `ssl: true`。不支持 SSH 隧道与跳过证书校验。

在 `options.queryReplacement` 传入数组。支持按出现顺序的 `?` 或带编号的 `$1`、`$2`，不可混用两套占位符。批次需要原子提交时设置 `options.queryBatching` 为 `transaction`，并使用支持事务的表。DDL 等隐式提交语句无法保证批次回滚。真实 MariaDB 用例见 [connectors.py](../tests/connectors.py)。
