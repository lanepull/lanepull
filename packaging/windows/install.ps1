# Lanepull Windows Per-User Installer (Zero-Data-Loss Upgrade from DManager)
# Installs Lanepull Native Edition into %LOCALAPPDATA%\Programs\Lanepull,
# migrates any legacy %LOCALAPPDATA%\DManager\dmanager.db cleanly via WAL checkpoint,
# creates crisp multi-res icon + Start Menu/Desktop shortcuts, cleans up legacy DManager shortcuts,
# registers in Windows Installed Apps, and pre-pairs the Chrome/Edge browser extension.

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = (Resolve-Path (Join-Path $scriptDir "..\..")).Path
$srcExe = Join-Path $repoRoot "target\release\lanepull.exe"
$srcExt = Join-Path $repoRoot "extensions\chromium"
$iconDir = Join-Path $srcExt "icons"

if (-not (Test-Path $srcExe)) {
    throw "Release binary not found at $srcExe. Run 'cargo build --release -p lanepull-desktop' from the repo root first."
}

$installDir = Join-Path $env:LOCALAPPDATA "Programs\Lanepull"
$legacyInstallDir = Join-Path $env:LOCALAPPDATA "Programs\DManager"
$extInstallDir = Join-Path $installDir "extension"
$destExe = Join-Path $installDir "lanepull.exe"
$destIco = Join-Path $installDir "lanepull.ico"

# 1. Gracefully close running Lanepull or legacy DManager processes before replacing files
$procNames = @("lanepull", "lanepull-engine", "dmanager", "dmanager-engine")
$running = Get-Process -Name $procNames -ErrorAction SilentlyContinue
if ($running) {
    foreach ($p in $running) {
        try { [void]$p.CloseMainWindow() } catch {}
    }
    $deadline = (Get-Date).AddSeconds(3)
    while ((Get-Date) -lt $deadline) {
        $still = Get-Process -Name $procNames -ErrorAction SilentlyContinue
        if (-not $still) { break }
        Start-Sleep -Milliseconds 150
    }
    Get-Process -Name $procNames -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}
Get-Process electron -ErrorAction SilentlyContinue | Where-Object { $_.Path -like '*DManager*' -or $_.Path -like '*Lanepull*' } | Stop-Process -Force -ErrorAction SilentlyContinue

