# T176: Pair Web / phone devices with one-time QR codes instead of the master token

Status: ready-for-agent

Priority: P2 / Scope: `crates/ertangle-daemon/src/web.rs`, `web/index.html`, `web/qr.rs`, `xhost_peers.rs` (or a new device store), TUI `:web qr|copy`, CLI `ertangle web`, docs / Depends on: T161, T165

## Problem

`:web qr` / `:web copy` put the daemon's long-lived master remote token into the URL. Anyone who sees the QR code or the copied link has full, permanent access, the token cannot be revoked per device, and there is no record of which phones are logged in. Cross-host pairing (T161/T162/T165) already uses short-lived codes and per-peer revocable tokens; the Web path should work the same way.

## Decisions

- **One-time pairing link.** `:web qr` / `:web copy` / `ertangle web qr` issue a random single-use pairing secret (≥128 bits, base64url), valid for 5 minutes, and the QR/link carries `…/#pair=<secret>` (fragment, so it is not sent in request lines or logged). The master token is no longer embedded.
- **Exchange.** The page posts the secret to `POST /api/pair` with a device name (default from the User-Agent, user-editable). The daemon consumes the secret (single use, constant-time compare, failure delay like token auth), creates a device record, and returns a per-device token. The page stores it in `localStorage` and uses it for all later requests and the WebSocket.
- **No extra confirm step.** Scanning the QR shown on your own screen is the out-of-band proof (same trust as the pairing code in T161), so no 6-digit confirmation and no SPAKE2 in the browser. The TUI shows a toast when a device pairs.
- **Device records.** Store alongside peers (T165 store) as kind `web-device`: name, created/last-seen time, token hash only (never the plaintext). Listed in `ertangle web devices` and the TUI host/peer manager; `ertangle web revoke <name|id>` invalidates it immediately (open WebSockets are closed).
- **Master token.** Still accepted by the Web server for backward compatibility and local use, but no UI surface shows it any more. New config `[web].accept_master_token` (default `true`) lets it be turned off.
- **Pairing grants full control**, matching `[cross_host].pair_full_control` semantics for personal use.
- Never log or print the pairing secret or any token (see T172); tests use fake values.

## Acceptance criteria

- Tests: secret is single-use and expires; wrong/expired secret is rejected with delay; device token authenticates HTTP and WebSocket; revoke closes access; stored record holds only a hash; QR/copy output no longer contains the master token; `accept_master_token = false` rejects the master token.
- Web page handles the `#pair=` fragment, clears it from the address bar after exchange, and falls back to an error message when the secret is invalid.
- i18n, docs (README{,.zh-TW}, docs/CLI*, docs/CONFIG*, docs/TUI-GUIDE*), CHANGELOG; `make pre-commit` passes.
