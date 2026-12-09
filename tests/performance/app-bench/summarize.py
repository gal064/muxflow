#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# ///
"""Builds summary.md from an app-bench results directory (Linux or macOS runner).

Each cell is the median over runs with the [min-max] spread; the ratio is
Tauri / GPUI, so above 1 means Tauri uses more (or takes longer).

Usage: summarize.py <results-dir> [<gpui-after-fix-results-dir>]

With a second directory (a GPUI-only rerun after a fix), scenarios it holds
get a "GPUI after fix" column and the ratio uses it; Tauri is not rerun.
"""

from __future__ import annotations

import json
import statistics
import sys
from pathlib import Path

SCENARIOS = [
    ("startup-cold", "Startup, cold (fresh app state, no helper daemon)"),
    ("startup-warm", "Startup, warm (seeded state, daemon and tmux running)"),
    ("idle-1x1", "Idle, 1 workspace x 1 terminal"),
    ("idle-8x2", "Idle, 8 tabs x 2 panes"),
    ("heavy-seq", "Heavy output: seq 1 3000000"),
    ("heavy-cat", "Heavy output: cat of 200k colored lines"),
    ("heavy-base64", "Heavy output: 24 MB of random base64"),
    ("stream", "Agent-like line stream (60 lines/s, 8x2 layout)"),
    ("agents-replay", "Recorded agents: 3 Claude + 3 Codex replays, rows working/done"),
    ("spinner-visible", "6 agents working, no output, window visible"),
    ("spinner-hidden", "6 agents working, no output, window on another workspace"),
    ("spinner-still", "B0: the same 6 agent rows done (no animation), no output, window visible"),
    ("agents-replay-static", "Recorded agents with a static working icon: 3 Claude + 3 Codex replays"),
    ("spinner-static-visible", "6 agents working with a static working icon, no output, window visible"),
    ("spinner-static-hidden", "6 agents working with a static working icon, window on another workspace"),
    ("editor", "Editor: Quick Open and open a 5 MB file (no scrolling)"),
    ("explorer", "Explorer: expand a 10,000-entry directory, 300 x Down"),
    ("typing", "Typing latency (keystroke to pixels)"),
    ("switch-same-tab", "Agent switch, target in the same tab (click to target focused)"),
    ("switch-other-tab", "Agent switch, target in another tab (click to target on screen)"),
    ("switch-other-workspace", "Agent switch, target in another workspace (click to target on screen)"),
    ("switch-cold-other-tab", "First switch in a launch, target in another tab (click to target on screen)"),
    ("switch-cold-other-workspace", "First switch in a launch, target in another workspace (click to target on screen)"),
    ("switch-cold-launch", "Launch to the first agent's pane on screen"),
    ("compositor-baseline", "Compositor alone, no app window"),
]

