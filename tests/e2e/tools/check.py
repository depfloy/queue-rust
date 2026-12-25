#!/usr/bin/env python3
"""Assertions for tests/e2e/inside.sh. Each sub-command prints one PASS/FAIL line and exits 0/1.

check.py schema   ID FILE DEF                 every line validates against v1.schema.json $defs/DEF
                                              (DEF failed: against failed-v1.schema.json)
check.py rows     ID FILE EXPECTED_JSON       last snapshot line: exact row set and values
check.py jobs     ID FILE EXPECTED_JSON PID CONNECTION QUEUE
                                              exact multiset of (job, outcome, attempt, exception)
check.py hygiene  ID FILE                     no payload/error markers, allowed keys only, sizes
check.py count    ID FILE MIN MAX             number of non-empty lines in [MIN, MAX]
"""
import json
import os
import sys
from collections import Counter

FAILED_SCHEMA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "schema", "failed-v1.schema.json")
SCHEMA = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "schema", "v1.schema.json")
JOB_KEYS = {"v", "type", "ts", "runtime", "connection", "queue", "job", "outcome",
            "duration_ms", "attempt", "exception", "pid"}
MARKERS = [b"SECRET-PAYLOAD-MARKER", b"SECRET-ERROR-MARKER", b"boom:"]


def result(check_id, ok, desc, detail=""):
    print(f"{'PASS' if ok else 'FAIL'} {check_id} {desc}" + (f" :: {detail}" if detail and not ok else ""))
    sys.exit(0 if ok else 1)


def raw_lines(path):
    if not os.path.exists(path):
        return []
    with open(path, "rb") as handle:
        return [line for line in handle.read().split(b"\n") if line.strip()]


def parse(line):
    value = json.loads(line.decode("utf-8"))
    if not isinstance(value, dict):
        raise ValueError("not an object")
    return value


def cmd_schema(check_id, path, definition):
    import jsonschema

    with open(FAILED_SCHEMA if definition == "failed" else SCHEMA) as handle:
        schema = json.load(handle)
    sub = dict(schema)
    if definition != "failed":
        sub.pop("oneOf", None)
        sub["$ref"] = f"#/$defs/{definition}"
    validator = jsonschema.Draft202012Validator(sub)
    lines = raw_lines(path)
    errors = []
    for number, line in enumerate(lines, 1):
        try:
            value = parse(line)
        except Exception as error:  # noqa: BLE001
            errors.append(f"line {number}: not JSON ({error})")
            continue
        for error in validator.iter_errors(value):
            errors.append(f"line {number}: {error.message}")
    result(check_id, bool(lines) and not errors, f"{len(lines)} {definition} line(s) match the schema",
           "; ".join(errors[:5]) or "no lines")


def cmd_rows(check_id, path, expected_json):
    expected = json.loads(expected_json)
    lines = raw_lines(path)
    snapshots = []
    for line in lines:
        try:
            value = parse(line)
        except Exception:  # noqa: BLE001
            continue
        if value.get("type") == "snapshot":
            snapshots.append(value)
    if not snapshots:
        result(check_id, False, "snapshot rows", "no snapshot line")
    rows = snapshots[-1]["queues"]
    keyed = {(row["connection"], row["queue"]): row for row in rows}
    problems = []
    if len(keyed) != len(rows):
        problems.append("duplicate rows")
    want_keys = {(item["connection"], item["queue"]) for item in expected}
    if set(keyed) != want_keys:
        problems.append(f"row set {sorted(keyed)} != {sorted(want_keys)}")
    for item in expected:
        row = keyed.get((item["connection"], item["queue"]))
        if row is None:
            continue
        for field in ("supported", "pending", "delayed", "reserved", "driver"):
            if field in item and row.get(field) != item[field]:
                problems.append(f"{item['connection']}:{item['queue']} {field}={row.get(field)!r} want {item[field]!r}")
        age = row.get("oldest_pending_age_ms")
        if item.get("age_null") and age is not None:
            problems.append(f"{item['queue']} age {age} want null")
        if "age_min" in item and (age is None or age < item["age_min"] or age > item["age_max"]):
            problems.append(f"{item['queue']} age {age} not in [{item['age_min']}, {item['age_max']}]")
        if row.get("approximate") not in (None, False):
            problems.append(f"{item['queue']} approximate={row.get('approximate')}")
        for needle in item.get("reason_excludes", []):
            if needle in (row.get("reason") or ""):
                problems.append(f"reason leaks {needle!r}: {row.get('reason')!r}")
    result(check_id, not problems, f"snapshot rows match {len(expected)} expected", "; ".join(problems))


def short(name):
    if name.startswith("e2e.long."):
        return "LONG"
    return name.rsplit("::", 1)[-1]


def cmd_jobs(check_id, path, expected_json, pid, connection, queue):
    expected = json.loads(expected_json)
    problems = []
    seen = Counter()
    for line in raw_lines(path):
        try:
            value = parse(line)
        except Exception as error:  # noqa: BLE001
            problems.append(f"bad datagram {line[:80]!r}: {error}")
            continue
        exception = value.get("exception")
        exception_kind = None if exception is None else short(exception)
        seen[(short(value["job"]), value["outcome"], value["attempt"], exception_kind)] += 1
        if value.get("runtime") != "rust":
            problems.append(f"runtime {value.get('runtime')}")
        if str(value.get("pid")) != str(pid):
            problems.append(f"pid {value.get('pid')} want {pid}")
        if value.get("connection") != connection or value.get("queue") != queue:
            problems.append(f"place {value.get('connection')}:{value.get('queue')} want {connection}:{queue}")
        if not isinstance(value.get("duration_ms"), int):
            problems.append("duration_ms missing")
    want = Counter()
    for item in expected:
        want[(item["job"], item["outcome"], item["attempt"], item.get("exception"))] += item.get("count", 1)
    if seen != want:
        missing = want - seen
        extra = seen - want
        problems.append(f"missing {dict(missing)} extra {dict(extra)}")
    result(check_id, not problems, f"{sum(want.values())} datagrams with expected job/outcome/attempt/exception",
           "; ".join(dict.fromkeys(problems)))


def cmd_hygiene(check_id, path):
    problems = []
    lines = raw_lines(path)
    for line in lines:
        for marker in MARKERS:
            if marker in line:
                problems.append(f"marker {marker!r} leaked")
        if len(line) > 4096:
            problems.append(f"datagram {len(line)} bytes > 4096")
        try:
            value = parse(line)
        except Exception as error:  # noqa: BLE001
            problems.append(f"not JSON: {error}")
            continue
        extra = set(value) - JOB_KEYS
        if extra:
            problems.append(f"unexpected keys {sorted(extra)}")
        if len(value.get("job", "")) > 255:
            problems.append(f"job {len(value['job'])} chars > 255")
        if value.get("job", "").startswith("e2e.long.") and len(value["job"]) != 255:
            problems.append(f"long job name truncated to {len(value['job'])} chars, want 255")
    result(check_id, bool(lines) and not problems,
           f"{len(lines)} datagrams: no payload/error text, no wait_ms/memory_peak_bytes, <=4096 bytes, job<=255 chars",
           "; ".join(dict.fromkeys(problems)) or "no lines")


def cmd_count(check_id, path, low, high):
    count = len(raw_lines(path))
    result(check_id, int(low) <= count <= int(high), f"line count {count} in [{low}, {high}]", f"got {count}")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    {"schema": cmd_schema, "rows": cmd_rows, "jobs": cmd_jobs, "hygiene": cmd_hygiene,
     "count": cmd_count}[command](*args)
