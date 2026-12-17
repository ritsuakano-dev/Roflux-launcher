# Roflux

A fast, good-looking Roblox account manager and launcher for Windows, written in Rust with [Slint](https://slint.dev).

## Features
- Add accounts by `.ROBLOSECURITY` cookie (encrypted with Windows DPAPI, stored in `%APPDATA%\Roflux`)
- One-click launch into a **Place ID**, optionally a specific **Job ID** (server)
- **Auto-rejoin** after a kick, AFK disconnect or crash
- **Multi-instance**: run several Roblox clients on one PC
- Detects Roblox (including Fishstrap/Bloxstrap) and installs it if missing
- Settings: check interval, rejoin delay, max attempts, session checks, and more

## Build
Requires Rust (stable) and the MSVC build tools.

```
cargo run --release
```

## Notes
Never share your `.ROBLOSECURITY` cookie. Roflux only sends it to roblox.com.
