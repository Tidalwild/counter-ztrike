# Counter Ztrike

**Treat any live webpage like a structured game engine instead of a slideshow of screenshots.**

`counter-ztrike` is a tiny, zero-Playwright Rust engine (only 3 dependencies: `serde`, `serde_json`, `sha2`) for fast, safe autonomous web reading and control — via CLI or built-in **MCP server** (`counter-ztrike mcp`).

## What It Does

1. **Source-First Public Reader (`source_fetch.rs`)** — Reads static/public HTML with zero Chromium launch, strips `<script>`/`<style>`, scrubs password/file/hidden fields, and runs wall detection.
2. **Structural CDP Reader (`projection.rs` + `cdp.rs` + `dom_fallback.rs`)** — Reads Chromium's `Accessibility.getFullAXTree` over **loopback-only** WebSocket CDP with open Shadow-DOM fallback, active modal isolation, and protected-field scrubbing.
3. **Incremental Delta + Redacted XHR (`delta.rs`)** — Computes compact post-action DOM/AX diffs and captures `XHR`/`Fetch` JSON previews with sensitive keys (`token`, `secret`, `password`, `cookie`, `card`, `cvv`, `otp`, `api_key`) automatically redacted.
4. **Zero-LLM Fuzzy & Synonym Ranker (`ranker.rs`)** — Ranks hundreds of live page controls locally in microseconds (`"find large Coke"` → `"Coca-Cola (L) - Add to cart"`).
5. **Donk Crystallized Reflexes & Strict Replay (`donk.rs` + `replay.rs`)** — Parameterizes verified multi-step traces (`{{query}}`), enforces origin/uniqueness/precondition checks, re-observes post-step effects, blocks irreversible labels, and latches `UncertainActionLock` after lost acknowledgements.
6. **Built-in Stdio MCP Server (`mcp.rs`)** — Zero-dependency JSON-RPC 2.0 server exposing `cz_fetch`, `cz_read`, `cz_rank`, and `cz_act`.

## Quickstart

```sh
cargo test --locked
cargo build --release
```

### CLI Examples

```sh
# 1. Source-first read (zero Chromium required)
counter-ztrike fetch --url "https://example.com/" --goal "more information"

# 2. Live structural snapshot from loopback Chromium
counter-ztrike read --debug-port 9222 --goal "Search for Counter-Strike"

# 3. Dispatch one guarded action and inspect compact delta + redacted XHR
counter-ztrike act --debug-port 9222 --op fill --backend-id 42 --value "Counter-Strike"

# 4. Crystallize & replay parameterized zero-LLM Donk reflexes
counter-ztrike crystallize --trace-file trace.json --origin "https://en.wikipedia.org" --intent search --params-json '{"query":"Rust"}' > search.reflex.json
counter-ztrike replay --debug-port 9222 --reflex-file search.reflex.json --params-json '{"query":"Counter-Strike"}'

# 5. Standalone Python driver (dry-run or live Brain + Donk replay)
python3 python/counter_ztrike_agent.py --debug-port 9222 --goal "Search Wikipedia" --dry-run
```

## MCP Client Configuration

```json
{
  "mcpServers": {
    "counter-ztrike": {
      "command": "/path/to/counter-ztrike",
      "args": ["mcp", "--debug-port", "9222"]
    }
  }
}
```

## Safety Guarantees

- Refuses non-loopback CDP WebSocket endpoints.
- Scrubs protected inputs (`password`, `file`, `hidden`) and redacts sensitive JSON fields in XHR summaries.
- Blocks irreversible actions (*Place Order*, *Pay Now*, *Confirm Payment*, *Delete Account*, etc.) unless `--confirm-irreversible` / `confirm_irreversible: true` is explicitly provided.
- Never attempts to bypass CAPTCHAs, passkeys, or authentication challenges (`wall_detected` triggers human handoff).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
