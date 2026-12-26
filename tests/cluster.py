"""Black-box cluster test. Run only with a dedicated test database and no other workers.

Build rustflow and export DATABASE_URL, N8N_API_KEY, N8N_ENCRYPTION_KEY, TARGET_PASS
and PGPORT before running python3 tests/cluster.py. The default target is
rfdata@127.0.0.1:5432/business. Only Python 3's standard library is required.
"""
import json
import os
import secrets
import socket
import subprocess
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPConnection
from pathlib import Path

BIN = os.environ.get("RUSTFLOW_BIN", Path(__file__).resolve().parents[1] / "target/debug/rustflow")
PREFIX = "rf_test_" + secrets.token_hex(5)
KEY = os.environ["N8N_API_KEY"]
HOOK_KEY = secrets.token_hex(16)
PORTS = []
TOKEN = secrets.token_hex(32)
REDIS_PASSWORD = secrets.token_hex(24)


def unused_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]



def request(path, data=None, *, method=None, master=0, headers=None, expect=200):
    http = HTTPConnection("127.0.0.1", PORTS[master], timeout=15)
    public = path.startswith("/webhook/")
    auth = {"X-Rustflow-Webhook-Key": HOOK_KEY} if public else {"X-N8N-API-KEY": KEY}
    auth.update(headers or {})
    auth["Content-Type"] = "application/json"
    method = method or ("POST" if data is not None else "GET")
    try:
        http.request(method, path if public else "/api/v1" + path,
                     None if data is None else json.dumps(data), auth)
        response = http.getresponse()
        body = response.read()
        if expect and response.status != expect:
            raise AssertionError(f"{method} {path}: HTTP {response.status}, expected {expect}. {body[:240]!r}")
        return json.loads(body) if body else None
    finally:
        http.close()


def wait_for(check, timeout=12):
    stop = time.monotonic() + timeout
    while time.monotonic() < stop:
        try:
            value = check()
        except ConnectionRefusedError:
            value = None
        if value:
            return value
        time.sleep(0.08)
    raise AssertionError(f"Timed out waiting for {check.__name__} after {timeout}s")


def start(*args):
    env = dict(os.environ, RUSTFLOW_WEBHOOK_KEY=HOOK_KEY, RUST_LOG="rustflow=warn",
               QUEUE_BULL_REDIS_HOST="127.0.0.1", QUEUE_BULL_REDIS_PORT=str(Cluster.redis_port),
               QUEUE_BULL_REDIS_DB="0", QUEUE_BULL_REDIS_PASSWORD=REDIS_PASSWORD,
               QUEUE_BULL_PREFIX=PREFIX, N8N_RUNNERS_AUTH_TOKEN=TOKEN)
    env.pop("REDIS_URL", None)
    env.pop("QUEUE_BULL_REDIS_USERNAME", None)
    if args[0] == "task-runner":
        env = {"PATH": os.environ["PATH"], "RUST_LOG": "rustflow=warn",
               "N8N_RUNNERS_AUTH_TOKEN": TOKEN}
    proc = subprocess.Popen([BIN, *args], env=env)

    def stop():
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

    Cluster.addClassCleanup(stop)
    return proc


def timestamp(value):
    """Masters report ISO-8601 with an offset; Python 3.11 needs no tz hack."""
    from datetime import datetime
    if value is None:
        return None
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def workflow(name, *queries, trigger="manualTrigger", config=None):
    nodes = [{"name": "Start", "type": f"n8n-nodes-base.{trigger}", "typeVersion": 1,
              "parameters": config or {}, "position": [0, 0]}]
    edges = {}
    for i, query in enumerate(queries, 1):
        sql, params = query if isinstance(query, tuple) else (query, "")
        label = f"SQL{i}"
        edges[nodes[-1]["name"]] = {"main": [[{"node": label, "type": "main", "index": 0}]]}
        nodes.append({"name": label, "type": "n8n-nodes-base.postgres", "typeVersion": 2.6,
                      "parameters": {"operation": "executeQuery", "query": sql, "options": {
                          "queryBatching": "transaction", "queryReplacement": params}},
                      "credentials": {"postgres": {"id": Cluster.credential}},
                      "position": [i * 250, 0]})
    return {"name": f"{PREFIX}_{name}", "nodes": nodes, "connections": edges, "settings": {}}


def append_node(doc, kind, parameters, name="Transform"):
    prev = doc["nodes"][-1]["name"]
    doc["nodes"].append({"name": name, "type": "n8n-nodes-base." + kind,
                         "parameters": parameters, "position": [250 * len(doc["nodes"]), 0]})
    doc["connections"][prev] = {"main": [[{"node": name, "index": 0, "type": "main"}]]}
    return doc


def submit(flow, **kwargs):
    return request(f"/workflows/{flow}/run", **kwargs)["executionId"]


def execution(eid):
    return request(f"/executions/{eid}?includeData=true", master=1)


def await_job(eid, status="success"):
    def finished():
        state = execution(eid)
        if state["status"] == status:
            return state
        if state["status"] not in ("new", "running"):
            raise AssertionError(f"Execution {eid} expected {status}, got {state['status']}. "
                                 f"{state.get('data', {}).get('resultData', {}).get('error')}")
    return wait_for(finished, timeout=18)


def result(job, node="SQL1"):
    return job["data"]["resultData"]["runData"][node][0]["data"]["main"][0][0]["json"]


