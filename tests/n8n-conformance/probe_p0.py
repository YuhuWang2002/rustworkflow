# -*- coding: utf-8 -*-
"""按 n8n v1/v2/v3 真实参数形状测 p0 分支的 10 个新节点。

用法：
    export N8N_API_KEY=...
    export BASE=http://127.0.0.1:20868/api/v1   # 可选
    python3 tests/n8n-conformance/probe_p0.py


期望值来自 n8n 源码（/home/wangyuhu/n8n/packages/nodes-base/nodes/...）：
  SplitOut：destination 缺省时输出字段名 = fieldToSplitOut；对象字段取 Object.values；
            options.destinationFieldName（新版位置）/ selectedOtherFields；
            字段缺失时该 item 直接消失（不报错）。
  RemoveDuplicates：operation 默认 removeDuplicateInputItems；compare=allFields|allFieldsExcept|selectedFields；
            fieldsToCompare / fieldsToExclude 是逗号串。
  Merge：mode=append|combine|chooseBranch；combine 下 combinationMode=mergeByFields|mergeByPosition|multiplex；
            mergeByFields.values[].field1/field2；joinMode 五种；outputDataFrom=both|input1|input2。
  Aggregate：include=allFields|specifiedFields|allFieldsExcept + fieldsToInclude/fieldsToExclude。
  StopAndError：errorType=errorMessage|errorObject。
"""
import json
import os
import time
import urllib.error
import urllib.request

BASE = os.environ.get("BASE", "http://127.0.0.1:20868/api/v1")
KEY = os.environ["N8N_API_KEY"]
checks = []


def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method)
    req.add_header("X-N8N-API-KEY", KEY)
    req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=60) as res:
            return json.loads(res.read() or b"{}")
    except urllib.error.HTTPError as e:
        return {"__status": e.code, "error": json.loads(e.read() or b"{}")}


def N(name, typ, params, pos, version=None):
    n = {"name": name, "type": typ, "position": pos, "parameters": params}
    if version is not None:
        n["typeVersion"] = version
    return n


START = N("Start", "n8n-nodes-base.manualTrigger", {}, [0, 200])


def run(nodes, conns, inp):
    wf = {"name": "p0-" + str(time.time_ns()), "nodes": nodes, "connections": conns}
    created = call("POST", "/workflows", wf)
    if "id" not in created:
        return {"__create": created}
    started = call("POST", "/workflows/%s/run" % created["id"], {"input": inp})
    eid = started.get("id") or started.get("executionId")
    if not eid:
        return {"__run": started}
    for _ in range(120):
        ex = call("GET", "/executions/%s?includeData=true" % eid)
        if ex.get("status") in ("success", "error", "crashed", "failed"):
            return ex
        time.sleep(0.2)
    return {"__timeout": eid}


def port(ex, node, port=0):
    """返回某节点某输出端口的 items（json 列表），失败时返回 {'__error': ...}"""
    if "__create" in ex or "__run" in ex or "__timeout" in ex:
        return {"__error": ex}
    res = ex.get("data", {}).get("resultData", {})
    runs = res.get("runData", {}).get(node)
    if not runs:
        return {"__error": res.get("error") or ("node %s not run" % node)}
    r = runs[0]
    if r.get("error"):
        return {"__error": r["error"].get("message")}
    main = r["data"]["main"]
    if port >= len(main):
        return []
    return [row["json"] for row in main[port]]


def check(label, got, want):
    ok = got == want
    checks.append((label, ok, got, want))


def check_err(label, got, must_contain):
    msg = got.get("__error") if isinstance(got, dict) else None
    text = json.dumps(msg, ensure_ascii=False) if msg is not None else json.dumps(got, ensure_ascii=False)
    checks.append((label, must_contain in text, got, "错误信息含 %r" % must_contain))


ONE = [{"a": 1}]

# 1. splitOut：destination 缺省 → 字段名就是 fieldToSplitOut
ex = run(
    [START, N("Split", "n8n-nodes-base.splitOut", {"fieldToSplitOut": "data", "include": "noOtherFields"}, [300, 200])],
    {"Start": {"main": [[{"node": "Split", "type": "main", "index": 0}]]}},
    [{"data": [1, 2]}],
)
check("splitOut 缺省 destination 用源字段名", port(ex, "Split"), [{"data": 1}, {"data": 2}])

