#!/usr/bin/env python3
"""Fail if any Criterion benchmark regressed against a saved baseline.

Run after `cargo bench ... -- --baseline <name>`: Criterion then writes
`<bench>/change/estimates.json`, where `mean.point_estimate` is the relative
change (0.10 == 10% slower). Usage: bench_gate.py <criterion_dir> <threshold>
"""
import json
import pathlib
import sys


def main() -> int:
    root = pathlib.Path(sys.argv[1])
    threshold = float(sys.argv[2])
    files = sorted(root.glob("**/change/estimates.json"))
    if not files:
        print("error: no Criterion comparison results found", file=sys.stderr)
        return 1

    regressions = []
    for path in files:
        name = path.parent.parent.relative_to(root).as_posix()
        change = json.loads(path.read_text())["mean"]["point_estimate"]
        marker = "REGRESSION" if change > threshold else "ok"
        print(f"{marker:10} {change:+8.1%}  {name}")
        if change > threshold:
            regressions.append(name)

    if regressions:
        print(
            f"\n{len(regressions)} benchmark(s) slower than the {threshold:.0%} threshold",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
