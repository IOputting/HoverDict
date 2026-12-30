# One-click prebuilt installer for HoverDict (Windows x86_64)
# Usage: irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.ps1 | iex
$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Repo = "IOputting/HoverDict"
$Asset = "HoverDict-windows-x86_64.zip"
$InstallDir = if ($env:HOVERDICT_INSTALL_DIR) { $env:HOVERDICT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\HoverDict" }
$BinPath = Join-Path $InstallDir "hoverdict.exe"
$Version = $env:HOVERDICT_VERSION

if (-not $Version) {
    Write-Host "Checking latest HoverDict release..."
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "HoverDict-Installer" }
    $Version = $release.tag_name
    if (-not $Version) {
        throw "Failed to fetch latest release version from GitHub."
    }
}

$DownloadUrl = "https://github.com/$Repo/releases/download/$Version/$Asset"
$TmpDir = Join-Path $env:TEMP ("hd_install_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ZipPath = Join-Path $TmpDir $Asset
    Write-Host "Downloading HoverDict $Version ($Asset)..."
    Invoke-WebRequest -Uri $DownloadUrl -OutFile $ZipPath -UseBasicParsing

    # Verify SHA-256 against SHA256SUMS.txt
    $SumUrl = "https://github.com/$Repo/releases/download/$Version/SHA256SUMS.txt"
    $SumPath = Join-Path $TmpDir "SHA256SUMS.txt"
    Write-Host "Verifying SHA-256 checksum..."
    Invoke-WebRequest -Uri $SumUrl -OutFile $SumPath -UseBasicParsing
    $ExpectedLine = Get-Content -LiteralPath $SumPath | Where-Object { $_ -match [regex]::Escape($Asset) } | Select-Object -First 1
    if (-not $ExpectedLine) {
        throw "SHA-256 entry for $Asset not found in SHA256SUMS.txt."
    }
    $ExpectedHash = ($ExpectedLine.Trim() -split '\s+')[0].ToLowerInvariant()
    $ActualHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 checksum mismatch! Expected $ExpectedHash, got $ActualHash."
    }

    $ExtractDir = Join-Path $TmpDir "extracted"
    Write-Host "Extracting..."
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $ExtractDir -Force

    $SrcBin = Join-Path $ExtractDir "hoverdict.exe"
    if (-not (Test-Path -LiteralPath $SrcBin)) {
        $SrcBin = Join-Path $ExtractDir "HoverDict\hoverdict.exe"
    }
    if (-not (Test-Path -LiteralPath $SrcBin)) {
        throw "hoverdict.exe not found in release archive."
    }

    # Do not send a global IPC quit or force-kill a different portable copy.
    if ($InstallDir -notmatch '^[A-Za-z]:[\\/]') { throw "Use an absolute local installation path." }
    $InstallDir = [IO.Path]::GetFullPath($InstallDir)
    if ($InstallDir -eq [IO.Path]::GetPathRoot($InstallDir)) { throw "Refusing drive root." }
    $BinPath = Join-Path $InstallDir "hoverdict.exe"
    foreach ($proc in @(Get-Process -Name hoverdict -ErrorAction SilentlyContinue)) {
        if ($proc.Path -eq $BinPath -and -not $proc.WaitForExit(1500)) {
            throw "Exit HoverDict from the tray before installing: $BinPath"
        }
    }

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Copy-Item -LiteralPath $SrcBin -Destination $BinPath -Force
    Set-Content -LiteralPath (Join-Path $InstallDir '.hoverdict-installed') -Value $BinPath -Encoding UTF8 -ErrorAction Stop

    # Create Start Menu shortcut
    $StartMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
    $ShortcutPath = Join-Path $StartMenu "HoverDict.lnk"
    $WshShell = New-Object -ComObject WScript.Shell
    $Shortcut = $WshShell.CreateShortcut($ShortcutPath)
    $Shortcut.TargetPath = $BinPath
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Description = "HoverDict"
    $Shortcut.Save()

    Write-Host ""
    Write-Host "Installed HoverDict $Version to: $BinPath"
    Write-Host "Start Menu shortcut created: $ShortcutPath"
    Write-Host "Launching HoverDict..."
    Start-Process -FilePath $BinPath
} finally {
    Remove-Item -LiteralPath $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
