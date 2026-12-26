"""Create and verify the v3 example only in the explicitly chosen demo instance."""
import json
import sys
import time
from pathlib import Path
from urllib.parse import quote
from demo import api

doc = json.loads(Path("examples/branch-code.json").read_text())
existing = api("workflows?name=" + quote(doc["name"]))["data"]
if existing and any(existing[0][k] != v for k,v in doc.items()):
    sys.exit("Demo was modified. No execution submitted.")
flow = existing[0] if existing else api("workflows", doc)
items = [{"order":"A-101","amount":125},{"order":"B-202","amount":60}]
eid = api(f"workflows/{flow['id']}/run", {"items":items})["executionId"]
for _ in range(100):
    job = api(f"executions/{eid}?includeData=true")
    if job["status"] in ("new","running"):
        time.sleep(.15)
        continue
    data = job["data"]["resultData"]
    if job["status"] != "success":
        sys.exit(data.get("error",{}).get("message","workflow failed"))
    def output(name):
        return data["runData"][name][0]["data"]["main"][0][0]["json"]
    assert output("优先处理")=={"order":"A-101","value":125,"tier":"priority"}
    assert output("普通订单")=={"order":"B-202","value":60}
    print(f"Execution {eid} · JavaScript → Set → IF → Python / NoOp verified")
    break
else:
    sys.exit("Execution timed out")
