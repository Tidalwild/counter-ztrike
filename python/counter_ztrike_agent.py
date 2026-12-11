#!/usr/bin/env python3
"""Standalone Counter Ztrike Agent Driver (uses `counter-ztrike` CLI directly without aiozd)."""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import urllib.parse
import urllib.request
from pathlib import Path

IRREVERSIBLE_RE = re.compile(
    r"\b(pay|confirm\s*&\s*pay|place\s+order|complete\s+purchase|submit\s+order|submit\s+ticket|confirm\s+booking|transfer|wire|delete\s+account)\b",
    re.I,
)


def run_cli(bin_path: str, *args: str) -> dict:
    res = subprocess.run([bin_path, *args], capture_output=True, text=True, check=True)
    return json.loads(res.stdout)


def main() -> int:
    ap = argparse.ArgumentParser(description="Standalone Counter Ztrike Agent")
    ap.add_argument("--bin", default="./target/debug/counter-ztrike")
    ap.add_argument("--debug-port", type=int, required=True)
    ap.add_argument("--goal", required=True)
    ap.add_argument("--url-contains", default="")
    ap.add_argument("--reflex-store", default=None)
    args = ap.parse_args()
    extra = ["--url-contains", args.url_contains] if args.url_contains else []
    snap = run_cli(args.bin, "read", "--debug-port", str(args.debug_port), "--goal", args.goal, *extra)
    proj = snap["projection"]
    if proj.get("wall_detected"):
        print(json.dumps({"status": "human_handoff_required", "wall": proj["wall_detected"], "url": proj["url"]}, indent=2))
        return 0
    print(json.dumps({"status": "ready", "url": proj["url"], "controls": len(proj["controls"]), "top_ranked": snap.get("ranked", [])[:8]}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
