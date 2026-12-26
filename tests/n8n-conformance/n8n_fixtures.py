#!/usr/bin/env python3
"""把 n8n 仓库里真实的 Merge 节点工作流 JSON 原样灌进 RustFlow 跑。

只做一处替换：把测试专用的 `n8n-nodes-testing.testData` 换成等价的 code 节点
（n8n 运行时也没有这个节点类型）。其余节点、连接、参数一个字节都不改。

用法：
    export N8N_API_KEY=...
    export BASE=http://127.0.0.1:20868/api/v1   # 可选
    export N8N_SRC=/path/to/n8n                 # 可选，指向 n8n 源码根目录
    python3 tests/n8n-conformance/n8n_fixtures.py
"""
import json
import glob
import os
import time
import urllib.error
import urllib.request

BASE = os.environ.get("BASE", "http://127.0.0.1:20868/api/v1")
KEY = os.environ["N8N_API_KEY"]
N8N_SRC = os.environ.get("N8N_SRC", "/home/wangyuhu/n8n")
FIX = os.path.join(N8N_SRC, "packages/nodes-base/nodes/Merge/test/node")

PASS = 0
FAIL = 0


def http(method, path, body=None):
    req = urllib.request.Request(BASE + path, method=method)
    req.add_header("X-N8N-API-KEY", KEY)
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, data, timeout=60) as r:
            return r.status, json.loads(r.read() or b"{}")
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"{}")


def prepare(path, drop=()):
    wf = json.load(open(path))
    nodes = []
    for n in wf["nodes"]:
        if n["name"] in drop:
            continue
        if n["type"] == "n8n-nodes-testing.testData":
            data = n["parameters"]["data"]
            items = data if isinstance(data, list) else [data]
            js = "return " + json.dumps([{"json": d} for d in items], ensure_ascii=False) + ";"
            n = {**n, "type": "n8n-nodes-base.code", "parameters": {"jsCode": js}}
        nodes.append(n)
    conns = {}
    for src, ports in wf["connections"].items():
        if src in drop:
            continue
        main = [[c for c in port if c["node"] not in drop] for port in ports["main"]]
        if any(main):
            conns[src] = {"main": main}
    return {"name": "n8n-fixture-" + os.path.basename(path), "nodes": nodes, "connections": conns}


def run(wf):
    status, body = http("POST", "/workflows", wf)
    if status not in (200, 201):
        return None, f"create {status}: {json.dumps(body, ensure_ascii=False)[:300]}"
    wid = body.get("id")
    status, body = http("POST", f"/workflows/{wid}/run", {"input": {}})
    if status not in (200, 201, 202):
        return None, f"run {status}: {json.dumps(body, ensure_ascii=False)[:300]}"
    eid = body.get("executionId")
    # 队列模式下执行是异步的，轮询到终态
    deadline = time.time() + 60
    ex = {}
    while time.time() < deadline:
        status, ex = http("GET", f"/executions/{eid}?includeData=true")
        if status != 200:
            return None, f"execution {status}"
        if ex.get("status") in ("success", "error", "crashed", "canceled"):
            break
        time.sleep(0.2)
    if ex.get("status") != "success":
        return None, f"status={ex.get('status')} err={json.dumps(ex.get('data') or ex, ensure_ascii=False)[:300]}"
    return (ex.get("data") or {}).get("resultData", {}).get("runData", {}), None


def out(run_data, node):
    runs = run_data.get(node) or []
    if not runs:
        return []
    return runs[0]["data"]["main"][0]


def check(name, got, want):
    global PASS, FAIL
    if got == want:
        PASS += 1
        print(f"PASS {name}")
    else:
        FAIL += 1
        print(f"FAIL {name}\n     实际: {json.dumps(got, ensure_ascii=False)[:400]}\n     期望: {json.dumps(want, ensure_ascii=False)[:400]}")


