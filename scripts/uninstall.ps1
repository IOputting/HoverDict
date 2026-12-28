# One-click complete uninstaller for HoverDict (Windows)
# Removes binary, Start Menu shortcut, autostart entry, config files, and all caches.
# Usage: irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.ps1 | iex
$ErrorActionPreference = "SilentlyContinue"

$InstallDir = if ($env:HOVERDICT_INSTALL_DIR) { $env:HOVERDICT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\HoverDict" }

Write-Host "Stopping HoverDict..."
Get-Process -Name "hoverdict" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400

Write-Host "Removing autostart registry entry..."
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "HoverDict" -ErrorAction SilentlyContinue

Write-Host "Removing application files and Start Menu shortcut..."
Remove-Item -LiteralPath (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\HoverDict.lnk") -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Removing config and cache directories..."
Remove-Item -LiteralPath (Join-Path $env:APPDATA "HoverDict") -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $env:LOCALAPPDATA "HoverDict") -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $env:LOCALAPPDATA "io.github.hoverdict") -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $env:LOCALAPPDATA "io.github.hoverdict.linux") -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Removing temporary files..."
Remove-Item -LiteralPath (Join-Path $env:TEMP "hoverdict-tmp") -Recurse -Force -ErrorAction SilentlyContinue
Get-ChildItem -Path $env:TEMP -Filter "hd_update_*" -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
Get-ChildItem -Path $env:TEMP -Filter "hd_install_*" -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

Write-Host ""
Write-Host "HoverDict and all configuration/cache files have been completely removed."
