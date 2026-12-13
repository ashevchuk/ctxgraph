"""ctxgraph enricher for graphify (design 5.5.4).

Reads the project's graphify-out/graph.json (option ``graph`` for another
path, relative to the project root) and contributes graphify's inferred
edges and its concept and document nodes. It never runs graphify. Standard
library only; speaks ctxgraph's process plugin protocol: JSON-RPC 2.0, one
message per line on standard input and output, until input closes.
"""

import json
import os
import re
import sys

VERSION = "1"
DEFAULT_GRAPH = os.path.join("graphify-out", "graph.json")
LINE = re.compile(r"^L(\d+)")
# graphify relations that name a built-in ctxgraph edge kind.
KINDS = {"calls": "calls", "imports": "imports", "imports_from": "imports",
         "references": "references", "inherits": "inherits"}
KEPT = {"INFERRED", "AMBIGUOUS"}

options = {}
project_root = "."


def graph_path():
    path = options.get("graph") or DEFAULT_GRAPH
    return path if os.path.isabs(path) else os.path.join(project_root, path)


def state_of(path):
    """Size and modification time: unchanged input needs no reading."""
    try:
        stat = os.stat(path)
    except FileNotFoundError:
        return "absent"
    return "{}:{}".format(stat.st_size, stat.st_mtime_ns)


def relative(path):
    """A graphify source path relative to the project root, with '/'."""
    if not path:
        return ""
    if os.path.isabs(path):
        try:
            path = os.path.relpath(path, project_root)
        except ValueError:
            return path.replace(os.sep, "/")
    return path.replace(os.sep, "/")


def line_of(node):
    match = LINE.match(str(node.get("source_location") or ""))
    return int(match.group(1)) if match else None


def endpoint_and_node(node):
    """How an edge names `node`: a place in code, or the adapter's own node
    (returned too, to be added)."""
    path, line = relative(node.get("source_file")), line_of(node)
    if node.get("file_type") == "code" and path and line:
        return {"at": {"path": path, "line": line}}, None
    own = {
        "key": node["id"],
        "kind": node.get("file_type") or "concept",
        "name": node.get("label") or node["id"],
        "qualified_name": node.get("label") or node["id"],
        "span": {"path": path, "start_line": line, "end_line": line} if path and line else None,
    }
    return {"own": node["id"]}, own


def contribution(graph, state):
    ends, own_nodes = {}, {}
    for node in graph.get("nodes", []):
        if "id" not in node:
            continue
        end, own = endpoint_and_node(node)
        ends[node["id"]] = end
        if own:
            own_nodes[node["id"]] = own
    edges, used = [], set()
    for link in graph.get("links", graph.get("edges", [])):
        source, target = ends.get(link.get("source")), ends.get(link.get("target"))
        if source is None or target is None:
            continue
        confidence = link.get("confidence", "EXTRACTED")
        touches_own = "own" in source or "own" in target
        if confidence not in KEPT and not touches_own:
            continue
        edge = {
            "from": source, "to": target,
            "kind": KINDS.get(link.get("relation"), link.get("relation") or "related_to"),
            "confidence": "inferred" if confidence in KEPT else "extracted",
        }
        score = link.get("confidence_score")
        if confidence in KEPT and isinstance(score, (int, float)) and 0 <= score <= 1:
            edge["score"] = score
        edges.append(edge)
        for end in (source, target):
            if "own" in end:
                used.add(end["own"])
    # Only own nodes some kept edge reaches: a concept with no edge adds
    # nothing to navigate.
    nodes = [own_nodes[key] for key in sorted(used)]
    return {"state": state, "nodes": nodes, "edges": edges}


def enrich(params):
    previous = params.get("previous_state")
    path = graph_path()
    state = state_of(path)
    if previous == state:
        return {"unchanged": True}
    if state == "absent":
        return {"state": state, "nodes": [], "edges": []}
    with open(path, encoding="utf-8") as handle:
        graph = json.load(handle)
    return contribution(graph, state)


def answer(request_id, result=None, error=None):
    message = {"jsonrpc": "2.0", "id": request_id}
    if error is None:
        message["result"] = result
    else:
        message["error"] = {"code": -32000, "message": error}
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main():
    global options, project_root
    for line in sys.stdin:
        if not line.strip():
            continue
        request = json.loads(line)
        method, params, request_id = request.get("method"), request.get("params") or {}, request.get("id")
        try:
            if method == "initialize":
                if params.get("interface") != "enricher":
                    raise ValueError("this plugin is an enricher, not a " + str(params.get("interface")))
                options = params.get("options") or {}
                project_root = params.get("project_root") or "."
                answer(request_id, {"interface": "enricher"})
            elif method == "version":
                answer(request_id, VERSION)
            elif method == "enrich":
                answer(request_id, enrich(params))
            elif method == "shutdown":
                answer(request_id, None)
                return
            else:
                answer(request_id, error="unknown method " + str(method))
        except (OSError, ValueError, KeyError, TypeError) as err:
            answer(request_id, error="{}: {}".format(type(err).__name__, err))


if __name__ == "__main__":
    main()
