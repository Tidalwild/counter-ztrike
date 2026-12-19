# Security Policy

## Design Guarantees

- **Loopback-only CDP:** `counter-ztrike` refuses non-loopback WebSocket URLs (`validate_loopback_ws_url`). Never expose a Chromium `--remote-debugging-port` to an untrusted network.
- **Protected-field scrubbing:** Password, file, and hidden inputs (plus sensitive JSON keys such as `token`, `secret`, `cookie`, `card`, `cvv`, `otp`, `api_key`) are stripped or redacted before returning projections or XHR previews.
- **Irreversible-action gate:** Both the CLI `act` command, the MCP `cz_act` tool, and strict Donk replay block labels such as *Place Order*, *Pay Now*, *Confirm Payment*, and *Delete Account* unless explicitly confirmed (`--confirm-irreversible` / `confirm_irreversible: true`).
- **Uncertain-action lock:** Lost acknowledgements after a dispatched effect latch `UncertainActionLock` and refuse blind retries until reconciled.
- **No CAPTCHA / anti-bot bypass:** Wall detection (`captcha`, `passkey_or_biometric`, `auth_or_otp`) stops execution and hands control back to the human.

## Reporting a Vulnerability

Please report security issues privately using GitHub Security Advisories on this repository rather than opening a public issue.
