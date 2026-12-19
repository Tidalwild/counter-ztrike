# Contributing to Counter Ztrike

Thank you for helping keep `counter-ztrike` fast, minimal, and safe.

## Local Checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
python3 -m py_compile python/counter_ztrike_agent.py
```

## Guidelines

- Keep the Rust core lightweight (avoid heavy browser-automation frameworks or unnecessary dependencies).
- All tests in CI must run offline or against loopback mocks — no external internet access required.
- Never bypass CAPTCHAs, anti-bot challenges, authentication walls, or irreversible-action guards.
- Never commit API keys, cookies, browser profiles, or personal file paths.
