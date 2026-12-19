#!/usr/bin/env python3
"""Standalone Counter Ztrike Agent Driver (uses `counter-ztrike` CLI directly)."""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import urllib.error
import urllib.request
from pathlib import Path

IRREVERSIBLE_RE = re.compile(
    r"\b(pay|confirm\s*&\s*pay|place\s+order|complete\s+purchase|submit\s+order|"
    r"submit\s+ticket|confirm\s+booking|transfer|wire|delete\s+account|request\s+ride)\b",
    re.I,
)


def run_cli(bin_path: str, *args: str) -> dict:
    res = subprocess.run([bin_path, *args], capture_output=True, text=True, check=True)
    return json.loads(res.stdout)


def choose_llm_action(goal: str, proj: dict, ranked: list[dict]) -> dict | None:
    """Optional OpenAI-compatible step chooser using env vars (never hardcoded keys)."""
    if os.environ.get("XAI_API_KEY"):
        url = os.environ.get("AIOZ_FRONTIER_URL", "https://api.x.ai/v1/chat/completions")
        model = os.environ.get("AIOZ_FRONTIER_MODEL", "grok-4.7")
        key = os.environ["XAI_API_KEY"]
    elif os.environ.get("OPENAI_API_KEY"):
        url = os.environ.get("AIOZ_FRONTIER_URL", "https://api.openai.com/v1/chat/completions")
        model = os.environ.get("AIOZ_FRONTIER_MODEL", "gpt-4o-mini")
        key = os.environ["OPENAI_API_KEY"]
    else:
        return None

    compact_ctrls = [
        {"id": c["control"]["id"], "role": c["control"]["role"], "name": c["control"]["name"], "bid": c["control"]["backend_dom_node_id"]}
        for c in ranked[:20]
    ]
    body = json.dumps({
        "model": model,
        "messages": [
            {
                "role": "system",
                "content": "Return ONLY a JSON object for one browser step: {\"op\":\"click|fill|press_key|done\",\"backend_id\":int,\"value\":str,\"key\":str}.",
            },
            {
                "role": "user",
                "content": json.dumps({"goal": goal, "url": proj["url"], "title": proj["title"], "controls": compact_ctrls}),
            },
        ],
    }).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    content = data["choices"][0]["message"]["content"].strip()
    if content.startswith("```"):
        content = content.strip("`").split("\n", 1)[-1].rsplit("```", 1)[0].strip()
    return json.loads(content)


def main() -> int:
    ap = argparse.ArgumentParser(description="Standalone Counter Ztrike Agent")
    ap.add_argument("--bin", default="./target/debug/counter-ztrike")
    ap.add_argument("--debug-port", type=int, required=True)
    ap.add_argument("--goal", required=True)
    ap.add_argument("--url-contains", default="")
    ap.add_argument("--reflex-store", default=None)
    ap.add_argument("--params-json", default="{}")
    ap.add_argument("--dry-run", action="store_true")
    args = ap.parse_args()

    extra = ["--url-contains", args.url_contains] if args.url_contains else []
    snap = run_cli(args.bin, "read", "--debug-port", str(args.debug_port), "--goal", args.goal, *extra)
    proj = snap["projection"]
    ranked = snap.get("ranked") or []

    if proj.get("wall_detected"):
        print(json.dumps({"status": "human_handoff_required", "wall": proj["wall_detected"], "url": proj["url"]}, indent=2))
        return 0

    # Fast path: attempt verified Donk reflex replay if a matching reflex file exists.
    if args.reflex_store and Path(args.reflex_store).is_file():
        if args.dry_run:
            print(json.dumps({"status": "reflex_ready", "reflex_store": args.reflex_store, "origin": proj["origin"]}, indent=2))
            return 0
        try:
            rep = run_cli(
                args.bin, "replay",
                "--debug-port", str(args.debug_port),
                "--reflex-file", args.reflex_store,
                "--params-json", args.params_json,
                *extra,
            )
            print(json.dumps({"status": "replayed_zero_llm", "receipt": rep}, indent=2))
            return 0
        except subprocess.CalledProcessError as exc:
            print(json.dumps({"status": "reflex_skipped", "reason": exc.stderr.strip()[:200]}))

    if args.dry_run:
        print(json.dumps({"status": "ready", "url": proj["url"], "controls": len(proj["controls"]), "top_ranked": ranked[:8]}, indent=2))
        return 0

    try:
        action = choose_llm_action(args.goal, proj, ranked)
    except (urllib.error.URLError, KeyError, json.JSONDecodeError) as exc:
        print(json.dumps({"status": "brain_error", "error": str(exc)[:200]}, indent=2))
        return 1

    if not action or action.get("op") == "done":
        print(json.dumps({"status": "ready", "url": proj["url"], "controls": len(proj["controls"]), "top_ranked": ranked[:8]}, indent=2))
        return 0

    bid = int(action.get("backend_id", 0))
    target = next((c for c in proj["controls"] if c["backend_dom_node_id"] == bid), None)
    if target and IRREVERSIBLE_RE.search(target.get("name", "")):
        print(json.dumps({"status": "blocked_irreversible", "control": target["name"]}, indent=2))
        return 0

    cmd = [args.bin, "act", "--debug-port", str(args.debug_port), "--op", action["op"], "--backend-id", str(bid), *extra]
    if action.get("value"):
        cmd.extend(["--value", str(action["value"])])
    if action.get("key"):
        cmd.extend(["--key", str(action["key"])])
    res = run_cli(*cmd)
    print(json.dumps({"status": "acted", "action": action, "compact_delta": res.get("compact_delta", "")}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