# 2. splitOut：新版 options.destinationFieldName + allOtherFields
ex = run(
    [START, N("Split", "n8n-nodes-base.splitOut", {
        "fieldToSplitOut": "data", "include": "allOtherFields",
        "options": {"destinationFieldName": "extracted"}}, [300, 200])],
    {"Start": {"main": [[{"node": "Split", "type": "main", "index": 0}]]}},
    [{"keep": "x", "data": [1, 2]}],
)
check("splitOut options.destinationFieldName + allOtherFields", port(ex, "Split"),
      [{"keep": "x", "extracted": 1}, {"keep": "x", "extracted": 2}])

# 3. splitOut：对象字段取 values（无 destination 时对象元素并进 item）
ex = run(
    [START, N("Split", "n8n-nodes-base.splitOut", {"fieldToSplitOut": "data3"}, [300, 200])],
    {"Start": {"main": [[{"node": "Split", "type": "main", "index": 0}]]}},
    [{"data3": {"entry1": {"id": 1}, "entry2": {"id": 2}}}],
)
check("splitOut 对象字段 → Object.values 且元素并进 item", port(ex, "Split"), [{"id": 1}, {"id": 2}])

# 4. splitOut：selectedOtherFields
ex = run(
    [START, N("Split", "n8n-nodes-base.splitOut", {
        "fieldToSplitOut": "data", "include": "selectedOtherFields",
        "fieldsToInclude": ["tag"]}, [300, 200])],
    {"Start": {"main": [[{"node": "Split", "type": "main", "index": 0}]]}},
    [{"tag": "t", "junk": "j", "data": [1]}],
)
check("splitOut selectedOtherFields", port(ex, "Split"), [{"tag": "t", "data": 1}])

# 5. splitOut：字段缺失 → n8n 不报错，该 item 直接没有输出
ex = run(
    [START, N("Split", "n8n-nodes-base.splitOut", {"fieldToSplitOut": "missing"}, [300, 200])],
    {"Start": {"main": [[{"node": "Split", "type": "main", "index": 0}]]}},
    [{"a": 1}],
)
check("splitOut 字段缺失 → 0 条输出（不报错）", port(ex, "Split"), [])

# 6. removeDuplicates v1：selectedFields + fieldsToCompare 逗号串
ex = run(
    [START, N("Dedupe", "n8n-nodes-base.removeDuplicates", {
        "compare": "selectedFields", "fieldsToCompare": "id", "options": {}}, [300, 200], 1)],
    {"Start": {"main": [[{"node": "Dedupe", "type": "main", "index": 0}]]}},
    [{"id": 1, "v": "a"}, {"id": 1, "v": "b"}, {"id": 2, "v": "c"}],
)
check("removeDuplicates v1 选字段去重", port(ex, "Dedupe"), [{"id": 1, "v": "a"}, {"id": 2, "v": "c"}])

# 7. removeDuplicates v2：默认 operation
ex = run(
    [START, N("Dedupe", "n8n-nodes-base.removeDuplicates", {
        "operation": "removeDuplicateInputItems", "compare": "allFields", "options": {}}, [300, 200], 2)],
    {"Start": {"main": [[{"node": "Dedupe", "type": "main", "index": 0}]]}},
    [{"id": 1}, {"id": 1}, {"id": 2}],
)
check("removeDuplicates v2 默认 operation", port(ex, "Dedupe"), [{"id": 1}, {"id": 2}])

# 8. removeDuplicates：allFieldsExcept + fieldsToExclude
ex = run(
    [START, N("Dedupe", "n8n-nodes-base.removeDuplicates", {
        "compare": "allFieldsExcept", "fieldsToExclude": "v", "options": {}}, [300, 200], 1)],
    {"Start": {"main": [[{"node": "Dedupe", "type": "main", "index": 0}]]}},
    [{"id": 1, "v": "a"}, {"id": 1, "v": "b"}],
)
check("removeDuplicates allFieldsExcept", port(ex, "Dedupe"), [{"id": 1, "v": "a"}])

# 9. merge combine / mergeByPosition
ex = run(
    [START,
     N("A", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "i", "type": "number", "value": 1}]}}, [300, 100]),
     N("B", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "j", "type": "number", "value": 2}]}}, [300, 300]),
     N("M", "n8n-nodes-base.merge", {"mode": "combine", "combinationMode": "mergeByPosition", "options": {}}, [520, 200])],
    {"Start": {"main": [[{"node": "A", "type": "main", "index": 0}, {"node": "B", "type": "main", "index": 0}]]},
     "A": {"main": [[{"node": "M", "type": "main", "index": 0}]]},
     "B": {"main": [[{"node": "M", "type": "main", "index": 1}]]}},
    [{"seed": 1}],
)
check("merge combine/mergeByPosition", port(ex, "M"), [{"i": 1, "j": 2}])

