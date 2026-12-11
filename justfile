# Lanepull developer task runner (https://github.com/casey/just)
set windows-shell := ["powershell.exe", "-NoProfile", "-Command"]

default:
    @just --list

# Run all workspace unit & integration tests
test:
    cargo test --workspace

# Check all crates and features with zero warnings
check:
    $env:RUSTFLAGS = "-D warnings"; cargo check --workspace --all-targets
    $env:RUSTFLAGS = "-D warnings"; cargo check -p lanepull-core --features cli

# Format all Rust source files
fmt:
    cargo fmt --all

# Verify formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Lint web & browser extension scripts
lint-web:
    node --check web/serve.mjs
    node --check web/app.js
    node --check extensions/chromium/background.js
    node --check extensions/chromium/popup.js

# Validate Winget manifests
validate-winget:
    winget validate --manifest packaging\winget\manifests\l\Lanepull\Lanepull\1.1.0

# Build optimized Windows executable (target/release/lanepull.exe)
build-release:
    cargo build --release -p lanepull-desktop

# Install locally for the current Windows user
install: build-release
    .\packaging\windows\install.ps1

# Preview the static website on http://127.0.0.1:4173
web:
    node web/serve.mjs
