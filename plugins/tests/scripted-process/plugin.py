"""Test process plugin: answers for whichever interface its manifest names.

Options steer it: ``crash_on`` (method: exit), ``crash_after`` (exit on
that many calls after ``initialize``), ``hang_on`` (method: never
answer), ``error_on`` (method: answer with a JSON-RPC error), ``stderr``
(text written to standard error at start), ``garbage_on`` (method: answer
with a line that is not JSON), ``state`` (the enricher's state). It exits
when its standard input closes.
"""

import json
import os
import sys
import time

options = {}


def classify(params):
    return [
        {"line": number, "signal": {"kind": "failure", "severity": "error"}}
        for number, line in enumerate(params["lines"], start=1)
        if "FAIL" in line
    ]


def select(params):
    total = len(params["lines"])
    return [{"first": 1, "last": min(2, total)}] if total else []


def evaluate(params):
    event = params["event"]
    if event.get("tool_name") != "Probe":
        return None
    return {
        "action": "deny_redirect",
        "message": "pid={} kind={} input={} bytes={}".format(
            os.getpid(), event["kind"], json.dumps(event["tool_input"]), event["output_bytes"]
        ),
    }


def info(_params):
    return {"version": "1", "extensions": ["txt"]}


def extract(params):
    nodes = []
    for number, line in enumerate(params["source"].split("\n"), start=1):
        if line.startswith("def "):
            name = line[4:].strip()
            nodes.append({
                "key": name, "parent": None, "kind": "function", "name": name,
                "qualified_name": name,
                "span": {"start_byte": 0, "end_byte": 0, "start_line": number, "end_line": number},
            })
    return {"nodes": nodes, "edges": [], "references": []}


def version(_params):
    return "1"


def enrich(params):
    state = options.get("state", "s")
    if params.get("previous_state") == state:
        return {"unchanged": True}
    return {
        "state": state,
        "nodes": [{"key": "topic", "kind": "concept", "name": "topic", "qualified_name": "Topic", "span": None}],
        "edges": [{
            "from": {"at": {"path": "notes.txt", "line": 2}}, "to": {"own": "topic"},
            "kind": "about", "confidence": "inferred", "score": 0.5,
        }],
    }


METHODS = {
    "classify": classify, "is_fallback": lambda _p: False, "select": select,
    "evaluate": evaluate, "info": info, "extract": extract, "version": version,
    "enrich": enrich,
}


def answer(request_id, result=None, error=None):
    message = {"jsonrpc": "2.0", "id": request_id}
    if error is None:
        message["result"] = result
    else:
        message["error"] = {"code": -32000, "message": error}
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main():
    global options
    calls = 0
    for line in sys.stdin:
        request = json.loads(line)
        method, params, request_id = request["method"], request.get("params", {}), request["id"]
        if method == "initialize":
            options = params.get("options") or {}
            if options.get("stderr"):
                sys.stderr.write(options["stderr"] + "\n")
                sys.stderr.flush()
            answer(request_id, {"interface": params["interface"]})
            continue
        calls += 1
        if options.get("crash_on") == method or options.get("crash_after") == calls:
            sys.exit(3)
        if options.get("hang_on") == method:
            time.sleep(3600)
        if options.get("garbage_on") == method:
            sys.stdout.write("this is not json\n")
            sys.stdout.flush()
            continue
        if options.get("error_on") == method:
            answer(request_id, error="asked to fail " + method)
            continue
        answer(request_id, METHODS[method](params))


if __name__ == "__main__":
    main()
