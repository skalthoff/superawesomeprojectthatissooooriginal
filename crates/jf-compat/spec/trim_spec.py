#!/usr/bin/env python3
"""Trim Jellyfin's OpenAPI document to what the compat checks read.

Usage: trim_spec.py openapi.json > jellyfin-openapi-<version>.json

Get openapi.json from a running Jellyfin at /api-docs/openapi.json. Keeps
paths, 2xx responses and component schemas; drops prose, parameters and
request bodies, and the duplicate camelCase/PascalCase content types.
"""
import json
import sys

DROP = {"description", "summary", "example", "tags", "operationId", "security",
        "parameters", "requestBody", "externalDocs", "deprecated"}


def strip(o):
    if isinstance(o, dict):
        return {k: strip(v) for k, v in o.items() if k not in DROP}
    if isinstance(o, list):
        return [strip(x) for x in o]
    return o


spec = json.load(open(sys.argv[1]))
out = {"info": spec["info"], "paths": strip(spec["paths"]),
       "components": {"schemas": strip(spec["components"]["schemas"])}}
for methods in out["paths"].values():
    for op in methods.values():
        op["responses"] = {k: v for k, v in op.get("responses", {}).items() if k.startswith("2")}
        for resp in op["responses"].values():
            if "content" in resp:
                resp["content"] = {ct: s for ct, s in resp["content"].items() if "profile=" not in ct}
json.dump(out, sys.stdout, indent=1, sort_keys=True)
sys.stdout.write("\n")