# (label, path into the result, unit, decimals)
METRICS = {
    "startup": [
        ("Window mapped", ("metrics", "window_map_ms"), "ms", 0),
        ("First terminal content", ("metrics", "first_content_ms"), "ms", 0),
        ("CPU during startup window", ("cpu_s", "app"), "CPU-s", 2),
        ("App PSS (max)", ("pss_mb", "app", "max"), "MB", 0),
    ],
    "steady": [
        ("App CPU", ("cpu_pct", "app"), "% core", 1),
        ("App GPU (all engines)", ("gpu_pct", "app"), "% busy", 1),
        ("Local host helper CPU", ("cpu_pct", "host"), "% core", 1),
        ("tmux CPU", ("cpu_pct", "tmux"), "% core", 1),
        ("ssh client CPU", ("cpu_pct", "ssh"), "% core", 1),
        ("Compositor CPU", ("cpu_pct", "compositor"), "% core", 1),
        ("Compositor GPU", ("gpu_pct", "compositor"), "% busy", 1),
        ("App PSS (mean)", ("pss_mb", "app", "mean"), "MB", 0),
        ("App RSS (mean)", ("rss_mb", "app", "mean"), "MB", 0),
        ("Host helper PSS (mean)", ("pss_mb", "host", "mean"), "MB", 0),
        ("Remote helper CPU", ("remote", "cpu_pct", "host"), "% core", 1),
        ("Remote tmux CPU", ("remote", "cpu_pct", "tmux"), "% core", 1),
        ("Remote sshd CPU", ("remote", "cpu_pct", "sshd"), "% core", 1),
        ("Remote helper RSS (mean)", ("remote", "rss_mb", "host", "mean"), "MB", 0),
    ],
    "heavy": [
        ("Wall time to final line", ("metrics", "wall_s"), "s", 2),
        ("App CPU-seconds", ("cpu_s", "app"), "CPU-s", 2),
        ("Local host helper CPU-seconds", ("cpu_s", "host"), "CPU-s", 2),
        ("tmux CPU-seconds", ("cpu_s", "tmux"), "CPU-s", 2),
        ("ssh client CPU-seconds", ("cpu_s", "ssh"), "CPU-s", 2),
        ("Compositor CPU-seconds", ("cpu_s", "compositor"), "CPU-s", 2),
        ("App PSS (peak sample)", ("pss_mb", "app", "max"), "MB", 0),
        ("App RSS (peak sample)", ("rss_mb", "app", "max"), "MB", 0),
        ("Remote helper CPU-seconds", ("remote", "cpu_s", "host"), "CPU-s", 2),
        ("Remote tmux CPU-seconds", ("remote", "cpu_s", "tmux"), "CPU-s", 2),
    ],
    "action": [
        ("Action window", ("duration_s",), "s", 1),
        ("App CPU-seconds", ("cpu_s", "app"), "CPU-s", 2),
        ("App GPU (all engines)", ("gpu_pct", "app"), "% busy", 1),
        ("Local host helper CPU-seconds", ("cpu_s", "host"), "CPU-s", 2),
        ("Compositor CPU-seconds", ("cpu_s", "compositor"), "CPU-s", 2),
        ("App PSS (peak sample)", ("pss_mb", "app", "max"), "MB", 0),
        ("App RSS (peak sample)", ("rss_mb", "app", "max"), "MB", 0),
        ("Remote helper CPU-seconds", ("remote", "cpu_s", "host"), "CPU-s", 2),
    ],
    "switch": [
        ("Painted, median", ("metrics", "painted_ms_median"), "ms", 0),
        ("Painted, p95", ("metrics", "painted_ms_p95"), "ms", 0),
        ("Target cursor focused, median", ("metrics", "focused_ms_median"), "ms", 0),
        ("Row drawn selected, median", ("metrics", "row_ms_median"), "ms", 0),
        ("Switches not painted within the timeout", ("metrics", "painted_missed"), "", 0),
        ("Wire bytes down (loopback link), median", ("metrics", "wire_down_median"), "B", 0),
    ],
    "typing": [
        ("Median latency", ("metrics", "latency_ms_median"), "ms", 1),
        ("p95 latency", ("metrics", "latency_ms_p95"), "ms", 1),
        ("Min latency", ("metrics", "latency_ms_min"), "ms", 1),
        ("Missed keys", ("metrics", "missed"), "", 0),
    ],
}


def kind(scenario: str) -> str:
    if scenario.startswith("startup"):
        return "startup"
    if scenario.startswith("heavy"):
        return "heavy"
    if scenario == "typing":
        return "typing"
    if scenario.startswith("switch-"):
        return "switch"
    if scenario in ("editor", "explorer"):
        return "action"
    return "steady"


def dig(data: dict, path: tuple) -> float | None:
    for key in path:
        if not isinstance(data, dict) or key not in data:
            return None
        data = data[key]
    return data if isinstance(data, (int, float)) else None


def cell(values: list[float], decimals: int) -> str:
    if not values:
        return "n/a"
    median = statistics.median(values)
    text = f"{median:.{decimals}f}"
    if len(values) > 1:
        text += f" [{min(values):.{decimals}f}-{max(values):.{decimals}f}]"
    if len(values) < 3:
        text += f" (n={len(values)})"
    return text


def ratio(tauri: list[float], gpui: list[float]) -> str:
    if not tauri or not gpui:
        return "n/a"
    a, b = statistics.median(tauri), statistics.median(gpui)
    if b == 0:
        return "n/a (GPUI 0)" if a else "="
    return f"{a / b:.2f}x"


def load(scenario_dir: Path) -> dict[str, list[dict]]:
    results: dict[str, list[dict]] = {}
    if scenario_dir.exists():
        for path in sorted(scenario_dir.glob("*-run*.json")):
            data = json.loads(path.read_text())
            results.setdefault(data["app"], []).append(data)
    return results


def values(runs: list[dict], path: tuple) -> list[float]:
    return [v for v in (dig(r, path) for r in runs) if v is not None]


