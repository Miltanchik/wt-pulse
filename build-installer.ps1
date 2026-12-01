$ErrorActionPreference = "Stop"
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:LOCALAPPDATA\Programs\NSIS;C:\Program Files (x86)\NSIS;C:\Program Files\NSIS;$env:Path"

Set-Location $PSScriptRoot
$cargoToml = Get-Content -Raw "$PSScriptRoot\Cargo.toml"
$appVersion = if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') { $Matches[1] } else { "1.1.0" }

Write-Host "[1/3] Running unit tests..." -ForegroundColor Cyan
cargo test

Write-Host "[2/3] Building optimized static release binary (LTO + strip + crt-static)..." -ForegroundColor Cyan
cargo build --release

New-Item -ItemType Directory -Force -Path "$PSScriptRoot\dist" | Out-Null

Write-Host "[3/3] Packaging 1-Click NSIS installer (v$appVersion)..." -ForegroundColor Cyan
makensis.exe /INPUTCHARSET UTF8 "/DAPP_VERSION=$appVersion" "$PSScriptRoot\installer\wt_pulse_setup.nsi"
Copy-Item "$PSScriptRoot\target\x86_64-pc-windows-msvc\release\wt-pulse.exe" "$PSScriptRoot\dist\wt-pulse.exe" -Force

Get-Item "$PSScriptRoot\target\x86_64-pc-windows-msvc\release\wt-pulse.exe", "$PSScriptRoot\dist\WT-Pulse-Setup.exe" |
    Select-Object FullName, @{Name="SizeMB";Expression={[Math]::Round($_.Length / 1MB, 2)}}
