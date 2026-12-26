"""Seed and exercise the local development cluster. Called by local.sh."""
import json
import os
import sys
import time
from pathlib import Path
from urllib.request import Request, ProxyHandler, build_opener


def api(path, data=None):
    req = Request(sys.argv[1] + "/api/v1/" + path,
                  data=None if data is None else json.dumps(data).encode(),
                  headers={"X-N8N-API-KEY": os.environ["N8N_API_KEY"],
                           "Content-Type": "application/json"})
    with build_opener(ProxyHandler({})).open(req, timeout=10) as r:
        return json.load(r)


def main():
    template = json.loads(Path("examples/manual.json").read_text())
    name = template["name"]
    cred = next((c for c in api("credentials?limit=250")["data"] if c["name"] == name), None)
    if not cred:
        cred = api("credentials", {"name": name, "type": "postgres", "data": {
            "host": "127.0.0.1", "port": int(os.environ["PGPORT"]), "user": "rfdata",
            "database": "business", "ssl": "disable", "password": os.environ["TARGET_PASS"]}})
    for node in template["nodes"][1:]:
        node["credentials"]["postgres"]["id"] = cred["id"]
    workflows = api("workflows?name=RustFlow%20Demo")["data"]
    if workflows and any(workflows[0][key] != value for key, value in template.items()):
        sys.exit("The demo workflow has been edited. No workflow was run.")
    flow = workflows[0] if workflows else api("workflows", template)
    items = [{"event_id": "A-101", "message": "包裹已揽收"},
             {"event_id": "A-102", "message": "已发货, O'Reilly"}]
    eid = api(f"workflows/{flow['id']}/run", {"items": items})["executionId"]
    for _ in range(100):
        job = api(f"executions/{eid}?includeData=true")
        if job["status"] in ("new", "running"):
            time.sleep(0.15)
            continue
        result = job["data"]["resultData"]
        if job["status"] != "success":
            sys.exit(f"Execution {eid} failed: {result.get('error', {}).get('message')}")
        output = result["runData"]["Write"][0]["data"]["main"][0]
        if [row["json"] for row in output] != items:
            sys.exit("Unexpected SQL output")
        print(f"RustFlow Demo · execution {eid} · {job['workerId']} · verified {len(output)} writes")
        return
    sys.exit(f"Execution {eid} did not finish, check .local/demo/*.log")


if __name__ == "__main__":
    main()
