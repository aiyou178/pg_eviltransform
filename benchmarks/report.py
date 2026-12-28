import argparse
import csv
from collections import defaultdict
from math import isfinite
from pathlib import Path

CASES = {"eviltransform": ("batch", "scalar"), "jenksbins": ("unique", "repeated", "fractional")}


def report(path, packages, enforce):
    times = defaultdict(dict)
    with path.open() as handle:
        for case, name, value in csv.reader(handle, delimiter="\t"):
            duration = float(value)
            if not name or not isfinite(duration) or duration <= 0 or name in times[case]:
                raise ValueError(f"invalid measurement for {case}/{name}")
            times[case][name] = duration
    for package in packages:
        wins = 0
        for case in CASES[package]:
            entries = times[case]
            if "ours" not in entries or len(entries) < 3:
                raise ValueError(f"{case}: need our timing and at least two competitors")
            ours = entries.pop("ours")
            fastest = min(entries, key=entries.get)
            baseline = entries[fastest]
            print(f"| {path.stem} | {case} | {ours:.4f} | `{fastest}` | {baseline:.4f} "
                  f"| {baseline / ours:.2f}× |")
            wins += ours <= baseline * 0.90
        minimum = len(CASES[package]) // 2 + 1
        if enforce and wins < minimum:
            raise SystemExit(
                f"{package}: {wins} qualifying results, need {minimum} with at least "
                "10% less time than the fastest competitor"
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("files", nargs="+", type=Path)
    parser.add_argument("--require-win", choices=CASES)
    args = parser.parse_args()
    print("| Runtime | Workload | Ours (ms) | Fastest alternative | Time (ms) | Speedup |")
    print("| --- | --- | ---: | --- | ---: | ---: |")
    for filename in args.files:
        try:
            report(filename, [args.require_win] if args.require_win else CASES, bool(args.require_win))
        except (ValueError, OSError) as error:
            parser.error(f"{filename}: {error}")
