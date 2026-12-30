# Run locally with -WhatIf to preview. Never recurse into the install path.
[CmdletBinding(SupportsShouldProcess = $true)]
param([switch] $RemoveUserFiles)
$ErrorActionPreference = 'Stop'

$defaultDir = Join-Path $env:LOCALAPPDATA 'Programs\HoverDict'
$dir = if ($env:HOVERDICT_INSTALL_DIR) { $env:HOVERDICT_INSTALL_DIR } else { $defaultDir }
if ($dir -notmatch '^[A-Za-z]:[\\/]') { throw 'Use an absolute local installation path.' }
$dir = [IO.Path]::GetFullPath($dir)
if ($dir -eq [IO.Path]::GetPathRoot($dir)) { throw 'Refusing drive root.' }
$exe = Join-Path $dir 'hoverdict.exe'
$receipt = Join-Path $dir '.hoverdict-installed'
$shortcut = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\HoverDict.lnk'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$files = @()
$ownsLink = $false
if (Test-Path -LiteralPath $shortcut -PathType Leaf) {
    $shell = New-Object -ComObject WScript.Shell
    $ownsLink = $shell.CreateShortcut($shortcut).TargetPath -eq $exe
}
$recorded = (Test-Path -LiteralPath $receipt -PathType Leaf) -and
    ((Get-Content -LiteralPath $receipt -Raw).Trim() -eq $exe)
if ($dir -ne $defaultDir -and !$recorded -and !$ownsLink) {
    throw "Cannot verify custom installation: $exe"
}
foreach ($proc in @(Get-Process -Name hoverdict -ErrorAction SilentlyContinue)) {
    if (($proc.Path -eq $exe -or $RemoveUserFiles) -and !$WhatIfPreference -and !$proc.WaitForExit(1500)) {
        throw 'Exit HoverDict from the tray before uninstalling.'
    }
}
$files += $exe
if ($ownsLink) { $files += $shortcut }
if ($RemoveUserFiles) {
    $data = Join-Path $env:APPDATA 'HoverDict'
    foreach ($name in 'config.json','history.json','vocab.json') {
        $files += Join-Path $data $name
    }
}
if ($recorded) { $files += $receipt }
foreach ($path in $files) {
    if (!(Test-Path -LiteralPath $path)) { continue }
    $item = Get-Item -LiteralPath $path -Force
    if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing directory or link: $path"
    }
    if ($PSCmdlet.ShouldProcess($path, 'Remove file')) {
        Remove-Item -LiteralPath $path -Force -ErrorAction Stop
    }
}
if (Test-Path -LiteralPath $run) {
    $value = (Get-ItemProperty -LiteralPath $run).HoverDict
    if ($value -in @(('"'+$exe+'"'), ('"'+$exe+'" --hidden')) -and
        $PSCmdlet.ShouldProcess($exe, 'Remove matching autostart entry')) {
        Remove-ItemProperty -LiteralPath $run -Name HoverDict -ErrorAction Stop
    }
}
if (!$WhatIfPreference) { Write-Host 'Finished. Caches, models and backups were retained.' }
