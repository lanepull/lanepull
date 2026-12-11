# Branching & Release Workflow

We use a lightweight two-branch model (`main` + `develop`) so contributors can submit pull requests cleanly while keeping `main` always stable and release-ready.

## Long-lived branches

| Branch | Purpose | Accepts PRs from |
|---|---|---|
| `main` | Stable production code matching the latest tagged release (`v1.x.y`). Protected against force-push & deletion. | `release/v*` and `hotfix/*` only |
| `develop` | Active integration branch for upcoming features, fixes, and docs. | All contributor PRs (`feat/*`, `fix/*`, `docs/*`, `refactor/*`, `chore/*`) |
| `release/v1.0` | Maintenance branch for `v1.0.x` patch releases without pulling unfinished `develop` changes. | `fix/*` / `hotfix/*` backports |
| `gh-pages` | Static site mirror for project Pages (the primary website is published on `lanepull/lanepull.github.io`). | Maintainer deployment only |

## Short-lived branch naming

Always branch off `develop` (except urgent production hotfixes):

- `feat/<short-topic>` — new user-facing capability (e.g. `feat/firefox-extension`, `feat/f1-shortcuts`)
- `fix/<short-topic>` — bug fix or edge-case handling (e.g. `fix/hls-relative-redirect`)
- `docs/<short-topic>` — documentation or README improvements
- `refactor/<short-topic>` — internal cleanup with no behavior change
- `chore/<short-topic>` — packaging, CI, or tooling updates
- `release/v<major>.<minor>.<patch>` — brief stabilization branch cut from `develop` before merging into `main` and tagging
- `hotfix/<short-topic>` — critical security or crash fix cut from `main`, then merged back into both `main` and `develop`

## Typical contributor workflow

```powershell
# 1. Sync your fork and branch from develop
git fetch origin
git checkout -b feat/my-change origin/develop

# 2. Make focused changes, then run workspace checks
cargo test --workspace
$env:RUSTFLAGS = "-D warnings"; cargo check --workspace

# 3. Push your branch and open a PR targeting `develop`
git push -u origin feat/my-change
```

## Cutting a release (maintainers)

1. Cut `release/v1.1.0` from `develop`, bump `[workspace.package].version` in root `Cargo.toml`, and update `CHANGELOG.md`.
2. Merge `release/v1.1.0` into `main`, tag `v1.1.0`, and push `main` + tag.
3. Merge `main` back into `develop` so version & changelog stay in sync.