def main() -> int:
    if len(sys.argv) not in (2, 3):
        print(__doc__.strip(), file=sys.stderr)
        return 2
    root = Path(sys.argv[1])
    after_root = Path(sys.argv[2]) if len(sys.argv) == 3 else None
    meta = json.loads((root / "meta.json").read_text()) if (root / "meta.json").exists() else {}
    lines = ["# Muxflow desktop benchmark: Tauri vs GPUI", ""]
    if meta:
        lines += [
            f"Run started {meta.get('started')}; {meta.get('runs')} runs per cell; "
            f"steady windows {meta.get('window_s')} s after {meta.get('settle_s')} s settle; "
            f"compositor: {meta.get('compositor')}.",
            "",
        ]
    lines += [
        "Cells: median [min-max] over runs. Ratio = Tauri / GPUI (above 1: Tauri uses more or takes longer).",
        "CPU in % of one core; GPU as % engine-busy time from DRM fdinfo; memory summed over the process tree.",
        "",
    ]
    if (root / "notes.md").exists():  # run-specific caveats written by the operator
        lines += [(root / "notes.md").read_text().strip(), ""]
    if (root / "fix.md").exists():  # operator's note on a fix measured with a second directory
        lines += [(root / "fix.md").read_text().strip(), ""]
    if (root / "sizes.md").exists():
        lines += [(root / "sizes.md").read_text().strip(), ""]
    links = sorted(d.name for d in root.glob("ssh-*") if d.is_dir())
    for host in ("local", "ssh", *links):
        host_dir = root / host
        if not host_dir.exists():
            continue
        lines += [f"## Host: {host}", ""]
        for scenario, title in SCENARIOS:
            scenario_dir = host_dir / scenario
            if not scenario_dir.exists() and not (after_root and (after_root / host / scenario).exists()):
                continue
            results = load(scenario_dir)
            after = load(after_root / host / scenario).get("gpui", []) if after_root else []
            lines += [f"### {title}", ""]
            if scenario == "compositor-baseline":
                data = results.get("none", [{}])[0]
                lines += [f"Compositor CPU {data.get('cpu_pct', {}).get('compositor', 'n/a')} % core, "
                          f"GPU {data.get('gpu_pct', {}).get('compositor', 'n/a')} % busy over "
                          f"{data.get('duration_s', 'n/a')} s.", ""]
                continue
            if after:
                lines += ["| Metric | Tauri | GPUI before fix | GPUI after fix | Tauri/GPUI (after) |",
                          "|---|---|---|---|---|"]
            else:
                lines += ["| Metric | Tauri | GPUI | Tauri/GPUI |", "|---|---|---|---|"]
            for label, path, unit, decimals in METRICS[kind(scenario)]:
                tauri = values(results.get("tauri", []), path)
                gpui = values(results.get("gpui", []), path)
                fixed = values(after, path)
                if not tauri and not gpui and not fixed:
                    continue
                name = f"{label} ({unit})" if unit else label
                if after:
                    lines.append(f"| {name} | {cell(tauri, decimals)} | {cell(gpui, decimals)} | "
                                 f"{cell(fixed, decimals)} | {ratio(tauri, fixed)} |")
                else:
                    lines.append(f"| {name} | {cell(tauri, decimals)} | {cell(gpui, decimals)} | {ratio(tauri, gpui)} |")
            if kind(scenario) == "switch":
                # Every switch of every run in one pool, beside the per-run medians above.
                def pooled(runs: list[dict]) -> str:
                    v = sorted(x["painted_ms"] for r in runs for x in r.get("samples", [])
                               if x.get("painted_ms") is not None)
                    if not v:
                        return "n/a"
                    p95 = v[min(len(v) - 1, int(round(0.95 * (len(v) - 1))))]
                    return f"{statistics.median(v):.0f} / {p95:.0f} (n={len(v)})"
                if after:
                    lines.append(f"| Painted, all switches pooled: median / p95 (ms) | n/a | "
                                 f"{pooled(results.get('gpui', []))} | {pooled(after)} | |")
                else:
                    lines.append(f"| Painted, all switches pooled: median / p95 (ms) | n/a | "
                                 f"{pooled(results.get('gpui', []))} | |")
            errors = [f"{r['app']} run {r['run']}: {r['metrics']['error']}"
                      for runs in [*results.values(), after] for r in runs if r.get("metrics", {}).get("error")]
            if errors:
                lines += ["", "Errors: " + "; ".join(errors)]
            lines.append("")
    (root / "summary.md").write_text("\n".join(lines) + "\n")
    print(root / "summary.md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