# Poll until all handles release
for ($i = 0; $i -lt 20; $i++) {
    if (-not (Get-Process -Name $procNames -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 150
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
New-Item -ItemType Directory -Force -Path $extInstallDir | Out-Null

# 2. Copy native Rust executable
Copy-Item -Path $srcExe -Destination $destExe -Force

# 3. Build a true multi-resolution Vista+ PNG-in-ICO file (16, 32, 48, 128 px)
$iconSpecs = @(
    @{ Size = 16;  Path = (Join-Path $iconDir "icon16.png")  },
    @{ Size = 32;  Path = (Join-Path $iconDir "icon32.png")  },
    @{ Size = 48;  Path = (Join-Path $iconDir "icon48.png")  },
    @{ Size = 128; Path = (Join-Path $iconDir "icon128.png") }
) | Where-Object { Test-Path $_.Path }

if ($iconSpecs.Count -eq 0) {
    throw "No icon PNG assets found in $iconDir"
}

$frames = @()
foreach ($spec in $iconSpecs) {
    $frames += @{ Size = $spec.Size; Bytes = [System.IO.File]::ReadAllBytes($spec.Path) }
}

$icoStream = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($icoStream)
$bw.Write([uint16]0)                 # Reserved
$bw.Write([uint16]1)                 # Type = ICO
$bw.Write([uint16]$frames.Count)     # Image count

$offset = [uint32](6 + 16 * $frames.Count)
foreach ($f in $frames) {
    $dim = if ($f.Size -ge 256) { [byte]0 } else { [byte]$f.Size }
    $bw.Write($dim)                          # Width
    $bw.Write($dim)                          # Height
    $bw.Write([byte]0)                       # Palette colors
    $bw.Write([byte]0)                       # Reserved
    $bw.Write([uint16]1)                     # Color planes
    $bw.Write([uint16]32)                    # Bits per pixel
    $bw.Write([uint32]$f.Bytes.Length)       # Image data size
    $bw.Write([uint32]$offset)               # Offset
    $offset += [uint32]$f.Bytes.Length
}
foreach ($f in $frames) {
    $bw.Write($f.Bytes)
}
$bw.Flush()
[System.IO.File]::WriteAllBytes($destIco, $icoStream.ToArray())
$bw.Dispose()
$icoStream.Dispose()

# 4. Copy browser extension files cleanly (wipe stale files first)
Get-ChildItem -Path $extInstallDir -Force -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -Path "$srcExt\*" -Destination $extInstallDir -Recurse -Force

# 5. Synchronously initialize SQLite DB (WAL-safe migration from DManager -> Lanepull) & pair extension token
$tmpTokenFile = Join-Path $env:TEMP ("lanepull_pair_" + [guid]::NewGuid().ToString("N") + ".tok")
$token = ""
try {
    $initProc = Start-Process -FilePath $destExe -ArgumentList @("--init-db", "--write-token", $tmpTokenFile) -Wait -PassThru -WindowStyle Hidden
    if ($initProc.ExitCode -eq 0 -and (Test-Path $tmpTokenFile)) {
        $token = (Get-Content -Path $tmpTokenFile -Raw -Encoding UTF8).Trim()
    }
} finally {
    if (Test-Path $tmpTokenFile) {
        Remove-Item -Path $tmpTokenFile -Force -ErrorAction SilentlyContinue
    }
}

if ($token -match '^(dm|lp)_[0-9a-f]{48}$') {
    $bgPath = Join-Path $extInstallDir "background.js"
    $bgContent = Get-Content -Path $bgPath -Raw -Encoding UTF8
    $bgContent = $bgContent -replace "token:\s*'[^']*'", "token: '$token'"
    [System.IO.File]::WriteAllText($bgPath, $bgContent, (New-Object System.Text.UTF8Encoding($false)))
    Write-Output "EXTENSION_PREPAIRED=True"
} else {
    Write-Output "EXTENSION_PREPAIRED=False"
}

$startMenuDir = [Environment]::GetFolderPath("Programs")
$desktopDir = [Environment]::GetFolderPath("Desktop")
$startShortcut = Join-Path $startMenuDir "Lanepull.lnk"
$desktopShortcut = Join-Path $desktopDir "Lanepull.lnk"

# 6. Clean up legacy DManager shortcuts, Installed Apps key & PATH entry (keeps %LOCALAPPDATA%\DManager\dmanager.db backup intact!)
Remove-Item -Path (Join-Path $startMenuDir "DManager.lnk") -Force -ErrorAction SilentlyContinue
Remove-Item -Path (Join-Path $desktopDir "DManager.lnk") -Force -ErrorAction SilentlyContinue
Remove-Item -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\DManager" -Recurse -Force -ErrorAction SilentlyContinue

# 7. Write clean uninstaller with safely escaped literal paths
$escInstall = $installDir.Replace("'", "''")
$escStart = $startShortcut.Replace("'", "''")
$escDesktop = $desktopShortcut.Replace("'", "''")
$uninstallScript = @"
`$ErrorActionPreference = 'SilentlyContinue'
Get-Process lanepull, lanepull-engine | Stop-Process -Force
Start-Sleep -Milliseconds 350
Remove-Item -LiteralPath '$escStart' -Force
Remove-Item -LiteralPath '$escDesktop' -Force
Remove-Item -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lanepull' -Recurse -Force
`$curPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (`$curPath) {
    `$parts = `$curPath -split ';' | Where-Object { `$_ -and (`$_.TrimEnd('\') -ine '$escInstall'.TrimEnd('\')) }
    [Environment]::SetEnvironmentVariable('Path', (`$parts -join ';'), 'User')
}
Start-Process powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', "Start-Sleep 1; Remove-Item -LiteralPath '$escInstall' -Recurse -Force"
"@
$uninstallPath = Join-Path $installDir "uninstall.ps1"
[System.IO.File]::WriteAllText($uninstallPath, $uninstallScript, (New-Object System.Text.UTF8Encoding($false)))

# 8. Create Start Menu & Desktop Shortcuts for Lanepull
$wsh = New-Object -ComObject WScript.Shell
foreach ($lnkPath in @($startShortcut, $desktopShortcut)) {
    if (Test-Path (Split-Path -Parent $lnkPath)) {
        $sc = $wsh.CreateShortcut($lnkPath)
        $sc.TargetPath = $destExe
        $sc.WorkingDirectory = $installDir
        $sc.IconLocation = "$destIco,0"
        $sc.Description = "Lanepull — Ultra-Light High-Speed Download Manager"
        $sc.Save()
    }
}

# 9. Update User PATH (remove legacy DManager entry, add Lanepull cleanly)
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$pathParts = @()
if ($userPath) {
    $pathParts = $userPath -split ';' | Where-Object {
        $_ -and ($_.TrimEnd('\') -ine $legacyInstallDir.TrimEnd('\')) -and ($_.TrimEnd('\') -ine $installDir.TrimEnd('\'))
    }
}
$pathParts += $installDir
[Environment]::SetEnvironmentVariable("Path", ($pathParts -join ';'), "User")

# 10. Register Lanepull in Windows Installed Apps (Add/Remove Programs)
$regPath = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Lanepull"
New-Item -Path $regPath -Force | Out-Null
$sizeKB = [int]([math]::Ceiling((Get-Item $destExe).Length / 1KB))
Set-ItemProperty -Path $regPath -Name "DisplayName" -Value "Lanepull"
Set-ItemProperty -Path $regPath -Name "DisplayVersion" -Value "1.1.0"
Set-ItemProperty -Path $regPath -Name "Publisher" -Value "Lanepull"
Set-ItemProperty -Path $regPath -Name "InstallLocation" -Value $installDir
Set-ItemProperty -Path $regPath -Name "DisplayIcon" -Value $destIco
Set-ItemProperty -Path $regPath -Name "EstimatedSize" -Value $sizeKB -Type DWord
Set-ItemProperty -Path $regPath -Name "NoModify" -Value 1 -Type DWord
Set-ItemProperty -Path $regPath -Name "NoRepair" -Value 1 -Type DWord
Set-ItemProperty -Path $regPath -Name "UninstallString" -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$uninstallPath`""

$migratedDb = Join-Path $env:LOCALAPPDATA "Lanepull\lanepull.db"
Write-Output "INSTALLED_EXE=$destExe"
Write-Output "INSTALLED_ICO=$destIco"
Write-Output "INSTALLED_EXT=$extInstallDir"
Write-Output "MIGRATED_DB_EXISTS=$(Test-Path $migratedDb)"
Write-Output "SHORTCUT_START=$startShortcut"
Write-Output "SHORTCUT_DESKTOP=$desktopShortcut"
