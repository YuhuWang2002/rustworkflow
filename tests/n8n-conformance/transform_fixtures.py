#!/usr/bin/env python3
"""把 n8n 仓库里 Transform 节点的官方测试工作流原样导入 RustFlow 跑一遍。

覆盖 Aggregate / Limit / RemoveDuplicates / SplitOut(数组) / SplitOut(对象) 五个
workflow.*.json，只把测试专用的 `n8n-nodes-testing.testData` 换成等价 code 节点。

用法：
    export N8N_API_KEY=...
    export BASE=http://127.0.0.1:20868/api/v1   # 可选
    export N8N_SRC=/path/to/n8n                 # 可选
    python3 tests/n8n-conformance/transform_fixtures.py
"""
import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
# n8n_fixtures.py 在模块级会执行 main()，这里只借它的 helper
src = open(os.path.join(HERE, "n8n_fixtures.py"), encoding="utf-8").read()
src = src.replace("\nmain()\n", "\n")
ns = {}
exec(compile(src, "n8n_fixtures", "exec"), ns)
prepare = ns["prepare"]
run = ns["run"]

N8N_SRC = os.environ.get("N8N_SRC", "/home/wangyuhu/n8n")
T = os.path.join(N8N_SRC, "packages/nodes-base/nodes/Transform")
FIX = [
    ("Aggregate", f"{T}/Aggregate/test/workflow.aggregate.json"),
    ("Limit", f"{T}/Limit/test/workflow.limit.json"),
    ("RemoveDuplicates", f"{T}/RemoveDuplicates/test/workflow.removeDuplicates.json"),
    ("SplitOut", f"{T}/SplitOut/test/workflow.splitOut.json"),
    ("SplitOutObject", f"{T}/SplitOut/test/workflow.splitOutObject.json"),
]

PASS = 0
FAIL = 0
for name, path in FIX:
    rd, err = run(prepare(path))
    if err:
        print(f"FAIL {name}: {err[:300]}")
        FAIL += 1
        continue
    print(f"PASS {name}")
    PASS += 1
    for node, runs in rd.items():
        main = (runs[0].get("data") or {}).get("main") or []
        if not main or not main[0]:
            continue
        print(
            "     ",
            node,
            "条数=",
            len(main[0]),
            "首条=",
            json.dumps(main[0][0]["json"], ensure_ascii=False)[:200],
        )

print(json.dumps({"total": PASS + FAIL, "pass": PASS, "fail": FAIL}, ensure_ascii=False))
raise SystemExit(0 if FAIL == 0 else 1)
