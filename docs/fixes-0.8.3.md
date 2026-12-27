# 0.8.3 · 画布删连线按端口精确定位

评审对象：`ddfa28c`（v0.8.2）。评审包：`rf082_accept/rustflow-0.8.2-review.zip`。
本轮评审确认 0.8.2 的四项修复全部通过，新增一个**编辑器删除连线**的缺陷。这轮只修这一处 UI 问题，不动引擎语义。

## 评审确认的部分（照录，未做改动）

- `verify_pairing.py` 原封不动重跑：0.8.1 `3/10` → 0.8.2 `10/10`。
- 这次补上了上轮缺的实写证据：两套独立 PostgreSQL 测试库各自建一次性表、插 A/B 两行，末端换成 `UPDATE 表 SET mark=$1 WHERE id=$2`，`$1` 取当前记录、`$2` 取追溯出的 Start 记录，再用独立 psql 回查：0.8.1 四次都把 A 写到 B 行，0.8.2 四次都写到 A 行。
- 去掉 `Limit` 后遍历四条输入的 24 种排列，两种拓扑 × 两种执行顺序共 96 次执行、768 条输出全部正确（排除"排序差异被当成配对错误"）。
- 标准回归：105 项 Rust 测试、27 项集群测试、fmt、clippy、Chromium 的 editor/import/ports/two-pins、n8n 样例 20/20 + Merge 25/25 + Transform 5/5 全过；两份 0.8.2 发布包与提交比对的 59 个源码/测试/UI 文件无差异。

顺带一提：上轮我说的"全是 SELECT、没有写库证据"这轮被补上了，我也认这个补法是对的——实写 + 独立回查才是这类配对缺陷的正确证据形态。

## 🟠 画布上删一条连线会连带删掉另一条

**现象**：`Left` 的同一个输出接到 `Merge` 的输入 0 和 1（0.8.2 刚支持），两条线在画布上都在。点其中一条确认移除，画布上两条一起消失，保存、重开后仍然是 0 条。

**根因**：`ui/app.js` 里连线的 DOM 标识只有 `data-edge="${源节点} ${目标节点} ${输出端口}"`，**没有目标输入端口**；删除时 `actions.unlink` 按 `e.node !== target` 过滤，凡是"同源 → 同目标"的边一次全删。服务端在 0.8.2 已经把连线身份改成四元组 `(源, 输出端口, 目标, 输入端口)`，画布这一层没跟上。

**改法**：
- `data-edge` 补上目标输入端口：`"${源节点} ${目标节点} ${输出端口} ${输入端口}"`，同时加 `data-in-port` 便于定位与测试。
- `actions.unlink` 按四元组匹配：`filter(e => !(e.node === target && Number(e.index ?? 0) === inPort))`，只删点中的那一条。
- 悬浮提示（`title`）带端口号 `移除连接 Left → Merge（输入 2）`；`aria-label` 保持 0.8.2 的旧文案不变，避免已有脚本/测试按它定位时失效。

**复验（评审自己的 `tests/unlink.mjs`，Chromium 真跑）**：

```
before 2 persisted [ 0, 1 ]
after removing one edge on canvas 1
after saving [ 0 ]
after reopening 1
```

0.8.2 是 `after removing one edge on canvas 0` / `after saving []`。

**自家回归也补了两个方向**（`tests/ports.mjs`）：
- 删**输入 1** 那条 → 保存后剩 `[0]`，重开 6 条边；
- 再把输入 1 接回去，删**输入 0** 那条 → 保存后剩 `[1]`。
- 两条线从同一起点出发、靠得近的地方 `elementFromPoint` 会命中另一条，所以测试沿路径扫描找"确实命中这条边"的点再点；另外删除后的重绘是异步的，必须等边数落定再保存，否则会存到删除前的状态（这条也踩到了，已写进测试注释）。

## 顺手核实评审的一条建议：Code 显式写 `pairedItem`

评审说"Code 返回倒序数组时仍建议显式写 `pairedItem`"。我们的 Code 节点把沙箱返回的行原样透传，所以这条建议在本引擎里同样有效，实测：

| Code 返回 | `$('Start').item.json.id` |
|---|---|
| `return $input.all().reverse()` | `['A','B']`（倒序后按序号回退，B 追到 A） |
| 倒序 + 每条带 `pairedItem: {item: 原下标}` | `['B','A']`（每条追回自己的原始记录） |

也就是说：要么显式配对，要么别倒序。节点侧没有替用户猜的义务，脚本里写一行 `pairedItem` 就精确了。

## 回归

```
cargo fmt --check                                    # 通过
cargo clippy --all-targets -- -D warnings            # 无告警
cargo test --bins                                    # 101 passed; 0 failed; 4 ignored
cargo test --bins -- --include-ignored（真库）        # 105 passed; 0 failed
probe_p0 / n8n_fixtures / transform_fixtures         # 20/20 · 25/25 · 5/5
tests/editor.mjs                                     # 通过
tests/ports.mjs                                      # 通过（含按端口删 0/1 两条）
reviewer tests/unlink.mjs                            # 通过
```

## 复验命令

```bash
cd ~/rustflow_v4_candidate
RF_LOCAL_INSTANCE=rf082 bash scripts/local.sh up
set -a; . .local/rf082/env; set +a
unset http_proxy https_proxy all_proxy
ln -sfn /tmp/ui/node_modules node_modules
RF_URL=http://127.0.0.1:$HTTP_PORT N8N_API_KEY=$N8N_API_KEY node tests/ports.mjs
RF_URL=http://127.0.0.1:$HTTP_PORT N8N_API_KEY=$N8N_API_KEY node /path/to/unlink.mjs
rm -f node_modules
RF_LOCAL_INSTANCE=rf082 bash scripts/local.sh down
```

UI 是 `include_str!` 打进二进制的，改了 `ui/app.js` 必须 `cargo build --release` 后重启实例才看得到效果。
