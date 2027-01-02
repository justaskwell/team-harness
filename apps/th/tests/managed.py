"""An independent, blocked provider. Only an acknowledged grant can release it."""
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
import socket
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid

tests = Path(__file__).resolve().parent
sys.path.insert(0, str(tests))
import schema_check

cli = Path(sys.argv[1]).resolve()
fixture = '''#!/usr/bin/env python3
import sys,json,os,time,uuid
from pathlib import Path
h=Path(os.environ["CODEX_HOME"])
assert not any(k in os.environ for k in ("OPENAI_API_KEY","CODEX_API_KEY","TH_SECRET"))
assert not (Path.cwd()/"private").exists()
tid=str(uuid.uuid4())
turn=str(uuid.uuid4())
opened=False
def send(v):
 print(json.dumps(v),flush=True)
for row in sys.stdin:
 q=json.loads(row)
 if 'id' not in q:continue
 m=q['method'];p=q.get('params',{})
 if m=="initialize":
  version="0.180.0-alpha.5.1" if not (h/"version-drift").exists() else "0.180.0-alpha.5"
  r={"userAgent":"th/"+version+" test","platformFamily":"unix","platformOs":"macos"}
 elif m=="account/read":
  account="two" if opened and (h/"late-account").exists() else (h/"account").read_text()
  r={"userId":"test","account":{"type":"chatgpt","planType":"pro"},"workspaceRouting":{"chatgptAccountId":account,"backendOrigin":"https://chatgpt.com"}}
  if opened and (h/"late-plan").exists():r["account"]["planType"]="plus"
 elif m=="account/rateLimits/read":
  r={"accountId":"one","ordinaryUsageAllowed":True,"rateLimits":{"planType":"pro","limitId":"codex","spendControlReached":False,"primary":{"usedPercent":5,"windowDurationMins":300,"resetsAt":int(time.time())+60},"credits":{"hasCredits":False,"unlimited":False,"balance":"0"}}}
  if opened and (h/"late-plan").exists():r["rateLimits"]["planType"]="plus"
  if opened and (h/"unknown-allowance").exists():r.pop("ordinaryUsageAllowed")
  if opened and (h/"credits").exists():r["rateLimits"]["credits"]["hasCredits"]=True
  if opened and (h/"late-quota").exists():
   r["rateLimitsByLimitId"]={"codex":dict(r["rateLimits"])}
   r["rateLimits"]["spendControlReached"]=True
 elif m=="config/read":r={"config":{"model":"test-model","features":dict.fromkeys(("plugins","hooks","apps","multi_agent_v2","unified_exec","shell_tool"),False)}}
 elif m=="thread/start":
  opened=True
  assert p["sandbox"]=="read-only" and p["approvalPolicy"]=="never" and p["environments"]==[]
  r={"model":"test-model","isolatedDynamicTools":p.get("isolatedDynamicTools",False),"thread":{"ephemeral":p.get("ephemeral",False),"id":tid,"cwd":str(Path.cwd()),"modelProvider":"openai","source":"appServer"},"cwd":str(Path.cwd()),"modelProvider":"openai","sandbox":{"type":"readOnly","networkAccess":False},"approvalPolicy":"never"}
  r["thread"].update(sessionId=tid,status={"type":"idle"},preview="",turns=[])
  if (h/"forked-start").exists():r["thread"]["forkedFromId"]=str(uuid.uuid4())
  if (h/"existing-turn").exists():r["thread"]["turns"]=[{"id":"prior","status":"completed"}]
  if not r["thread"]["ephemeral"]:r.pop("isolatedDynamicTools")
 elif m in ("thread/list","thread/read","thread/turns/list","thread/queue/list"):
  saved=json.loads((h/"original").read_text())
  if m=="thread/list":
   assert p.get("currentAccountOnly") and p["includedThreadIds"]==[saved["id"]]
   r={"data":[] if p["archived"] else [{"id":saved["id"]}],"nextCursor":None}
  elif m=="thread/read":
   assert p["threadId"]==saved["id"] and not p.get("includeTurns")
   identity=tid if (h/"lookalike").exists() else saved["id"]
   r={"thread":{"id":identity,"status":{"type":"notLoaded"},"ephemeral":False,"cwd":saved["cwd"],"modelProvider":"openai"}}
  elif m=="thread/turns/list":
   assert p["threadId"]==saved["id"] and p["limit"]==1
   items=[] if p["itemsView"]=="notLoaded" else [
    {"type":"userMessage","content":saved["input"]},
    {"type":"agentMessage","text":"Zero is a price. Missing prices need a rule.","phase":"final_answer"}]
   r={"data":[{"status":"completed","completedAt":100,"items":items,"id":saved["turn"],"itemsView":p["itemsView"]}],"nextCursor":None}
  else:r={"data":[],"nextCursor":None}
 elif m=="mcpServerStatus/list":
  r={"data":[],"nextCursor":None}
  if (h/"mcp").exists():r["data"].append({"runtimeStatus":"running","tools":{"unexpected":{}}})
 elif m=="turn/start":
  assert p['threadId']==tid
  (h/'original').write_text(json.dumps(dict(cwd=str(Path.cwd()),id=tid,input=p["input"],turn=turn)))
  prompt=p["input"][0]["text"]
  assert "CASE_ZERO" in prompt
  with open(h/'starts','a')as f:print(tid,file=f)
  r={"turn":{"id":turn,"status":"inProgress","items":[]}}
 elif m=="turn/interrupt":
  assert p["turnId"]==turn
  (h/"cancelled").touch(); r={}
 else:raise RuntimeError(m)
 send({"id":q["id"],"result":r})
 if m=="turn/start":
  client=p.get("clientUserMessageId")
  if (h/"disconnect").exists():sys.exit(0)
  def event(name,**fields):
   send(dict(method=name,params=dict(threadId=tid,turnId=turn,**fields)))
  if (h/"wrong-input").exists():client=str(uuid.uuid4())
  event("item/completed",item=dict(type="userMessage",clientId=client,content=p['input']))
  import select
  while not (h/"release").exists() and not select.select([sys.stdin],[],[],.05)[0]:
   pass
  if (h/"release").exists():
   event("item/completed",item=dict(type="agentMessage",text="Zero is a price. Missing prices need a rule.",phase="final_answer"))
   event("turn/completed",turn=dict(id=turn,status="completed",completedAt=int(time.time())))
 if m=="turn/interrupt":
  stopped=dict(id=turn,status="interrupted")
  if not (h/"unconfirmed").exists():stopped["completedAt"]=int(time.time())
  event("turn/completed",turn=stopped)
'''
with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    project = home / "project"
    profile = home / "state"
    profile.mkdir(mode=0o700)
    provider = home / "codex"
    provider.write_text(fixture)
    provider.chmod(0o700)
    (profile / "account").write_text("one")
    (home / ".gitconfig").write_text("[user]\nname = Test\nemail = test@example.invalid\n")
    env = dict(HOME=str(home), TMPDIR=str(home), LANG="C", PATH="/usr/bin:/bin:/usr/sbin:/sbin",
               TH_TEST_MANAGER=str(tests / "fake_manager.py"), TH_TEST_BACKEND="launchd",
               TH_AUTO_UPDATE="0", GIT_CONFIG_NOSYSTEM="1", TH_SECRET="never forward")

    def call(*args, data=None, error=None, cwd=project):
        r = subprocess.run([cli, "--non-interactive", "--json", *args], env=env,
                           input=json.dumps(data) if data else "", text=True, cwd=cwd,
                           timeout=20, capture_output=True)
        doc = json.loads(r.stdout)
        assert (r.returncode != 0) == bool(error) and doc.get("code") == error, (args, r.returncode, doc)
        if not error:
            schema_check.check(args, doc["data"])
        return doc["data"]

    def until(fn):
        end = time.monotonic() + 10
        while time.monotonic() < end:
            if fn():
                return
            time.sleep(.08)
        raise AssertionError("expected job transition")

    call("init", str(project), cwd=home)
    (project / "private").write_text("private")
    request = dict(request_id=str(uuid.uuid4()), provider="codex", binary=str(provider),
                   profile=str(profile), goal="Check prices", material="CASE_ZERO", timeout=45)
    routes = {r["provider"]:r for r in call("job", "routes", cwd=home)["routes"]}
    assert set(routes) == {"codex", "claude", "agy"}
    for provider, row in routes.items():
        if provider == "agy" or sys.platform != "darwin":
            assert row["capabilities"]["route"] == "blocked"
            assert row["capabilities"]["control"] == "none"
            assert row["capabilities"]["interaction"] == "unavailable"
            assert row["execution_owner"] == "none"
        elif provider == "claude":
            assert row["execution_owner"] == "claude_cli"
            assert row["capabilities"]["execution"] == "remote_control"
            assert row["capabilities"]["approval"] == "per_session_sync"
        assert not row["desktop"]["automatic_fallback"]
    assert "foreground" in routes["agy"]["next_action"]
    assert "approval" in routes["claude"]["next_action"]
    assert call("job", "submit", "--dry-run", data=request)["dry_run"]
    # Use previews only. Never check a real account or start a Claude worker.
    opts = dict(sync=True, project=str(home / "separate-project"), max_turns=8)
    rc = dict(request, provider="claude", history="native", remote_control=opts, timeout=900)
    if sys.platform == "darwin":
        for timeout, turns in [(30, 1), (900, 8)]:
            preview = call("job", "submit", "--dry-run", data=dict(
                rc, timeout=timeout, remote_control=dict(opts, max_turns=turns)))
            assert preview["dry_run"] and preview["plan"]["turns"] == turns
            assert preview["execution_owner"] == "claude_cli"
            assert "Anthropic" in preview["plan"]["effects"]
            assert "confirm_command" not in preview and "review_id" not in preview
    else:
        call("job", "submit", "--dry-run", data=rc, error="JOB_ROUTE_UNAVAILABLE")
    call("job", "submit", "--dry-run", data=dict(request, provider="claude"),
         error="JOB_ROUTE_UNAVAILABLE")
    call("job", "submit", "--dry-run", data=dict(request, timeout=181), error="INVALID_JOB_INPUT")
    for changes in (
        dict(provider="codex"), dict(history="temporary"), dict(reader_revision=str(uuid.uuid4())),
        dict(timeout=29), dict(timeout=901), dict(goal="/exit"), dict(goal="!pwd"),
        dict(material="a\rb"), dict(goal="x", material="测" * 400),
        dict(remote_control=dict(opts, sync=False)), dict(remote_control=dict(opts, unknown=True)),
        dict(remote_control=dict(opts, max_turns=0)), dict(remote_control=dict(opts, max_turns=9)),
        dict(remote_control=dict(opts, project="relative")),
        *(dict(remote_control={k: v for k, v in opts.items() if k != missing}) for missing in opts),
    ):
        call("job", "submit", "--dry-run", data=dict(rc, **changes), error="INVALID_JOB_INPUT")
    assert not (home/".th/jobs").exists()
    call("job", "submit", "--review", data={**request,"provider":"agy"}, error="JOB_ROUTE_UNAVAILABLE")
    call("job", "submit", "--review", data={**request,"publish":True}, error="INVALID_JOB_INPUT")
    call("job","submit","--review",data={**request,"reader_revision":"not-a-registration"},error="INVALID_JOB_INPUT")
    call("daemon", "start")
    try:
        version = call("daemon", "status")["running_version"]
        assert version
        def review():
            return call("job", "submit", "--review", data=request)
        def confirm(record):
            return call("job", "submit", "--confirm", record["review_id"])
        @contextmanager
        def replace_receipt(path, content):
            original = path.read_bytes()
            path.write_bytes(content)
            try:
                yield
            finally:
                path.write_bytes(original)

        plan = review()
        receipt = home / ".th/jobs" / (request["request_id"] + ".json")
        reviewed = receipt.read_bytes()
        call("job", "stop", plan["job_id"], "--turn", "1", error="JOB_CONTROL_UNAVAILABLE")
        correction = ("job", "correct", plan["job_id"], "--turn", "1", "--request-id", str(uuid.uuid4()))
        call(*correction, data={"text": "New input"}, error="JOB_CONTROL_UNAVAILABLE")
        call(*correction, data={"text": "New input", "grant": True}, error="INVALID_JOB_INPUT")
        assert receipt.read_bytes() == reviewed
        assert plan["plan"]["input"] == dict(request, history="temporary")
        assert plan["plan"]["provider_check"]["runtime"] == "th/0.180.0-alpha.5.1"
        # Even a matching replacement input checksum cannot make this the reviewed plan.
        for change in ("input", "review_id", "expires_at", "authority", "state"):
            obj = json.loads(reviewed)
            if change == "input":
                obj["input"]["material"] += " changed"
                obj["input_digest"] = hashlib.sha256(json.dumps(obj["input"], separators=(",",":")).encode()).hexdigest()
            elif change == "authority":
                obj["authority"]["model"] = "another-model"
            elif change == "expires_at":
                obj["expires_at"] += 3600
            elif change == "review_id":
                obj["review_id"] = str(uuid.uuid4())
            else:
                obj["state"] = "queued"
            with replace_receipt(receipt, json.dumps(obj).encode()):
                call("job","submit","--confirm",plan["review_id"],error="JOB_CONFLICT")
        with replace_receipt(receipt, reviewed[:90]):
            call("job","status",request["request_id"],error="JOB_CONFLICT")
        assert plan["state"] == "reviewed" and not (profile/"starts").exists()
        assert review()["review_id"] == plan["review_id"]
        call("job","submit","--review",data={**request,"goal":"different"},error="JOB_CONFLICT")
        item = confirm(plan)
        assert item["job_id"] == request["request_id"]
        jid = item["job_id"]
        until(lambda: (profile / "starts").exists())
        running = receipt.read_bytes()
        for _ in range(20):
            assert call("job","status",jid)["state"] == "running"
        assert confirm(plan)["job_id"] == jid
        assert call("job","list")["total_items"] == 1
        assert call("daemon","status")["active_workers"] == 1
        # The only worker is busy. A queued receipt must still be cancellable
        # even if its admission acknowledgement never arrives.
        queued = call("job","submit","--review",
                      data=dict(request, request_id=str(uuid.uuid4())))
        pending = call("job","submit","--confirm",queued["review_id"],error="JOB_ADMISSION_PENDING")
        assert pending["state"] == "queued" and pending["job_id"] == queued["job_id"]
        pending_file = receipt.with_name(queued["job_id"] + ".json")
        pending_bytes = pending_file.read_bytes()
        assert call("job","cancel",queued["job_id"])["state"] == "cancelled"
        # Recreate the gap between creating the one-use claim and replacing
        # a queued record. A reader must not report a spurious lost worker.
        with (pending_file.parent/"admission.lock").open("rb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with replace_receipt(pending_file, pending_bytes):
                reader = subprocess.Popen([cli, "--json", "job", "status", queued["job_id"]],
                                          env=env, cwd=project, stdout=subprocess.PIPE)
                time.sleep(.25)
            fcntl.flock(lock, fcntl.LOCK_UN)
            body, _ = reader.communicate(timeout=5)
            assert reader.returncode == 0 and json.loads(body)["data"]["state"] == "cancelled"
        assert confirm(queued)["state"] == "cancelled"
        assert call("job","status",jid)["state"] == "running"
        (profile / "release").touch()
        until(lambda: call("job","status",jid)["state"]=="completed")
        result = call("job","result",jid)
        assert "Zero" in result["result"] and result["acceptance"]=="pending"
        assert result["input_digest"] == plan["input_digest"]
        saved = json.loads(receipt.read_bytes())
        assert "reader_grant" not in saved
        assert saved["output_digest"] == result["output_digest"] == hashlib.sha256(result["result"].encode()).hexdigest()
        assert saved["session"] is None
        for override in (dict(result="forged"), dict(output_digest="0"*64), dict(state="reviewed"),
                         dict(result="forged", output_digest=hashlib.sha256(b"forged").hexdigest())):
            with replace_receipt(receipt, json.dumps(dict(saved, **override)).encode()):
                call("job","result",jid,error="JOB_CONFLICT")
        # Simulate a stale snapshot restored after the process released its one-use claim.
        until(lambda: call("daemon","status")["active_workers"] == 0)
        for old in (running, reviewed):
            with replace_receipt(receipt, old):
                assert call("job","status",jid)["state"] == "uncertain"
                assert confirm(plan)["state"] == "uncertain"
                assert receipt.read_bytes() == old
        assert len((profile/"starts").read_text().splitlines()) == 1
        assert "result" not in call("job","status",jid)
        assert call("job", "open", jid)["native"] == {"opened": False, "control_transferred": False}
        call("job","cancel",jid)
        assert call("job","result",jid)["result"] == result["result"]
        other = home/"other"
        call("init",str(other),cwd=home)
        call("job","status",jid,error="JOB_NOT_FOUND",cwd=other)
        call("job","submit","--confirm",plan["review_id"],error="JOB_NOT_FOUND",cwd=other)
        assert call("job","list",cwd=other)["total_items"] == 0
        (profile / "release").unlink()
        request["request_id"] = str(uuid.uuid4())
        refused = review()
        (profile / "account").write_text("two")
        confirm(refused)
        until(lambda: call("job","status",request["request_id"])["state"] == "blocked")
        (profile / "account").write_text("one")
        for marker, expected in [("late-quota", "JOB_ACCOUNT_REQUIRED"),
                                 ("late-account", "JOB_ACCOUNT_REQUIRED"),
                                 ("late-plan", "JOB_ACCOUNT_REQUIRED"),
                                 ("unknown-allowance", "JOB_ACCOUNT_REQUIRED"),
                                 ("credits", "JOB_ACCOUNT_REQUIRED"),
                                 ("version-drift", "JOB_ROUTE_UNAVAILABLE"),
                                 ("forked-start", "JOB_ROUTE_UNAVAILABLE"),
                                 ("existing-turn", "JOB_ROUTE_UNAVAILABLE"),
                                 ("mcp", "JOB_ROUTE_UNAVAILABLE")]:
            request["request_id"] = str(uuid.uuid4())
            reviewed_job = review()
            (profile / marker).touch()
            jid = confirm(reviewed_job)["job_id"]
            until(lambda: call("job","status",jid)["state"] == "blocked")
            blocked = confirm(reviewed_job)
            assert blocked["reason"] == expected, (marker, blocked)
            assert len((profile/"starts").read_text().splitlines()) == 1
            (profile / marker).unlink()
        request["request_id"] = str(uuid.uuid4())
        cancel = confirm(review())
        jid = cancel["job_id"]
        until(lambda: len((profile/"starts").read_text().splitlines()) == 2)
        call("job","cancel",jid)
        until(lambda: call("job","status",jid)["state"] == "cancelled")
        assert (profile / "cancelled").is_file()
        (profile/"disconnect").touch()
        request["request_id"] = str(uuid.uuid4())
        lost = review()
        jid = confirm(lost)["job_id"]
        until(lambda: call("job","status",jid)["state"] == "uncertain")
        assert confirm(lost)["state"] == "uncertain"
        assert len((profile/"starts").read_text().splitlines()) == 3
        (profile/"disconnect").unlink()

        (profile/"unconfirmed").touch()
        request["request_id"] = str(uuid.uuid4())
        incomplete = review()
        jid = confirm(incomplete)["job_id"]
        until(lambda: len((profile/"starts").read_text().splitlines()) == 4)
        call("job","cancel",jid)
        until(lambda: call("job","status",jid)["state"] == "uncertain")
        assert confirm(incomplete)["state"] == "uncertain"
        (profile/"unconfirmed").unlink()

        (profile/"release").touch()
        (profile/"wrong-input").touch()
        request["request_id"] = str(uuid.uuid4())
        jid = confirm(review())["job_id"]
        until(lambda: call("job","status",jid)["state"] == "uncertain")
        assert "result" not in call("job","result",jid)
        (profile/"wrong-input").unlink()

        request.update(request_id=str(uuid.uuid4()), history="native")
        native = review()
        jid = confirm(native)["job_id"]
        until(lambda: call("job","status",jid)["state"] == "completed")
        threads = (profile/"starts").read_text().splitlines()
        assert len(threads) == len(set(threads)) == 6
        guidance = call("job","open",jid)
        assert guidance["session_id"] == threads[-1]
        assert guidance["native"] == {"opened":False, "control_transferred":False,
                                      "link":"codex://threads/" + threads[-1]}
        assert "session_id" not in call("job","status",jid)
        verified = call("job","open",jid,"--verify")
        assert verified["native"]["session_verified"] and not verified["native"]["control_transferred"]
        assert verified["session_id"] == threads[-1] and not verified["native"]["opened"]
        (profile/"lookalike").touch()
        rejected = subprocess.run([cli,"job","open",jid,"--verify","--json"],env=env,cwd=project,
                                  timeout=20,text=True,capture_output=True)
        assert rejected.returncode and "codex://" not in rejected.stdout
        assert call("job","status",jid)["state"] == "completed"
        (profile/"lookalike").unlink()
        # The same ID and review text must not authenticate a different
        # retained job's scratch directory, or a replacement at the old path.
        original = json.loads((profile / "original").read_bytes())
        work = Path(original["cwd"])
        other_work = work.parent.parent / "check-other" / "work"
        other_work.mkdir(mode=0o700, parents=True)
        with replace_receipt(profile / "original", json.dumps(dict(original, cwd=str(other_work))).encode()):
            call("job", "open", jid, "--verify", error="JOB_SESSION_UNVERIFIED")
        saved_work = work.with_name("saved-work")
        work.rename(saved_work)
        work.mkdir(mode=0o700)
        call("job", "open", jid, "--verify", error="JOB_SESSION_UNVERIFIED")
        work.rename(work.with_name("replacement"))
        saved_work.rename(work)
        assert call("job", "open", jid, "--verify")["native"]["session_verified"]
        # A service restart preserves the original terminal outcome and cannot
        # convert an uncertain attempt into another chargeable invocation.
        call("daemon","restart")
        assert confirm(native)["state"] == "completed"
        assert confirm(lost)["state"] == "uncertain"
        assert (profile/"starts").read_text().splitlines() == threads
    finally:
        call("daemon", "stop")

    # A revision on the exact local project is the only additional reader.
    # Preview and confirmation check it separately, even with the daemon off.
    agents = home / ".th/agents"
    agents.mkdir(mode=0o700, exist_ok=True)
    registry = agents / "registry.json"
    device, revision = str(uuid.uuid4()), str(uuid.uuid4())
    reader = dict(request, request_id=str(uuid.uuid4()), reader_revision=revision)
    info = dict(account_id="local", device_id=device, peer_id=str(uuid.uuid4()),
                revision=revision, name="viewer", charter="Read one job", project="project")
    binding = dict(host={"claude":dict(code=400, mcp=401, desktop=398,
                           host_session="local_"+str(uuid.uuid4()), proc_start="first",
                           processes=[1]*32, socket_dev=3, socket_ino=8)},
                   cwd=str(project), project=str(project), account="test", thread=str(uuid.uuid4()))
    record = dict(profile=info, binding=binding, doing=None, updated=0, teams=[])
    index = dict(format=2, device=device, peers=[record], retired=[], removals=[])
    def register():
        registry.write_text(json.dumps(index))
        registry.chmod(0o600)
    register()
    grant = call("job","submit","--review",data=reader)
    assert grant["plan"]["additional_reader"]["registration_revision"] == revision
    assert grant["plan"]["additional_reader"]["control"] is False
    path = home / ".th/jobs" / (reader["request_id"] + ".json")
    proposed = path.read_bytes()
    assert "reader_grant" not in json.loads(proposed)
    call("job", "submit", "--confirm", grant["review_id"], error="JOB_SERVICE_REQUIRED")
    assert path.read_bytes() == proposed
    # Rebind during the service check. The old revision must never reach the queue.
    sock = home / ".th/daemon/control.sock"
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
        listener.bind(str(sock))
        sock.chmod(0o600)
        listener.settimeout(5)
        listener.listen()
        with subprocess.Popen(
            [cli, "--non-interactive", "--json", "job", "submit", "--confirm", grant["review_id"]],
            env=env, cwd=project, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as pending:
            conn, _ = listener.accept()
            with conn:
                conn.settimeout(3)
                assert conn.makefile("rb").read(7) == b"status"
                info["revision"] = str(uuid.uuid4())
                register()
                conn.sendall(json.dumps(dict(running_version=version, job_protocol=1)).encode())
            reply, _ = pending.communicate(timeout=5)
            assert pending.returncode != 0 and json.loads(reply)["code"] == "AGENT_ACCESS_REQUIRED"
    sock.unlink()
    assert path.read_bytes() == proposed
    call("job","submit","--confirm",grant["review_id"],error="AGENT_ACCESS_REQUIRED")
    assert call("job","status",reader["request_id"])["state"] == "reviewed"
    assert (profile/"starts").read_text().splitlines() == threads
    assert path.read_bytes() == proposed
    assert call("job", "cancel", reader["request_id"])["state"] == "cancelled"
    assert "reader_grant" not in json.loads(path.read_bytes())

    # A fresh confirmation binds the selected reader to the same frozen
    # receipt. Repeating it cannot replace the reader or extend the grant.
    reader.update(request_id=str(uuid.uuid4()), reader_revision=info["revision"], history="temporary")
    grant = call("job", "submit", "--review", data=reader)
    path = home / ".th/jobs" / (reader["request_id"] + ".json")
    call("daemon", "start")
    try:
        confirm(grant)
        until(lambda: call("job", "status", reader["request_id"])["state"] == "completed")
        completed = path.read_bytes()
        saved = json.loads(completed)
        assert saved["reader_grant"] == reader["reader_revision"]
        assert saved["expires_at"] == grant["expires_at"]
        assert confirm(grant)["state"] == "completed"
        assert path.read_bytes() == completed
        for replacement in (None, revision):
            tampered = dict(saved, reader_grant=replacement)
            with replace_receipt(path, json.dumps(tampered).encode()):
                call("job", "status", reader["request_id"], error="JOB_CONFLICT")
        assert len((profile / "starts").read_text().splitlines()) == len(threads) + 1
    finally:
        call("daemon", "stop")