def main():
    # 1. append
    rd, err = run(prepare(f"{FIX}/workflow.append.json"))
    if err:
        check("append 导入执行", err, "ok")
    else:
        rows = out(rd, "Merge")
        check("append 3+3", [r["json"]["id"] for r in rows], [1, 2, 3, 4, 5, 6])

    # 2. chooseBranch
    rd, err = run(prepare(f"{FIX}/workflow.chooseBranch.json"))
    if err:
        check("chooseBranch 导入执行", err, "ok")
    else:
        check("chooseBranch 默认 input1", [r["json"]["id"] for r in out(rd, "Merge")], [1, 2, 3])
        check("chooseBranch output=input2", [r["json"]["id"] for r in out(rd, "Merge1")], [4, 5, 6])
        empty = out(rd, "Merge2")
        check("chooseBranch output=empty 一条空 item", [r["json"] for r in empty], [{}])
        check("空 item 挂上两侧全部 pairedItem", len(empty[0]["pairedItem"]), 6)

    # 3. chooseBranch empty 的下游仍能跑（paired items 不能断）
    rd, err = run(prepare(f"{FIX}/workflow.chooseBranch.empty.paired.items.json"))
    if err:
        check("chooseBranch.empty 导入执行", err, "ok")
    else:
        check("chooseBranch.output=empty 单条空 item", [r["json"] for r in out(rd, "Merge3")], [{}])
        check("空 item 仍流到下游", len(out(rd, "Edit Fields")), 1)

    # 4. combine/mergeByFields 七种 joinMode/输出面（Merge7 是 addSuffix，故意不支持）
    rd, err = run(prepare(f"{FIX}/workflow.combine.mergeByFields.json", drop=("Merge7",)))
    if err:
        check("mergeByFields 导入执行", err, "ok")
    else:
        check(
            "keepMatches 深合并 preferInput2",
            [r["json"] for r in out(rd, "Merge")],
            [
                {"id": 1, "data": "c", "input": 2, "text": "foo", "tag": "second"},
                {"id": 2, "data": "d", "input": 2, "text": "foo", "tag": "second"},
            ],
        )
        check(
            "keepNonMatches 只有右侧漏项",
            [r["json"] for r in out(rd, "Merge1")],
            [{"id": 3, "data": "e", "input": 2, "tag": "second", "_source": "input2"}],
        )
        check("keepEverything 2+1", len(out(rd, "Merge2")), 3)
        check("enrichInput1 = 匹配项", len(out(rd, "Merge3")), 2)
        check("enrichInput2 = 匹配项 + 右侧漏项", len(out(rd, "Merge4")), 3)
        check("enrichInput2 冲突默认偏向输入 1", out(rd, "Merge4")[0]["json"]["data"], "a")
        check("outputDataFrom=input1", [r["json"]["data"] for r in out(rd, "Merge5")], ["a", "b"])
        check("outputDataFrom=input2", [r["json"]["data"] for r in out(rd, "Merge6")], ["c", "d"])

    # 5. mergeByPosition（Merge 是 addSuffix，故意不支持）
    rd, err = run(prepare(f"{FIX}/workflow.combine.mergeByPosition.json", drop=("Merge",)))
    if err:
        check("mergeByPosition 导入执行", err, "ok")
    else:
        check("mergeByPosition preferInput1", [r["json"] for r in out(rd, "Merge1")], [
            {"id": 1, "data": "a", "input": 1},
            {"id": 2, "data": "b", "input": 1},
        ])
        check("mergeByPosition includeUnpaired 取 max", len(out(rd, "Merge2")), 3)
        check("mergeByPosition 第 3 条是右侧多出来的", out(rd, "Merge2")[2]["json"], {"id": 3, "data": "e", "input": 2})

    # 6. multiplex（Merge 是 addSuffix）
    rd, err = run(prepare(f"{FIX}/workflow.combine.multiplex.json", drop=("Merge",)))
    if err:
        check("multiplex 导入执行", err, "ok")
    else:
        # n8n 在 preferInput1 时先换位再双循环，顺序是 [a,b,a,b]
        check("multiplex 2x2 preferInput1", [r["json"] for r in out(rd, "Merge1")], [
            {"id": 1, "data": "a", "input": 1},
            {"id": 2, "data": "b", "input": 1},
            {"id": 1, "data": "a", "input": 1},
            {"id": 2, "data": "b", "input": 1},
        ])
        check("multiplex preferInput2", out(rd, "Merge2")[0]["json"], {"id": 1, "data": "c", "input": 2})

    # 7. keep_non_matches：右侧整条为空数组
    rd, err = run(prepare(f"{FIX}/workflow.keep_non_matches.json"))
    if err:
        check("keep_non_matches 导入执行", err, "ok")
    else:
        # 一侧整条为空时走 n8n 的早退分支：原样吐出有数据那侧，不加 _source（_source 只在两侧都有数据时出现）
        check("空输入 + keepNonMatches(both) 左侧全留", len(out(rd, "Merge")), 10)
        check("早退分支不打 _source", "_source" in out(rd, "Merge")[0]["json"], False)
        check("outputDataFrom=input1 不过滤", len(out(rd, "Merge2")), 10)
        # 该节点带 alwaysOutputData=true，所以 0 条时 n8n 也会给一条空 item
        check("outputDataFrom=input2 为空 → alwaysOutputData 补一条空 item", [r["json"] for r in out(rd, "Merge4")], [{}])

    # 8. addSuffix 必须显式拒绝，不能静默当 preferInput2
    status, body = http("POST", "/workflows", prepare(f"{FIX}/workflow.combine.multiplex.json"))
    detail = json.dumps(body, ensure_ascii=False)
    check("addSuffix 准入期拒绝", (status, "addSuffix" in detail), (400, True))

    print(json.dumps({"total": PASS + FAIL, "pass": PASS, "fail": FAIL}, ensure_ascii=False))
    raise SystemExit(0 if FAIL == 0 else 1)


main()
