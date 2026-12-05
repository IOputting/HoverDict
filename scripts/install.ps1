# One-click prebuilt installer for HoverDict (Windows x86_64)
# Usage: irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.ps1 | iex
$ErrorActionPreference = "Stop"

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

    # Stop any running HoverDict process before replacing
    Get-Process -Name "hoverdict" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 400

    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Copy-Item -LiteralPath $SrcBin -Destination $BinPath -Force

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