class Cluster(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workers, cls.runners, cls.brokers = {}, {}, {}
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.redis_port = unused_port()
        cls.start_redis()
        for i in range(2):
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                PORTS.append(s.getsockname()[1])
            master = start("master", "--bind", f"127.0.0.1:{PORTS[i]}")
            wait_for(lambda: master.poll() is None and request("/cluster", master=i))
            wid = f"{PREFIX}_{i}"
            cls.brokers[wid] = unused_port()
            cls.worker(wid)
            cls.runner(wid)
        wait_for(lambda: cls.available() == 2)
        active = {w["id"] for w in request("/cluster")["workers"]}
        if not cls.workers.keys() <= active:
            raise AssertionError("Expected both test workers to be online")
        db = {"host": os.getenv("PGHOST", "127.0.0.1"), "port": int(os.getenv("PGPORT", "5432")),
              "user": os.getenv("TARGET_USER", "rfdata"), "database": os.getenv("TARGET_DB", "business"),
              "password": os.environ["TARGET_PASS"], "ssl": "disable"}
        cred_body = {"name": PREFIX, "type": "postgres", "data": db}
        key = {"Idempotency-Key": PREFIX + "_cred"}
        cred = request("/credentials", cred_body, headers=key)
        if request("/credentials", cred_body, headers=key, master=1) != cred:
            raise AssertionError("Credential POST was not idempotent")
        cls.credential = cred["id"]
        cls.addClassCleanup(request, f"/credentials/{cls.credential}", method="DELETE")
        if "data" in cred or request(f"/credentials/{cls.credential}/test", {})["status"] != "OK":
            raise AssertionError("Target credential validation failed")
        cls.sql(f"CREATE TABLE {PREFIX}(k text PRIMARY KEY, v text)")

    @classmethod
    def tearDownClass(cls):
        # Reconnected runners may have registered later cleanup callbacks.
        # Finish the last SQL task before stopping any of them.
        cls.sql(f"DROP TABLE IF EXISTS {PREFIX}")

    @classmethod
    def available(cls):
        return sum(bool(w["runners"]) for w in request("/cluster")["workers"] if w["id"] in cls.workers)

    @classmethod
    def worker(cls, wid):
        cls.workers[wid] = start("worker", "--id", wid, "--concurrency", "1", "--lease-seconds", "6",
                                 "--broker-port", str(cls.brokers[wid]))

    @classmethod
    def runner(cls, wid):
        cls.runners[wid] = start("task-runner", "--id", wid + "_runner", "--concurrency", "1",
                                "--broker-uri", f"http://127.0.0.1:{cls.brokers[wid]}")

    @classmethod
    def redis_cmd(cls, *args):
        return subprocess.run(["redis-cli", "-p", str(cls.redis_port), "--raw", *args],
                              env=dict(os.environ, REDISCLI_AUTH=REDIS_PASSWORD), timeout=3,
                              capture_output=True, text=True).stdout.strip()

    @classmethod
    def start_redis(cls):
        conf = Path(cls.temp.name) / "redis.conf"
        conf.write_text(f"bind 127.0.0.1\nport {cls.redis_port}\nsave \"\"\nappendonly no\n"
                        f"requirepass {REDIS_PASSWORD}\ndir {cls.temp.name}\n")
        proc = subprocess.Popen(["redis-server", str(conf)], stdout=subprocess.DEVNULL)
        cls.redis = proc

        def stop():
            if cls.redis.poll() is None:
                cls.redis.terminate()
                cls.redis.wait(timeout=5)
        if not getattr(cls, "_redis_cleanup", False):
            cls.addClassCleanup(stop)
            cls._redis_cleanup = True
        time.sleep(0.15)
        wait_for(lambda: proc.poll() is None and cls.redis_cmd("PING") == "PONG")


    @staticmethod
    def delete_flow(flow):
        for job in request(f"/executions?workflowId={flow}")["data"]:
            if job["status"] in ("new", "running"):
                request(f"/executions/{job['id']}/stop", {}, expect=None)
            request(f"/executions/{job['id']}", method="DELETE")
        request(f"/workflows/{flow}", method="DELETE")

    def create(self, doc):
        flow = request("/workflows", doc)["id"]
        self.addCleanup(self.delete_flow, flow)
        return flow

    @classmethod
    def sql(cls, sql):
        flow = request("/workflows", workflow("inspect", sql))["id"]
        try:
            return result(await_job(submit(flow, data={})))
        finally:
            cls.delete_flow(flow)

    def test_workflow_lifecycle_and_route_rollback(self):
        key = {"Idempotency-Key": PREFIX + "_create"}
        doc = workflow("v1", trigger="webhook", config={"path": PREFIX})
        created = request("/workflows", doc, headers=key)
        flow = created["id"]
        self.addCleanup(self.delete_flow, flow)
        self.assertEqual(request("/workflows", doc, master=1, headers=key), created)
        request("/workflows", workflow("v2"), headers=key, expect=422)
        path = f"/workflows/{flow}"
        request(path + "/publish", {})
        self.assertEqual(request(path + "/publication-status")["liveVersionId"], created["versionId"])
        self.assertEqual(request(path + "/" + created["versionId"])["versionId"], created["versionId"])
        other = self.create(doc)
        request(f"/workflows/{other}/activate", {}, expect=409)
        self.assertFalse(request(f"/workflows/{other}")["active"])
        self.assertTrue(request(path)["active"])
        latest = request(path, workflow("v2"), method="PUT")
        self.assertEqual(latest["versionId"], latest["activeVersionId"])
        self.assertEqual(len(request(path + "/history")["data"]), 2)
        version = request(path + "/versions/" + created["versionId"])
        self.assertEqual(version["nodes"], doc["nodes"])
        request(path + "/publish", {"versionId": created["versionId"]})
        await_job(request(f"/webhook/{PREFIX}")["executionId"])
        archived = request(path + "/archive", {})
        self.assertTrue(archived["isArchived"])
        self.assertFalse(archived["active"])
        request(f"/webhook/{PREFIX}", expect=404)
        request(path + "/activate", {}, expect=409)
        self.assertFalse(request(path + "/unarchive", {})["isArchived"])

    def test_cluster_rejects_mismatched_key(self):
        other_key = secrets.token_hex(32)
        result = subprocess.run([BIN, "migrate"], env=dict(os.environ, N8N_ENCRYPTION_KEY=other_key),
                                capture_output=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"does not match the cluster", result.stderr)

    def test_external_runner_and_redis_recovery(self):
        # Stop consumers, not runners. Worker-native SQL is runner-independent.
        flow = self.create(workflow("offline", "SELECT 42 AS value"))
        for proc in self.workers.values():
            proc.terminate()
            proc.wait(timeout=5)
        try:
            wait_for(lambda: self.available() == 0)
            eid = submit(flow, data={"input": {"note": "keep-this-out-of-redis"}})
            stream = request("/cluster")["redis"]["stream"]
            wait_for(lambda: self.redis_cmd("XLEN", stream) != "0")
            payload = self.redis_cmd("XRANGE", stream, "-", "+")
            self.assertIn("executionId\n" + eid + "\n", payload)
            self.assertNotIn("keep-this-out-of-redis", payload)
            self.assertNotIn("SELECT", payload)
            self.assertEqual(execution(eid)["status"], "new")
            self.redis.kill()
            self.redis.wait()
            try:
                other = submit(flow, data={}, master=1)
                self.assertEqual(execution(other)["status"], "new")
                canceled = submit(flow, data={}, master=0)
                time.sleep(0.6)
                t = time.monotonic()
                stopped = request(f"/executions/{canceled}/stop", {}, master=1)
                self.assertEqual(stopped["status"], "canceled")
                self.assertLess(time.monotonic() - t, 2.0)
            finally:
                self.start_redis()
            wait_for(lambda: int(self.redis_cmd("XLEN", stream) or "0") >= 2, timeout=25)
        finally:
            for wid in self.brokers:
                self.worker(wid)
        for job in (eid, other):
            completed = await_job(job)
            self.assertEqual(result(completed), {"value": 42})
            self.assertEqual(completed["attempts"], 1)
        wait_for(lambda: self.redis_cmd("XLEN", stream) == "0")

    def test_broker_auth_and_registered_noop(self):
        port = next(iter(self.brokers.values()))
        conn = HTTPConnection("127.0.0.1", port, timeout=3)
        conn.request("GET", "/runners/_ws", headers={
            "Upgrade": "websocket", "Connection": "Upgrade",
            "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
            "Authorization": "Bearer invalid",
        })
        self.assertEqual(conn.getresponse().status, 401)
        conn.close()
        doc = workflow("pass")
        doc["nodes"].append({"name": "Pass", "type": "n8n-nodes-base.noOp", "parameters": {}})
        doc["connections"] = {"Start": {"main": [[{"node": "Pass", "index": 0, "type": "main"}]]}}
        flow = self.create(doc)
        job = await_job(submit(flow, data={"input": {"ok": True}}))
        self.assertEqual(result(job, "Pass"), {"ok": True})

    def test_credentials_and_auth(self):
        request("/workflows", headers={"X-N8N-API-KEY": "invalid"}, expect=401)
        cred = f"/credentials/{self.credential}"
        updated = request(cred, {"description": "test", "isPartialData": True,
                                "data": {"ssl": "disable"}}, method="PATCH")
        self.assertEqual(request(cred, master=1)["description"], "test")
        self.assertNotIn("data", updated)
        self.assertNotIn("secret", updated)
        self.assertEqual(request(cred + "/test", {}, master=1)["status"], "OK")
        self.assertIn("host", request("/credentials/schema/postgres")["required"])

    def test_concurrent_claims_and_pagination(self):
        flow = self.create(workflow("parallel", ("SELECT $1::int AS i, pg_sleep(0.25)", "={{$json.i}}")))

        def schedule(i):
            return submit(flow, data={"input": {"i": i}}, master=i % 2)

        with ThreadPoolExecutor(max_workers=8) as pool:
            ids = list(pool.map(schedule, range(8)))
        jobs = [await_job(eid) for eid in ids]
        self.assertEqual([result(job)["i"] for job in jobs], list(range(8)))
        self.assertEqual({job["workerId"] for job in jobs}, set(self.workers))
        self.assertEqual([job["attempts"] for job in jobs], [1] * 8)
        path = f"/executions?workflowId={flow}&limit=4"
        one = request(path)
        two = request(path + "&cursor=" + one["nextCursor"], master=1)
        self.assertIsNone(two["nextCursor"])
        self.assertEqual({j["id"] for j in one["data"] + two["data"]}, set(ids))

        header = {"Idempotency-Key": PREFIX}
        a = submit(flow, data={"input": {"i": 9}}, headers=header)
        b = submit(flow, data={"input": {"i": 9}}, headers=header, master=1)
        self.assertEqual(a, b)
        request(f"/workflows/{flow}/run", {"input": {"i": 10}}, headers=header, expect=422)
        await_job(a)

    def test_bulk_cancel(self):
        flow = self.create(workflow("bulk", "SELECT pg_sleep(8)"))
        ids = [submit(flow, data={}) for _ in range(3)]
        args = {"status": ["running", "queued"], "workflowId": flow}
        headers = {"Idempotency-Key": PREFIX + "_bulk"}
        self.assertEqual(request("/executions/stop", args, headers=headers)["stopped"], 3)
        self.assertEqual(request("/executions/stop", args, headers=headers, master=1)["stopped"], 3)
        self.assertEqual([execution(j)["status"] for j in ids], ["canceled"] * 3)

    def test_cancellation_fences_late_result(self):
        flow = self.create(workflow("cancel", "SELECT pg_sleep(1.4)"))
        eid = submit(flow, data={})
        await_job(eid, "running")
        request(f"/executions/{eid}/stop", {})
        time.sleep(1.6)  # Even a late completion must not override the stop.
        self.assertEqual(execution(eid)["status"], "canceled")

    def test_rollback_and_retry_current_draft(self):
        sql = f"INSERT INTO {PREFIX} VALUES ($1, $2)"
        bind = "={{ [$json.k, $json.v] }}"
        flow = self.create(workflow("tx", (sql, bind)))
        text = "王, 'quoted' $1"
        eid = submit(flow, data={"items": [{"k": "tx", "v": text}, {"k": "tx", "v": "other"}]})
        failed = await_job(eid, "error")
        self.assertIn("23505", failed["data"]["resultData"]["error"]["message"])
        self.assertEqual(self.sql(f"SELECT count(*)::int AS n FROM {PREFIX} WHERE k='tx'"), {"n": 0})
        updated = workflow("tx", (sql + " ON CONFLICT DO NOTHING RETURNING v", bind))
        request(f"/workflows/{flow}", updated, method="PUT")
        key = {"Idempotency-Key": PREFIX + "_retry"}
        retry = request(f"/executions/{eid}/retry", {"loadWorkflow": True}, headers=key)
        self.assertEqual(request(f"/executions/{eid}/retry", {"loadWorkflow": True},
                                 headers=key, master=1), retry)
        retried = await_job(retry["id"])
        self.assertEqual(result(retried)["v"], text)
        self.assertEqual(retried["retryOf"], eid)
        self.assertEqual(execution(eid)["retrySuccessId"], retry["id"])

    def test_killed_worker_recovers_committed_write(self):
        insert = f"INSERT INTO {PREFIX} VALUES ('recover', 'once') ON CONFLICT DO NOTHING RETURNING k"
        flow = self.create(workflow("reclaim", insert, "SELECT pg_sleep(12)"))
        eid = submit(flow, data={})
        first = await_job(eid, "running")
        wid = first["workerId"]
        count = f"SELECT count(*)::int AS n FROM {PREFIX} WHERE k='recover'"
        wait_for(lambda: self.sql(count)["n"] == 1, timeout=5)
        self.workers[wid].kill()
        self.workers[wid].wait()
        try:
            recovered = await_job(eid)
            self.assertEqual(recovered["attempts"], 2)
            self.assertNotEqual(recovered["workerId"], wid)
            self.assertEqual(self.sql(count)["n"], 1)
            self.assertNotIn("SQL2", recovered["data"]["resultData"]["runData"])
        finally:
            self.worker(wid)

    def test_runner_disconnect_does_not_replay_in_flight_writes(self):
        wait_for(lambda: self.available() == 2)
        doc = workflow("disconnect", f"INSERT INTO {PREFIX} VALUES ('disconnect','once') RETURNING k")
        flow = self.create(append_node(doc, "code", {"jsCode":"while (true) {}"}))
        eid = submit(flow, data={})
        wid = await_job(eid, "running")["workerId"]
        time.sleep(0.4)
        self.runners[wid].kill()
        self.runners[wid].wait()
        try:
            failed = await_job(eid, "error")
            self.assertEqual(failed["attempts"], 1)
            self.assertEqual(self.sql(f"SELECT count(*)::int AS n FROM {PREFIX} WHERE k='disconnect'"), {"n": 1})
            self.assertIn("disconnected", failed["data"]["resultData"]["error"]["message"])
        finally:
            self.runner(wid)

    def test_catalog_and_native_sql_without_runner(self):
        types = request("/node-types")["data"]
        kinds = {d["type"].split(".")[-1] for d in types}
        self.assertTrue({"manualTrigger","scheduleTrigger","webhook","postgres","mySql","httpRequest","if","code","set","noOp"} <= kinds)
        self.assertEqual(len(kinds), len(types))
        for proc in self.runners.values():
            proc.terminate()
            proc.wait(timeout=5)
        try:
            wait_for(lambda: self.available() == 0)
            self.assertEqual(self.sql("SELECT 42 AS value"), {"value": 42})
            doc = append_node(workflow("missing-runner"), "code", {"jsCode": "return $input.all();"})
            job = await_job(submit(self.create(doc), data={}), "error")
            self.assertIn("runner",job["data"]["resultData"]["error"]["message"])
        finally:
            for wid in self.brokers:
                self.runner(wid)
            wait_for(lambda: self.available() == 2)

    def test_script_modes(self):
        wait_for(lambda: self.available() == 2)
        cases = [
            {"jsCode":"return await Promise.resolve($input.all().map(i=>({json:{n:i.json.n*2}})))"},
            {"jsCode":"return {json:{n:$json.n*2}};", "mode":"runOnceForEachItem"},
            {"language":"pythonNative","pythonCode":"return [{'json':{'n':v['json']['n']*2}} for v in _items]"},
            {"language":"python","pythonCode":"return {'json':{'n':_item['json']['n']*2}}","mode":"runOnceForEachItem"},
            {"code":"#{n: $json.n * 2}", "mode":"runOnceForEachItem"},
        ]
        for params in cases:
            with self.subTest(params=params):
                doc = append_node(workflow("scripts"), "code", params)
                job = await_job(submit(self.create(doc), data={"items":[{"n":2},{"n":4}]}))
                out = job["data"]["resultData"]["runData"]["Transform"][0]["data"]["main"][0]
                self.assertEqual([i["json"]["n"] for i in out], [4,8])
                self.assertEqual(out[1]["pairedItem"]["item"],1)

    def test_script_errors_and_timeout(self):
        wait_for(lambda: self.available() == 2)
        for params in [{"jsCode":"throw new Error('bad input')"},{"jsCode":"return [1]"},
                       {"jsCode":"while(true){}"},{"language":"pythonNative","pythonCode":"return open('/dev/null').read()"}]:
            doc = append_node(workflow("script-error"), "code", params)
            doc["settings"]["executionTimeout"] = 2
            job = await_job(submit(self.create(doc), data={}), "error")
            self.assertIn("message",job["data"]["resultData"]["error"])
        self.assertEqual(self.sql("SELECT 1 AS n"), {"n":1})

    def test_set_and_if(self):
        doc = append_node(workflow("set-if"),"set",{"assignments":{"assignments":[{"name":"v","value":"={{ $json.n }}","type":"number"}]}}, "Set")
        append_node(doc,"if",{"conditions":{"conditions":[{"leftValue":"={{ $json.v }}","operator":{"type":"number","operation":"gt"},"rightValue":2}]}},"If")
        for name in ["Yes","No"]:
            doc["nodes"].append({"name":name,"type":"n8n-nodes-base.noOp","parameters":{}})
        doc["connections"]["If"]={"main":[[{"node":name,"type":"main","index":0}] for name in ["Yes","No"]]}
        job = await_job(submit(self.create(doc),data={"items":[{"n":"1"},{"n":5}]}))
        self.assertEqual(result(job,"Yes"),{"v":5})
        self.assertEqual(result(job,"No"),{"v":1})
        self.assertEqual(job["data"]["resultData"]["runData"]["No"][0]["source"][0]["previousNodeOutput"],1)

    def test_schedule_is_unique_across_masters(self):
        flow = self.create(workflow("clock", trigger="scheduleTrigger", config={
            "rule": {"interval": [{"field": "seconds", "secondsInterval": 1}]}}))
        path = f"/executions?workflowId={flow}"
        request(f"/workflows/{flow}/activate", {})
        wait_for(lambda: len(request(path)["data"]) >= 3)
        request(f"/workflows/{flow}/deactivate", {}, master=1)
        jobs = request(path)["data"]
        times = [result(await_job(j["id"]), "Start")["timestamp"] for j in jobs]
        self.assertEqual(len(times), len(set(times)))

    def test_webhook_published_version_and_draft(self):
        config = {"path": PREFIX, "httpMethod": "POST", "responseMode": "lastNode"}
        sql = ("SELECT $1::text AS value", "={{$json.body.value}}")
        flow = self.create(workflow("hook", sql, trigger="webhook", config=config))
        path = f"/workflows/{flow}"
        hook = f"/webhook/{PREFIX}"
        request(hook, {}, expect=404)
        published = request(path + "/activate", {})
        request(hook, {}, headers={"X-Rustflow-Webhook-Key": "invalid"}, expect=401)
        config["responseMode"] = "onReceived"
        new = workflow("hook", "SELECT 42 AS value", trigger="webhook", config=config)
        draft = request(path + "?publishIfActive=false", new, method="PUT")
        self.assertEqual(draft["activeVersionId"], published["versionId"])
        self.assertNotEqual(draft["versionId"], draft["activeVersionId"])
        payload = {"value": "a,b'c"}
        self.assertEqual(request(hook, payload, master=1), payload)
        request(path + "/activate", {"versionId": draft["versionId"]})
        ack = request(hook, payload)
        self.assertEqual(ack["message"], "Workflow was started")
        self.assertEqual(result(await_job(ack["executionId"])), {"value": 42})
        request(path + "/deactivate", {})
        request(hook, payload, expect=404)


    def test_node_error_policies(self):
        """retryOnFail counts tries; continueErrorOutput converts failure to data."""
        wait_for(lambda: self.available() == 2)
        doc = workflow("retry", "SELECT * FROM " + PREFIX + "_missing_table")
        doc["nodes"][1]["retryOnFail"] = True
        doc["nodes"][1]["maxTries"] = 3
        doc["nodes"][1]["waitBetweenTries"] = 0
        job = await_job(submit(self.create(doc), data={}), "error")
        run = job["data"]["resultData"]["runData"]["SQL1"][0]
        self.assertEqual(run["tries"], 3)
        self.assertEqual(run["executionStatus"], "error")

        doc = workflow("error-branch", "SELECT * FROM " + PREFIX + "_missing_table")
        doc["nodes"][1]["onError"] = "continueErrorOutput"
        doc["nodes"].append({"name": "Handle", "type": "n8n-nodes-base.noOp",
                             "typeVersion": 1, "parameters": {}, "position": [500, 140]})
        doc["connections"]["SQL1"] = {"main": [None, [
            {"node": "Handle", "type": "main", "index": 0}]]}
        job = await_job(submit(self.create(doc), data={}))
        data = job["data"]["resultData"]
        self.assertNotIn("error", data)
        self.assertEqual(data["lastNodeExecuted"], "Handle")
        self.assertEqual(data["runData"]["SQL1"][0]["executionStatus"], "error")
        delivered = result(job, "Handle")["error"]
        self.assertEqual(delivered["name"], "NodeOperationError")
        self.assertTrue(delivered["message"].strip())

    def test_success_with_error_port_and_regular_continuation(self):
        wait_for(lambda: self.available() == 2)
        doc = workflow("continue", "SELECT 1 AS ok")
        doc["nodes"][1]["onError"] = "continueErrorOutput"
        doc["nodes"].append({"name": "Handle", "type": "n8n-nodes-base.noOp",
                             "typeVersion": 1, "parameters": {}, "position": [500, 140]})
        edge = [{"node": "Handle", "type": "main", "index": 0}]
        doc["connections"]["SQL1"] = {"main": [None, edge]}
        job = await_job(submit(self.create(doc), data={"input": {"a": 22}}))
        runs = job["data"]["resultData"]["runData"]
        self.assertNotIn("Handle", runs)
        self.assertEqual(runs["SQL1"][0]["data"]["main"][1], [])
        self.assertEqual(result(job, "SQL1")["ok"], 1)
        doc["nodes"][1]["parameters"]["query"] = "SELECT * FROM " + PREFIX + "_missing_table"
        doc["nodes"][1]["onError"] = "continueRegularOutput"
        doc["connections"]["SQL1"] = {"main": [edge]}
        job = await_job(submit(self.create(doc), data={"input": {"a": 22}}))
        self.assertEqual(result(job, "Handle"), {"a": 22})

    def test_sub_workflow_by_id_runs_the_childs_trigger(self):
        """n8n's `workflowId: {__rl, value}` must resolve to the saved child."""
        wait_for(lambda: self.available() == 2)
        child = {
            "name": PREFIX + "_child",
            "nodes": [
                {"name": "When Called", "type": "n8n-nodes-base.executeWorkflowTrigger",
                 "typeVersion": 1, "position": [0, 0],
                 "parameters": {"inputSource": "workflowInputs", "workflowInputs": {
                     "values": [{"name": "amount", "type": "number"}]}}},
                {"name": "Echo", "type": "n8n-nodes-base.set", "typeVersion": 3,
                 "position": [250, 0],
                 "parameters": {"mode": "manual", "assignments": {"assignments": [
                     {"name": "amount", "type": "number",
                      "value": "={{ $json.amount }}"}]}}}],
            "connections": {"When Called": {"main": [[
                {"node": "Echo", "type": "main", "index": 0}]]}},
            "settings": {},
        }
        child_id = self.create(child)
        parent = {
            "name": PREFIX + "_parent",
            "nodes": [
                {"name": "Start", "type": "n8n-nodes-base.manualTrigger",
                 "typeVersion": 1, "parameters": {}, "position": [0, 0]},
                {"name": "Sub", "type": "n8n-nodes-base.executeWorkflow",
                 "typeVersion": 1.2, "position": [250, 0],
                 "parameters": {"source": "database", "mode": "each",
                                "workflowId": {"__rl": True, "value": child_id,
                                               "mode": "list"},
                                "workflowInputs": {"mappingMode": "defineBelow",
                                                   "value": {"amount": "={{ $json.amount }}"}}}},
                {"name": "After", "type": "n8n-nodes-base.noOp",
                 "typeVersion": 1, "parameters": {}, "position": [500, 0]}],
            "connections": {
                "Start": {"main": [[{"node": "Sub", "type": "main", "index": 0}]]},
                "Sub": {"main": [[{"node": "After", "type": "main", "index": 0}]]}},
            "settings": {},
        }
        job = await_job(submit(self.create(parent),
                               data={"input": [{"amount": 7}, {"amount": 9}]}))
        items = job["data"]["resultData"]["runData"]["Sub"][0]["data"]["main"][0]
        self.assertEqual([item["json"]["amount"] for item in items], [7, 9])
        self.assertEqual([item["pairedItem"]["item"] for item in items], [0, 1])
        self.assertEqual(items[0]["metadata"]["subExecution"]["workflowId"], child_id)
        downstream = job["data"]["resultData"]["runData"]["After"][0]["data"]["main"][0]
        self.assertEqual([item["json"]["amount"] for item in downstream], [7, 9])

    def test_queue_latency_is_pushed_not_polled(self):
        """The worker blocks on Redis; a submitted job must not wait for a poll tick."""
        wait_for(lambda: self.available() == 2)
        doc = append_node(workflow("latency"), "set",
                          {"assignments": [{"name": "ok", "value": True, "type": "boolean"}]})
        flow = self.create(doc)
        samples = []
        for _ in range(6):
            # Measure server-side: createdAt -> startedAt is time spent waiting
            # for a worker. Client polling granularity (80 ms) would swamp it.
            job = await_job(submit(flow, data={}))
            created = timestamp(job["createdAt"])
            started = timestamp(job["startedAt"])
            self.assertIsNotNone(started)
            samples.append(started - created)
        median = sorted(samples)[len(samples) // 2]
        self.assertLess(median, 0.03, f"median queue wait {median * 1000:.0f}ms suggests polling")

    def test_metrics_endpoint(self):
        wait_for(lambda: self.available() == 2)
        await_job(submit(self.create(append_node(
            workflow("metrics"), "set",
            {"assignments": [{"name": "ok", "value": True, "type": "boolean"}]})), data={}))
        http = HTTPConnection("127.0.0.1", PORTS[0], timeout=15)
        try:
            http.request("GET", "/metrics")
            response = http.getresponse()
            self.assertEqual(response.status, 200)
            body = response.read().decode()
        finally:
            http.close()
        for line in ('rf_executions_total{status="success"}',
                     "rf_queue_stream_length", "rf_execution_duration_seconds_count",
                     "rf_node_runs_total{kind=\"n8n-nodes-base.set\"}"):
            self.assertIn(line, body)


    def test_if_filter_explicit_reorder_and_start_expressions(self):
        wait_for(lambda: self.available() == 2)

        doc = workflow("filter-reorder-expressions")
        append_node(doc, "if", {
            "conditions": {
                "options": {
                    "caseSensitive": True,
                    "typeValidation": "strict",
                    "version": 2,
                },
                "conditions": [{
                    "id": "high-amount",
                    "leftValue": "={{ $json.amount }}",
                    "rightValue": 3,
                    "operator": {"type": "number", "operation": "gte"},
                }],
                "combinator": "and",
            },
            "options": {},
        }, "Filter")

        append_node(doc, "code", {
            "mode": "runOnceForAllItems",
            "language": "javaScript",
            "jsCode": (
                "const items = $input.all();"
                "if (items.length !== 2) throw new Error('expected two filtered rows');"
                "return ["
                "{ json: items[1].json, pairedItem: { item: 1 } },"
                "{ json: items[0].json, pairedItem: { item: 0 } }"
                "];"
            ),
        }, "Reorder")

        append_node(doc, "set", {
            "mode": "manual",
            "includeOtherFields": False,
            "options": {},
            "assignments": {"assignments": [
                {
                    "id": "traced-id",
                    "name": "tracedId",
                    "type": "string",
                    "value": "={{ $('Start').item.json.id }}",
                },
                {
                    "id": "first-amount",
                    "name": "firstAmount",
                    "type": "number",
                    "value": "={{ $input.first().json.amount }}",
                },
                {
                    "id": "skipped-id",
                    "name": "skippedId",
                    "type": "string",
                    "value": "={{ $('Start').all()[1].json.id }}",
                },
                {
                    "id": "missing-value",
                    "name": "missing",
                    "type": "string",
                    "value": "={{ $('Start').item.json.absent ?? '默认' }}",
                },
                {
                    "id": "mixed-score",
                    "name": "score",
                    "type": "number",
                    "value": (
                        "={{ ($input.first().json.amount ?? 0) "
                        "+ ($('Start').item.json.extra ?? 0) "
                        "+ ($('Start').all()[1].json.extra ?? 0) * 2 }}"
                    ),
                },
                {
                    "id": "mixed-label",
                    "name": "label",
                    "type": "string",
                    "value": (
                        "=编号-{{ $('Start').item.json.id }}-"
                        "{{ ($input.first().json.amount ?? 0) "
                        "+ ($('Start').all()[1].json.extra ?? 0) * 2 }}"
                    ),
                },
            ]},
        }, "Enrich")

        doc["nodes"].append({
            "name": "Dropped",
            "type": "n8n-nodes-base.noOp",
            "typeVersion": 1,
            "position": [900, 180],
            "parameters": {},
        })
        doc["connections"]["Filter"]["main"].append([
            {"node": "Dropped", "type": "main", "index": 0}
        ])

        job = await_job(submit(self.create(doc), data={"items": [
            {"id": "a", "amount": 5, "extra": 10},
            {"id": "b", "amount": 1, "extra": 20},
            {"id": "c", "amount": 7, "extra": 30},
        ]}))

        run_data = job["data"]["resultData"]["runData"]
        reordered = run_data["Reorder"][0]["data"]["main"][0]

        def paired_index(item):
            paired = item.get("pairedItem")
            if isinstance(paired, int):
                return paired
            if isinstance(paired, dict):
                return paired.get("item")
            if isinstance(paired, list) and paired and isinstance(paired[0], dict):
                return paired[0].get("item")
            return None

        self.assertEqual([item["json"]["id"] for item in reordered], ["c", "a"])
        self.assertEqual([paired_index(item) for item in reordered], [1, 0])

        enriched = run_data["Enrich"][0]["data"]["main"][0]
        self.assertEqual([item["json"] for item in enriched], [
            {
                "tracedId": "c",
                "firstAmount": 7,
                "skippedId": "b",
                "missing": "默认",
                "score": 77,
                "label": "编号-c-47",
            },
            {
                "tracedId": "a",
                "firstAmount": 7,
                "skippedId": "b",
                "missing": "默认",
                "score": 57,
                "label": "编号-a-47",
            },
        ])

    def test_sql_one_input_many_rows_resolves_correct_start_item(self):
        doc = workflow(
            "sql-fanout-upstream",
            (
                "SELECT g AS child, $1::text AS parent "
                "FROM generate_series(1, 3) AS g",
                "={{ $json.parent }}",
            ),
        )
        append_node(doc, "set", {
            "mode": "manual",
            "includeOtherFields": False,
            "options": {},
            "assignments": {"assignments": [
                {
                    "name": "child",
                    "type": "number",
                    "value": "={{ $json.child }}",
                },
                {
                    "name": "parent",
                    "type": "string",
                    "value": "={{ $('Start').item.json.parent }}",
                },
                {
                    "name": "note",
                    "type": "string",
                    "value": "={{ $('Start').item.json.note ?? 'missing' }}",
                },
                {
                    "name": "firstChild",
                    "type": "number",
                    "value": "={{ $input.first().json.child }}",
                },
            ]},
        }, "Enrich")

        job = await_job(submit(self.create(doc), data={"items": [
            {"parent": "P1", "note": "upstream"},
        ]}))

        run_data = job["data"]["resultData"]["runData"]
        sql_rows = run_data["SQL1"][0]["data"]["main"][0]

        def paired_index(item):
            paired = item.get("pairedItem")
            if isinstance(paired, int):
                return paired
            if isinstance(paired, dict):
                return paired.get("item")
            if isinstance(paired, list) and paired and isinstance(paired[0], dict):
                return paired[0].get("item")
            return None

        self.assertEqual([row["json"]["child"] for row in sql_rows], [1, 2, 3])
        self.assertEqual([paired_index(row) for row in sql_rows], [0, 0, 0])

        enriched = run_data["Enrich"][0]["data"]["main"][0]
        self.assertEqual([item["json"] for item in enriched], [
            {"child": 1, "parent": "P1", "note": "upstream", "firstChild": 1},
            {"child": 2, "parent": "P1", "note": "upstream", "firstChild": 1},
            {"child": 3, "parent": "P1", "note": "upstream", "firstChild": 1},
        ])

    def test_multiple_explicit_pairings_make_start_item_ambiguous(self):
        wait_for(lambda: self.available() == 2)

        doc = workflow("ambiguous-explicit-pairing")
        append_node(doc, "code", {
            "mode": "runOnceForAllItems",
            "language": "javaScript",
            "jsCode": (
                "return [{"
                "json: { merged: true },"
                "pairedItem: [{ item: 0 }, { item: 1 }]"
                "}];"
            ),
        }, "MergePair")
        append_node(doc, "set", {
            "mode": "manual",
            "includeOtherFields": False,
            "options": {},
            "assignments": {"assignments": [{
                "name": "startId",
                "type": "string",
                "value": "={{ $('Start').item.json.id }}",
            }]},
        }, "ReadStart")

        execution_id = submit(self.create(doc), data={"items": [
            {"id": "a"},
            {"id": "b"},
        ]})

        def finished():
            state = execution(execution_id)
            return state if state["status"] not in ("new", "running") else None

        job = wait_for(finished, timeout=18)
        self.assertEqual(job["status"], "error")

        message = json.dumps(
            job.get("data", {}).get("resultData", {}).get("error", {}),
            ensure_ascii=False,
        ).lower()
        self.assertTrue(
            any(token in message for token in (
                "multiple", "ambiguous", "paired", "多个", "配对", "歧义"
            )),
            message,
        )

    def test_workflow_import_preview_shapes_upgrade_validation_and_no_write(self):
        list_path = "/workflows"
        before_ids = {workflow["id"] for workflow in request(list_path)["data"]}

        def start_node():
            return {
                "name": "Start",
                "type": "n8n-nodes-base.manualTrigger",
                "typeVersion": 1,
                "position": [0, 0],
                "parameters": {},
            }

        upgrade_doc = {
            "name": f"{PREFIX}_preview_upgrade",
            "nodes": [
                start_node(),
                {
                    "name": "LegacySet",
                    "type": "n8n-nodes-base.set",
                    "typeVersion": 1,
                    "position": [240, 0],
                    "parameters": {
                        "mode": "manual",
                        "options": {},
                        "values": {
                            "string": [{
                                "name": "legacy",
                                "value": "={{ $json.id }}",
                            }],
                            "number": [{
                                "name": "count",
                                "value": 3,
                            }],
                        },
                    },
                },
            ],
            "connections": {
                "Start": {"main": [[{
                    "node": "LegacySet",
                    "type": "main",
                    "index": 0,
                }]]},
            },
            "settings": {},
        }

        bad_doc = {
            "name": f"{PREFIX}_preview_bad_node",
            "nodes": [
                start_node(),
                {
                    "name": "UnknownNode",
                    "type": "n8n-nodes-base.thisNodeDoesNotExist",
                    "typeVersion": 1,
                    "position": [240, 0],
                    "parameters": {},
                },
            ],
            "connections": {
                "Start": {"main": [[{
                    "node": "UnknownNode",
                    "type": "main",
                    "index": 0,
                }]]},
            },
            "settings": {},
        }

        credential_doc = {
            "name": f"{PREFIX}_preview_credentials",
            "nodes": [
                start_node(),
                {
                    "name": "Pg",
                    "type": "n8n-nodes-base.postgres",
                    "typeVersion": 2.6,
                    "position": [240, 0],
                    "parameters": {
                        "operation": "executeQuery",
                        "query": "SELECT 1",
                        "options": {},
                    },
                    "credentials": {
                        "postgres": {
                            "id": "00000000000000000000000000000000",
                            "name": f"{PREFIX}_exported_postgres",
                        },
                    },
                },
            ],
            "connections": {
                "Start": {"main": [[{
                    "node": "Pg",
                    "type": "main",
                    "index": 0,
                }]]},
            },
            "settings": {},
        }

        def preview(payload):
            response = request(
                "/workflows/import/preview",
                payload,
                method="POST",
                expect=200,
            )
            self.assertIn("data", response)
            self.assertIsInstance(response["data"], list)
            return response["data"]

        all_entries = []

        single_entries = preview(upgrade_doc)
        self.assertEqual(len(single_entries), 1)
        all_entries.extend(single_entries)

        single = single_entries[0]
        self.assertEqual(single["errors"], [])
        self.assertIsInstance(single["warnings"], list)
        self.assertIn("workflow", single)

        upgraded_set = next(
            node for node in single["workflow"]["nodes"]
            if node["name"] == "LegacySet"
        )
        parameters = upgraded_set["parameters"]
        raw_assignments = parameters.get("assignments")
        if isinstance(raw_assignments, dict):
            assignments = raw_assignments.get("assignments", [])
        else:
            assignments = raw_assignments or []
        by_name = {item["name"]: item for item in assignments}

        self.assertIn("legacy", by_name)
        self.assertEqual(by_name["legacy"]["type"], "string")
        self.assertIn("$json.id", by_name["legacy"]["value"])
        self.assertIn("count", by_name)
        self.assertEqual(by_name["count"]["type"], "number")

        array_entries = preview([upgrade_doc, bad_doc])
        self.assertEqual(len(array_entries), 2)
        all_entries.extend(array_entries)
        self.assertFalse(array_entries[0]["errors"])
        self.assertTrue(array_entries[1]["errors"])
        for entry in array_entries:
            self.assertIn("workflow", entry)
            self.assertIn("errors", entry)
            self.assertIn("warnings", entry)

        wrapped_entries = preview({"data": [upgrade_doc]})
        self.assertEqual(len(wrapped_entries), 1)
        self.assertFalse(wrapped_entries[0]["errors"])
        all_entries.extend(wrapped_entries)

        credential_entries = preview(credential_doc)
        self.assertEqual(len(credential_entries), 1)
        all_entries.extend(credential_entries)

        for entry in all_entries:
            serialized = json.dumps(entry.get("workflow", {}), ensure_ascii=False)
            self.assertNotIn("00000000000000000000000000000000", serialized)
            self.assertNotIn(str(Cluster.credential), serialized)
            for node in entry.get("workflow", {}).get("nodes", []):
                for credential in (node.get("credentials") or {}).values():
                    if isinstance(credential, dict):
                        self.assertNotEqual(
                            credential.get("id"),
                            Cluster.credential,
                        )

        after_workflows = request(list_path)["data"]
        after_ids = {workflow["id"] for workflow in after_workflows}
        self.assertEqual(before_ids, after_ids)
        self.assertFalse(any(
            PREFIX in workflow["name"] and "preview" in workflow["name"]
            for workflow in after_workflows
        ))


class Regular(unittest.TestCase):
    def test_without_redis(self):
        port = unused_port()
        PORTS[:0] = [port,port]
        self.addCleanup(PORTS.__delitem__,slice(0,2))
        env = dict(os.environ, EXECUTIONS_MODE="regular",REDIS_URL="redis://127.0.0.1:1",N8N_RUNNERS_ENABLED="false")
        proc = subprocess.Popen([BIN,"main","--bind",f"127.0.0.1:{port}"], env=env)
        self.addCleanup(proc.wait, 8)
        self.addCleanup(proc.terminate)
        wait_for(lambda:proc.poll() is None and request("/cluster")["mode"]=="regular")
        doc = append_node(workflow("single"),"set",{"assignments":[{"name":"answer","value":42,"type":"number"}]})
        flow = request("/workflows",doc)["id"]
        self.addCleanup(Cluster.delete_flow,flow)
        self.assertEqual(result(await_job(submit(flow,data={})),"Transform"),{"answer":42})
        http = HTTPConnection("127.0.0.1", port, timeout=10)
        try:
            http.request("GET", "/metrics")
            response = http.getresponse()
            self.assertEqual(response.status, 200)
            lines = response.read().decode().splitlines()
            self.assertIn("# TYPE rf_executions_total gauge", lines)
            self.assertIn("rf_executions_started_total 1", lines)
            self.assertIn('rf_executions_finished_total{status="success"} 1', lines)
        finally:
            http.close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
