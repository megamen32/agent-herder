#!/usr/bin/env python3
"""Compare the released AHAP schema to the candidate (JSON, no provider needed)."""
import argparse
import json
from pathlib import Path


def major(version):
    return int(version.split(".", 1)[0])


def variants(schema, root):
    """Expand refs and sums inside a single Schemars document."""
    if isinstance(schema, bool):
        return [{}] if schema else [{"not": {}}]
    if "$ref" in schema:
        pointer = schema["$ref"]
        if not pointer.startswith("#/"):
            raise ValueError(f"non-local schema reference {pointer}")
        target = root
        for part in pointer[2:].split("/"):
            target = target[part.replace("~1", "/").replace("~0", "~")]
        return variants(target, root)
    for keyword in ("anyOf", "oneOf"):
        if keyword in schema:
            return [leaf for item in schema[keyword] for leaf in variants(item, root)]
    if isinstance(schema.get("type"), list):
        return [{"type": "null"} if t == "null" else {**schema, "type": t} for t in schema["type"]]
    return [schema]


def compare_schema(old, new, path):
    def compare(prior, candidate, where, stack):
        def branch(a, b):
            pair = (id(a), id(b))
            if pair in stack:
                return []
            seen = stack | {pair}
            if "type" in a and a.get("type") != b.get("type"):
                return [f"{where}: type changed"]
            if "const" in a and (b.get("const") != a["const"] and a["const"] not in b.get("enum", [])):
                return [f"{where}: constant removed"]
            if "enum" in a and any(v not in b.get("enum", []) and b.get("const") != v for v in a["enum"]):
                return [f"{where}: enumeration value removed"]
            props = b.get("properties", {})
            errors = []
            for name, old_field in a.get("properties", {}).items():
                field = f"{where}.{name}"
                if name not in props:
                    errors.append(f"{field}: field removed")
                else:
                    errors += compare(old_field, props[name], field, seen)
            aa, bb = set(a.get("required", [])), set(b.get("required", []))
            if aa != bb:
                errors.append(f"{where}: required fields changed: {sorted(aa ^ bb)}")
            if isinstance(a.get("items"), dict):
                if not isinstance(b.get("items"), dict):
                    errors.append(f"{where}[]: item schema removed")
                else:
                    errors += compare(a["items"], b["items"], where + "[]", seen)
            if isinstance(a.get("additionalProperties"), dict):
                if not isinstance(b.get("additionalProperties"), dict):
                    errors.append(f"{where}.*: map value schema removed")
                else:
                    errors += compare(a["additionalProperties"], b["additionalProperties"], where + ".*", seen)
            return errors

        next_branches = variants(candidate, new)
        return [error
                for a in variants(prior, old)
                for error in min((branch(a, b) for b in next_branches), key=len)]

    return compare(old, new, path, set())


def incompatibilities(old, new):
    before, after = major(old["ahapVersion"]), major(new["ahapVersion"])
    if after > before:
        return []
    if after < before:
        return ["AHAP major version went backwards"]
    errors = []

    for name in ("initialize", "shutdown"):
        for direction in ("params", "result"):
            errors += compare_schema(old[name][direction], new[name][direction], f"{name}.{direction}")
    for name in ("event", "error"):
        errors += compare_schema(old[name], new[name], name)
    for name, code in old["errorCodes"].items():
        if new["errorCodes"].get(name) != code:
            errors.append(f"errorCodes.{name}: code removed or changed")
    for name, before in old["methods"].items():
        current = new["methods"].get(name)
        if current is None:
            errors.append(f"{name}: method removed")
            continue
        for field in ("tool", "effect", "required", "retryable"):
            if current.get(field) != before[field]:
                errors.append(f"{name}.{field}: contract changed")
        for direction in ("params", "result"):
            errors += compare_schema(before[direction], current[direction], f"{name}.{direction}")
    return list(dict.fromkeys(errors))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("released", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    errors = incompatibilities(json.loads(args.released.read_text()), json.loads(args.candidate.read_text()))
    if errors:
        raise SystemExit("Breaking AHAP change without a new major:\n  " + "\n  ".join(errors))
    print("AHAP contract: compatible fields and methods, or an explicitly new major.")


if __name__ == "__main__":
    main()
