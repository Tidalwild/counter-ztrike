# Counter Ztrike

**Counter Ztrike** treats any live webpage like a Counter-Strike game engine rather than a slideshow of screenshots:

1. **Structural Game-State Reader (`projection.rs` + `cdp.rs`)** — Reads Chromium `Accessibility.getFullAXTree` (including child `iframe`s) and `DOM.describeNode` with **zero screenshots**, isolates active modals (`dialog` / `alertdialog`), scrubs `password` / `file` / `hidden` fields, and halts cleanly on CAPTCHA / OTP walls (`human_handoff_required`).
2. **Incremental Delta + Redacted XHR Stream (`delta.rs`)** — Captures `Network.responseReceived` JSON payloads (`XHR` / `Fetch`) and diffs AX/DOM state between actions (`+CTRL` / `-CTRL` / `~CTRL` / `+TEXT` / `XHR`), cutting LLM context bytes by ~83–93%.
3. **Zero-LLM Fuzzy & Synonym Ranker (`ranker.rs`)** — Ranks 200–400+ live page controls locally in microseconds (`"Coke"` -> `"Coca-Cola® (L) - Add to cart"`, `"checkout"` -> `"Review payment and address"`), eliminating the multi-turn blind lookup loops of earlier web agents.
4. **Two-Speed Control + Donk Crystallized Reflexes (`donk.rs`)** — Slow tactical Brain emits compact JSON actions or short mechanical chains (`fill` + `press_key: Enter`). Repeat flows crystallize into parameterized **Donk Reflexes** (`{{query}}`) that validate against literal overfitting (`"cheeseburger"` rejected!) and replay at **0 LLM calls**, falling back to the Brain automatically on structural drift.

## Build & Test

```bash
cargo test
```

## CLI Usage

```bash
# Structural snapshot + fuzzy top controls
counter-ztrike read --debug-port 9222 --goal "Search for Counter-Strike"

# Dispatch one structural action, wait for DOM/AX quiet settle, print compact delta + XHR JSON
counter-ztrike act --debug-port 9222 --op fill --backend-id 42 --value "Counter-Strike"

# Run the standalone Brain + Donk Crystallized Reflex loop
python3 python/counter_ztrike_agent.py --debug-port 9222 --goal "Search Wikipedia for 'Counter-Strike'" --reflex-store ./donk-reflexes.json
```
