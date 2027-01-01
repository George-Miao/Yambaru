"""Per action and compositor. Never pool across configurations or devices."""

import json
from pathlib import Path
import sys


def rows(root):
    primary = json.loads((root / "yambaru.json").read_text())
    guests = primary["guest"]
    names = ["yambaru", "niri", "hyprland"]
    if guests:
        names.append("vulkan")
    for name in names:
        result = primary if name == "yambaru" else json.loads((root / f"{name}.json").read_text())
        if result["guest"] != guests:
            raise ValueError("mixed guest and foreground results")
        label = "yambaru/" + result["output"]["backend"] if name in ("yambaru", "vulkan") else name
        for row in result["summary"].values():
            trials = [s for s in result["samples"] if s["action"] == row["action"] and s["status"] == "ok"]
            firsts = sum(s["first_change_ms"] is not None for s in trials)
            spans = sum(s["duration_ms"] is not None for s in trials)
            yield [result["observer"], row["action"], label, result["refresh_mhz"], row["runs"],
                   firsts, row["median_first_change_ms"], spans, row["median_duration_ms"], row["interval_count"],
                   row["changed_fps"], row["p50_ms"], row["p99_ms"], row["median_cpu_ms"]]


def value(number):
    if number is None:
        return "n/a"
    return f"{number:.2f}" if isinstance(number, float) else str(number)


if __name__ == "__main__":
    print("observer", "action", "compositor", "refresh_mhz", "runs", "first_n", "first_ms",
          "span_n", "span_ms", "intervals", "changes_per_s", "p50_ms", "p99_ms", "compositor_cpu_ms", sep="\t")
    for row in sorted(rows(Path(sys.argv[1]))):
        print(*map(value, row), sep="\t")
