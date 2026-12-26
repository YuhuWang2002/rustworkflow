"""Local release smoke test. Set RF_URL and N8N_API_KEY for a disposable instance."""
import datetime
import json
import os
import statistics
import time
import urllib.request
import uuid

ROOT = os.environ["RF_URL"].rstrip("/") + "/api/v1/"
KEY = os.environ["N8N_API_KEY"]
CLIENT = urllib.request.build_opener(urllib.request.ProxyHandler({}), urllib.request.HTTPRedirectHandler())


def request(path, data=None, method=None):
    headers = {"X-N8N-API-KEY": KEY, "Content-Type": "application/json"}
    req = urllib.request.Request(ROOT+path, data=None if data is None else json.dumps(data).encode(),
                                 headers=headers, method=method)
    with CLIENT.open(req, timeout=10) as response:
        return json.loads(response.read() or b"{}")


def sample(flow, jobs):
    eid = request(f"workflows/{flow}/run", {"items": [{}]})["executionId"]
    jobs.append(eid)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        job = request(f"executions/{eid}?includeData=true")
        if job["status"] == "success":
            def stamp(field):
                return datetime.datetime.fromisoformat(job[field].replace("Z", "+00:00"))
            return (stamp("startedAt")-stamp("createdAt")).total_seconds()*1000
        if job["status"] not in ("new", "running"):
            raise RuntimeError(f"execution {eid} ended in {job['status']}")
        time.sleep(.005)
    raise TimeoutError(f"execution {eid}")


if __name__ == "__main__":
    definition = {
        "name": "Queue sample " + uuid.uuid4().hex,
        "nodes": [
            {"name": "Start", "type": "n8n-nodes-base.manualTrigger", "parameters": {}, "position": [0, 0]},
            {"name": "Set", "type": "n8n-nodes-base.set", "position": [250, 0],
             "parameters": {"assignments": {"assignments": [{"name": "x", "type": "number", "value": 1}]}}}
        ],
        "connections": {"Start": {"main": [[{"node": "Set", "type": "main", "index": 0}]]}},
        "settings": {}
    }
    flow_id = request("workflows", definition)["id"]
    execution_ids = []
    times = []
    try:
        for i in range(65):
            elapsed = sample(flow_id, execution_ids)
            if i >= 5:
                times.append(elapsed)
            time.sleep((i*11 % 25)/1000)
        print(f"n=60 p50={statistics.median(times):.2f} ms p95={sorted(times)[56]:.2f} ms")
    finally:
        for execution_id in execution_ids:
            request(f"executions/{execution_id}", method="DELETE")
        request(f"workflows/{flow_id}", method="DELETE")
