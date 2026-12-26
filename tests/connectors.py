"""Integration test against an isolated regular/queue cluster and a disposable MySQL database.
Set RF_URL, N8N_API_KEY, MYSQL_PORT, MYSQL_PASSWORD and allow RF_URL in RUSTFLOW_HTTP_ORIGINS.
"""
import os, json, secrets, time, urllib.request, urllib.error

url=os.environ["RF_URL"]
headers={"X-N8N-API-KEY":os.environ["N8N_API_KEY"],"Content-Type":"application/json"}
table="rf_"+secrets.token_hex(6)
def req(path,data=None,method=None):
    r=urllib.request.Request(url+"/api/v1/"+path,data=json.dumps(data).encode() if data is not None else None,headers=headers,method=method)
    try:
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(r,timeout=20) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        raise AssertionError((path,error.code,error.read()[:180])) from None

def execute(node,items=None,expected="success"):
    node.update(name="target",position=[0,0])
    doc=dict(name=table,nodes=[node],connections={},settings={})
    fid=req("workflows",doc)["id"]
    try:
        eid=req(f"workflows/{fid}/run",dict(items=items or [{}]))["executionId"]
        for _ in range(200):
            state=req(f"executions/{eid}?includeData=true")
            if state["status"] not in ("new","running"):
                result=state["data"]["resultData"]
                assert state["status"]==expected, (state["status"],result.get("error",{}).get("message"))
                if expected=="success":
                    return [r["json"] for r in result["runData"]["target"][0]["data"]["main"][0]]
                return result["error"]["message"]
            time.sleep(.05)
        raise AssertionError("execution timeout")
    finally:
        req("workflows/"+fid,method="DELETE")

http="n8n-nodes-base.httpRequest"
assert execute(dict(type=http,parameters=dict(url=url+"/healthz")))==[{"status":"ok"}]
assert "RUSTFLOW_HTTP_ORIGINS" in execute(dict(type=http,parameters=dict(url="https://example.invalid/")),expected="error")
print("HTTP success, deny unlisted origin")
data=dict(host="127.0.0.1",port=int(os.environ["MYSQL_PORT"]),user="root",password=os.environ["MYSQL_PASSWORD"],database="testdata",ssl=False)
credential=req("credentials",dict(name=table,type="mySql",data=data))
assert credential["type"]=="mySql" and "data" not in credential
cid=credential["id"]
def query(sql,bind="",**kwargs):
    return execute(dict(type="n8n-nodes-base.mySql",typeVersion=2.5,credentials={"mySql":{"id":cid}},
                        parameters=dict(operation="executeQuery",query=sql,options=dict(queryReplacement=bind,queryBatching="transaction"))),**kwargs)
try:
    assert req("credentials/"+cid+"/test",{})["status"]=="OK"
    query(f"CREATE TABLE {table}(id INT PRIMARY KEY,msg VARCHAR(64))")
    rows=[{"id":1,"msg":"你好, O'Reilly"},{"id":2,"msg":"two"}]
    query(f"INSERT INTO {table} VALUES($2,$1)","={{ [$json.msg, $json.id] }}",items=rows)
    query(f"INSERT INTO {table} VALUES(?,?)","={{ [$json.id, $json.msg] }}",items=[{"id":3,"msg":"rollback"},rows[0]],expected="error")
    assert query(f"SELECT id,msg FROM {table} ORDER BY id")==rows
    print("MySQL credential, prepared statements, commit, rollback and unicode readback OK")
finally:
    try: query(f"DROP TABLE IF EXISTS {table}")
    finally: req("credentials/"+cid,method="DELETE")
