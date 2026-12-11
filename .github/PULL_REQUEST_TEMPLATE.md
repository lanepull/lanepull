## Summary

<!-- Briefly describe what this PR changes and why. -->

Closes #

## Type of change

- [ ] Bug fix (`fix/*`)
- [ ] New feature (`feat/*`)
- [ ] Documentation (`docs/*`)
- [ ] Refactor / chore (`refactor/*`, `chore/*`)

## Verification

- [ ] `cargo test --workspace` passes locally
- [ ] `cargo check --workspace` passes with zero warnings (`RUSTFLAGS="-D warnings"`)
- [ ] Checked impact on binary size, idle RAM, and idle CPU (no new polling timers)
- [ ] Preserved security invariants if touching RPC, URLs, paths, or extension code
- [ ] PR targets the `develop` branch (not `main`)
