# Bring SolidCraft-Touch up to date with the official SolidCraft and rebuild the portable app.
#
#   powershell -ExecutionPolicy Bypass -File touch\sync-upstream.ps1
#
# 1. Fetches the official main branch (remote `origin`) and merges it into touch-upstream-port.
#    A merge conflict stops here: the touch work then needs a hand (ask Claude to resolve it).
# 2. Runs the pen and touch modeling tests.
# 3. Builds the desktop app and copies it to C:\Users\<you>\SolidCraft-Touch\SolidCraft-touch.exe.
# 4. Pushes the merged branch to your fork (remote `touch`). Never to `origin`.

param(
    [string]$Branch = "touch-upstream-port",
    [string]$Out = (Join-Path $env:USERPROFILE "SolidCraft-Touch"),
    [switch]$NoPush
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Invoke-Step([string]$What, [scriptblock]$Run) {
    Write-Host "== $What" -ForegroundColor Cyan
    & $Run
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit code $LASTEXITCODE)" }
}

$dirty = git status --porcelain --untracked-files=no
if ($dirty) { throw "There are uncommitted changes; commit or stash them first:`n$dirty" }

Invoke-Step "Switch to $Branch" { git checkout $Branch }
Invoke-Step "Fetch the official SolidCraft" { git fetch origin main }
Invoke-Step "Merge it into $Branch" { git merge --no-edit origin/main }
Invoke-Step "Pen and touch modeling tests" { cargo test -p solidcraft-ui-egui --lib -- touch_modeling }
Invoke-Step "Build the app" { cargo build -p solidcraft }

New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item (Join-Path $repo "target\debug\solidcraft.exe") (Join-Path $Out "SolidCraft-touch.exe") -Force
Write-Host "Updated $(Join-Path $Out 'SolidCraft-touch.exe')" -ForegroundColor Green

if (-not $NoPush) {
    Invoke-Step "Push $Branch to your fork" { git push touch $Branch }
}
