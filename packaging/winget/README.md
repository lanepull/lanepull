# Submitting Lanepull to Winget

These manifests follow the Windows Package Manager (`winget`) v1.6.0 schema and mirror the `microsoft/winget-pkgs` directory structure.

## Local validation

```powershell
winget validate --manifest packaging\winget\manifests\l\Lanepull\Lanepull\1.0.0
```

## Submitting a PR to `microsoft/winget-pkgs`

1. Fork `microsoft/winget-pkgs` and clone it locally (or use `wingetcreate submit`).
2. Copy `packaging\winget\manifests\l\Lanepull\Lanepull\1.0.0\` into the same path inside your `winget-pkgs` fork.
3. Open a pull request against `microsoft/winget-pkgs` (`New package: Lanepull.Lanepull version 1.0.0`).

Once merged, anyone on Windows 10/11 can install Lanepull with:

```powershell
winget install Lanepull.Lanepull
```