# 10. merge combine / mergeByFields keepMatches both，input2 有两条匹配
ex = run(
    [START,
     N("A", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "id", "type": "number", "value": 1},
         {"id": "2", "name": "a", "type": "string", "value": "x"}]}}, [300, 100]),
     N("B", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "id", "type": "number", "value": 1},
         {"id": "2", "name": "b", "type": "string", "value": "y"}]}}, [300, 300]),
     N("M", "n8n-nodes-base.merge", {"mode": "combine", "combinationMode": "mergeByFields",
                                     "mergeByFields": {"values": [{"field1": "id", "field2": "id"}]},
                                     "joinMode": "keepMatches", "outputDataFrom": "both", "options": {}}, [520, 200])],
    {"Start": {"main": [[{"node": "A", "type": "main", "index": 0}, {"node": "B", "type": "main", "index": 0}]]},
     "A": {"main": [[{"node": "M", "type": "main", "index": 0}]]},
     "B": {"main": [[{"node": "M", "type": "main", "index": 1}]]}},
    [{"seed": 1}],
)
check("merge combine/mergeByFields keepMatches（新版参数）", port(ex, "M"), [{"id": 1, "a": "x", "b": "y"}])

# 11. merge keepNonMatches
ex = run(
    [START,
     N("A", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "id", "type": "number", "value": 1}]}}, [300, 100]),
     N("B", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "id", "type": "number", "value": 9}]}}, [300, 300]),
     N("M", "n8n-nodes-base.merge", {"mode": "combine", "combinationMode": "mergeByFields",
                                     "mergeByFields": {"values": [{"field1": "id", "field2": "id"}]},
                                     "joinMode": "keepNonMatches", "options": {}}, [520, 200])],
    {"Start": {"main": [[{"node": "A", "type": "main", "index": 0}, {"node": "B", "type": "main", "index": 0}]]},
     "A": {"main": [[{"node": "M", "type": "main", "index": 0}]]},
     "B": {"main": [[{"node": "M", "type": "main", "index": 1}]]}},
    [{"seed": 1}],
)
check("merge keepNonMatches（outputDataFrom 默认 both 带 _source）", port(ex, "M"), [{"id": 1, "_source": "input1"}, {"id": 9, "_source": "input2"}])

# 12. merge multiplex
ex = run(
    [START,
     N("A", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "i", "type": "number", "value": 1}]}}, [300, 100]),
     N("B", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "j", "type": "number", "value": 2}]}}, [300, 300]),
     N("M", "n8n-nodes-base.merge", {"mode": "combine", "combinationMode": "multiplex", "options": {}}, [520, 200])],
    {"Start": {"main": [[{"node": "A", "type": "main", "index": 0}, {"node": "B", "type": "main", "index": 0}]]},
     "A": {"main": [[{"node": "M", "type": "main", "index": 0}]]},
     "B": {"main": [[{"node": "M", "type": "main", "index": 1}]]}},
    [{"seed": 1}],
)
check("merge multiplex", port(ex, "M"), [{"i": 1, "j": 2}])

# 13. merge chooseBranch output=input2
ex = run(
    [START,
     N("A", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "i", "type": "number", "value": 1}]}}, [300, 100]),
     N("B", "n8n-nodes-base.set", {"mode": "manual", "assignments": {"assignments": [
         {"id": "1", "name": "j", "type": "number", "value": 2}]}}, [300, 300]),
     N("M", "n8n-nodes-base.merge", {"mode": "chooseBranch", "chooseBranchMode": "waitForBoth",
                                     "output": "input2", "options": {}}, [520, 200])],
    {"Start": {"main": [[{"node": "A", "type": "main", "index": 0}, {"node": "B", "type": "main", "index": 0}]]},
     "A": {"main": [[{"node": "M", "type": "main", "index": 0}]]},
     "B": {"main": [[{"node": "M", "type": "main", "index": 1}]]}},
    [{"seed": 1}],
)
check("merge chooseBranch output=input2", port(ex, "M"), [{"j": 2}])

# 14. aggregate include=specifiedFields
ex = run(
    [START, N("Agg", "n8n-nodes-base.aggregate", {
        "aggregate": "aggregateAllItemData", "destinationFieldName": "data",
        "include": "specifiedFields", "fieldsToInclude": "a", "options": {}}, [300, 200])],
    {"Start": {"main": [[{"node": "Agg", "type": "main", "index": 0}]]}},
    [{"a": 1, "b": 2}, {"a": 3, "b": 4}],
)
check("aggregate include=specifiedFields", port(ex, "Agg"), [{"data": [{"a": 1}, {"a": 3}]}])

