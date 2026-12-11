# Submitting Lanepull to Winget

These manifests follow the Windows Package Manager (`winget`) v1.6.0 schema and are ready to submit to [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs).

## Local validation

```powershell
winget validate --manifest packaging\winget
```

## Submitting a PR to `microsoft/winget-pkgs`

1. Fork `microsoft/winget-pkgs` and clone it locally (or use `wingetcreate submit`).
2. Copy the three `.yaml` files into:
   ```text
   manifests/l/Lanepull/Lanepull/1.0.0/
   ```
3. Open a pull request against `microsoft/winget-pkgs` (`New package: Lanepull.Lanepull version 1.0.0`).

Once merged, anyone on Windows 10/11 can install Lanepull with:

```powershell
winget install Lanepull.Lanepull
```
