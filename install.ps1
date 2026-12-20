# Tests and builds EnhancedCam and puts EnhancedCam.dll into Vodka\mods. Refuses while the
# game runs with the mod already loaded (the DLL is locked then; the mod is only loaded when
# the game starts). EnhancedCam.ini in Vodka\mods is kept; when it is missing it is written
# with the default steps (0.5x to 10x).
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$mods = Join-Path (Split-Path -Parent (Split-Path -Parent $here)) 'Vodka\mods'

if ((Get-Process vodka -ErrorAction SilentlyContinue) -and (Test-Path (Join-Path $mods 'EnhancedCam.dll'))) {
    Write-Host 'The game (vodka.exe) is running with the mod loaded. Close it first, then run this again.'
    exit 1
}

Push-Location $here
try {
    cargo test --release
    if ($LASTEXITCODE -ne 0) { throw 'the tests failed' }
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'the build failed' }
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Force $mods | Out-Null
Copy-Item (Join-Path $here 'target\release\EnhancedCam.dll') (Join-Path $mods 'EnhancedCam.dll') -Force
$ini = Join-Path $mods 'EnhancedCam.ini'
if (-not (Test-Path $ini)) {
    $env:ENHANCEDCAM_INI = $ini
    Push-Location $here
    try { cargo test --release -- --ignored write_default_ini | Out-Null } finally { Pop-Location }
    Remove-Item Env:ENHANCEDCAM_INI
}
Write-Host "Installed: $(Join-Path $mods 'EnhancedCam.dll')"