# 15. stopAndError errorType=errorObject → 必须显式拒绝，不能悄悄用默认文案
ex = run(
    [START, N("Stop", "n8n-nodes-base.stopAndError", {
        "errorType": "errorObject", "errorObject": '{"code":500}', "errorMessage": "boom"}, [300, 200])],
    {"Start": {"main": [[{"node": "Stop", "type": "main", "index": 0}]]}},
    ONE,
)
got = port(ex, "Stop")
check_err("stopAndError errorObject 显式拒绝", got, "errorObject")

# 16. wait amount 用表达式 → 必须按表达式求值（不能悄悄当 1）
ex = run(
    [START, N("W", "n8n-nodes-base.wait", {"resume": "timeInterval", "amount": "={{ $json.secs }}",
                                          "unit": "seconds", "options": {}}, [300, 200])],
    {"Start": {"main": [[{"node": "W", "type": "main", "index": 0}]]}},
    [{"secs": 0.1}],
)
got = port(ex, "W")
checks.append(("wait amount 支持表达式", not isinstance(got, dict) or "__error" not in got, got,
               "执行成功（0.1 秒）"))

# 17. switch：3 条规则 + fallback
rules = {"values": [
    {"conditions": {"options": {"caseSensitive": True, "typeValidation": "strict", "version": 2},
                    "conditions": [{"id": "1", "leftValue": "={{ $json.v }}", "rightValue": 1,
                                    "operator": {"type": "number", "operation": "equals"}}],
                    "combinator": "and"}, "renameOutput": True, "outputKey": "one"},
    {"conditions": {"options": {"caseSensitive": True, "typeValidation": "strict", "version": 2},
                    "conditions": [{"id": "2", "leftValue": "={{ $json.v }}", "rightValue": 2,
                                    "operator": {"type": "number", "operation": "equals"}}],
                    "combinator": "and"}, "renameOutput": True, "outputKey": "two"},
]}
nodes = [START, N("Sw", "n8n-nodes-base.switch", {"mode": "rules", "rules": rules,
                                                "options": {"fallbackOutput": "extra"}}, [300, 200]),
         N("P0", "n8n-nodes-base.noOp", {}, [520, 0]),
         N("P1", "n8n-nodes-base.noOp", {}, [520, 120]),
         N("P2", "n8n-nodes-base.noOp", {}, [520, 240])]
conns = {"Start": {"main": [[{"node": "Sw", "type": "main", "index": 0}]]},
         "Sw": {"main": [[{"node": "P0", "type": "main", "index": 0}],
                         [{"node": "P1", "type": "main", "index": 0}],
                         [{"node": "P2", "type": "main", "index": 0}]]}}
ex = run(nodes, conns, [{"v": 3}, {"v": 1}])
check("switch 规则0 收到 v=1", port(ex, "P0"), [{"v": 1}])
check("switch fallback 收到 v=3", port(ex, "P2"), [{"v": 3}])

# 18. limit / sort / filter 基本行为（新分支回归）
ex = run(
    [START, N("S", "n8n-nodes-base.sort", {"type": "simple", "sortFieldsUi": {"sortField": [
        {"fieldName": "v", "order": "descending"}]}, "options": {}}, [300, 200])],
    {"Start": {"main": [[{"node": "S", "type": "main", "index": 0}]]}},
    [{"v": 1}, {"v": 3}, {"v": 2}],
)
check("sort 降序", port(ex, "S"), [{"v": 3}, {"v": 2}, {"v": 1}])

ex = run(
    [START, N("L", "n8n-nodes-base.limit", {"maxItems": 2, "keep": "lastItems", "options": {}}, [300, 200])],
    {"Start": {"main": [[{"node": "L", "type": "main", "index": 0}]]}},
    [{"v": 1}, {"v": 2}, {"v": 3}],
)
check("limit 取后 2 条", port(ex, "L"), [{"v": 2}, {"v": 3}])

fails = [c for c in checks if not c[1]]
for label, ok, got, want in checks:
    print(("PASS " if ok else "FAIL ") + label)
    if not ok:
        print("     实际: " + json.dumps(got, ensure_ascii=False)[:300])
        print("     期望: " + json.dumps(want, ensure_ascii=False)[:300])
print(json.dumps({"total": len(checks), "pass": len(checks) - len(fails), "fail": len(fails)}))
raise SystemExit(0 if not fails else 1)
