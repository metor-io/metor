"""Drives `ty server` over the samples and prints what an editor would show."""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
server = subprocess.Popen(
    ["uvx", "ty@1.5.0", "server"],
    cwd=ROOT,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
)
last_id = 0


def send(**msg):
    body = json.dumps({"jsonrpc": "2.0", **msg}).encode()
    server.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    server.stdin.flush()


def recv():
    size = 0
    while (line := server.stdout.readline().strip()) or not size:
        if not line and server.poll() is not None:
            sys.exit("ty server exited")
        if line.lower().startswith(b"content-length:"):
            size = int(line.split(b":")[1])
    return json.loads(server.stdout.read(size))


def request(method, params):
    global last_id
    last_id += 1
    mine = last_id
    send(id=mine, method=method, params=params)
    while True:
        msg = recv()
        if msg.get("id") == mine and "method" not in msg:
            if "error" in msg:
                sys.exit(f"{method}: {msg['error']}")
            return msg["result"]
        if "id" in msg:  # a request from the server
            items = msg["params"].get("items", []) if msg.get("params") else []
            send(id=msg["id"], result=[None] * len(items) or None)


request(
    "initialize",
    {
        "processId": None,
        "rootUri": ROOT.as_uri(),
        "workspaceFolders": [{"uri": ROOT.as_uri(), "name": "docs"}],
        "capabilities": {"textDocument": {"diagnostic": {}, "hover": {}, "completion": {}}},
    },
)
send(method="initialized", params={})


def show(file, edit=None, at=None):
    """Opens `file`, optionally replacing text, and queries just after `at`."""
    path = ROOT / "samples" / file
    text = path.read_text()
    if edit:
        assert edit[0] in text, edit
        text = text.replace(*edit, 1)
    uri = path.as_uri()
    doc = {"uri": uri, "languageId": "python", "version": 1, "text": text}
    send(method="textDocument/didOpen", params={"textDocument": doc})
    report = request("textDocument/diagnostic", {"textDocument": {"uri": uri}})
    print(f"\n{file} {'edited: ' + edit[1] if edit else ''}")
    for d in report["items"]:
        print(
            f"  {d['range']['start']['line'] + 1}: {d.get('code')}: {d['message'].splitlines()[0]}"
        )
    if at:
        before = text[: text.index(at) + len(at)]
        pos = {"line": before.count("\n"), "character": len(before) - before.rfind("\n") - 1}
        where = {"textDocument": {"uri": uri}, "position": pos}
        items = request("textDocument/completion", where) or []
        items = items["items"] if isinstance(items, dict) else items
        print("  completion:", [i["label"] for i in items if not i["label"].startswith("_")][:8])
        where["position"] = {**pos, "character": pos["character"] - 2}
        hover = request("textDocument/hover", where)
        print("  hover:", hover and str(hover["contents"])[:200])
    send(method="textDocument/didClose", params={"textDocument": {"uri": uri}})


for name in ("contracts", "mode", "detumble", "ubx", "target", "rejected", "rejected_config"):
    show(f"{name}.py")
show("target.py", at="omega_b=estimate.")
show("target.py", edit=("nav(sensors=sensors, gps=gps)", "nav(sensors=gps, gps=gps)"))
show("detumble.py", at="ctx.state.")
show("ubx.py", at="self.buf.")
server.kill()
