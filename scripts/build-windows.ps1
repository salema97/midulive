# Build Midulive for Windows (MSVC) and stage the portable package.
# Output: target\package\Midulive\ (exe + LICENSE/NOTICE/README) and
#         target\package\Midulive-windows.zip
# Requires: Rust MSVC toolchain + Windows SDK (fxc.exe for GPUI shaders in
# release builds). From WSL/Linux the same build runs with Docker xwin
# (see docs/WINDOWS-PORT.md); this script is the native-Windows path,
# following the pattern of omnibar-app's scripts/build-windows.ps1.
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

cargo build --release --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$stage = "target\package\Midulive"
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item "target\x86_64-pc-windows-msvc\release\midulive.exe" "$stage\Midulive.exe" -Force
Copy-Item "LICENSE" "$stage\LICENSE.txt" -Force
Copy-Item "NOTICE.md" "$stage\NOTICE.txt" -Force
Copy-Item "README.md" "$stage\README.txt" -Force

$zip = "target\package\Midulive-windows.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $stage -DestinationPath $zip
Write-Output "portable package: $zip"
Write-Output "installer (optional): compile packaging\midulive.iss with Inno Setup (ISCC.exe)"
