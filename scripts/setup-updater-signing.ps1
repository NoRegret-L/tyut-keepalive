# SPDX-License-Identifier: MPL-2.0
# Run locally in PowerShell 7, not CI. Never print or commit private material.
$ErrorActionPreference = 'Stop'
$repo = 'NoRegret-L/tyut-keepalive'
$root = Split-Path -Parent $PSScriptRoot
function Check-Exit([string]$Action) {
    if ($LASTEXITCODE -ne 0) { throw "$Action failed ($LASTEXITCODE)" }
}
function Set-SecretFromFile([string]$Name, [string]$Path) {
    $p = Start-Process -FilePath (Get-Command gh).Source -ArgumentList @('secret','set',$Name,'--repo',$repo) -RedirectStandardInput $Path -NoNewWindow -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Secret upload failed: $Name" }
}
gh auth switch --hostname github.com --user NoRegret-L
Check-Exit 'Select account'
$account = gh api user --jq .login
Check-Exit 'Check account'
if ($account -cne 'NoRegret-L') { throw 'Wrong GitHub account' }
$existing = gh secret list --repo $repo --json name --jq '.[].name'
Check-Exit 'List secret names'
if ($existing -contains 'TAURI_SIGNING_PRIVATE_KEY' -or $existing -contains 'TAURI_SIGNING_PRIVATE_KEY_PASSWORD') {
    throw 'Signing Secrets already exist. Do not rotate or overwrite them automatically.'
}
$primary = Join-Path $HOME '.tauri\tyut-keepalive-signing'
$backup = Join-Path $env:LOCALAPPDATA 'TYUT-Keepalive\signing-backup'
$key = Join-Path $primary 'updater.key'
$backupKey = Join-Path $backup 'updater.key'
foreach ($p in @($key, "$key.pub", $backupKey, "$backupKey.pub")) {
    if (Test-Path -LiteralPath $p) { throw "Existing key found: $p. Do not overwrite." }
}
New-Item -ItemType Directory -Force $primary,$backup | Out-Null
Push-Location $root
try {
    npm ci
    Check-Exit 'Install locked Tauri CLI'
    Write-Host 'Choose a nonempty strong password and save it in your password manager. Do not send it to anyone.'
    npm run tauri -- signer generate -w "$key"
    Check-Exit 'Generate key'
    if (!(Test-Path -LiteralPath $key) -or !(Test-Path -LiteralPath "$key.pub")) { throw 'Key generation did not produce both files' }
    Copy-Item -LiteralPath $key -Destination $backupKey
    Copy-Item -LiteralPath "$key.pub" -Destination "$backupKey.pub"
    if ((Get-FileHash -LiteralPath $key).Hash -ne (Get-FileHash -LiteralPath $backupKey).Hash -or (Get-FileHash -LiteralPath "$key.pub").Hash -ne (Get-FileHash -LiteralPath "$backupKey.pub").Hash) { throw 'Backup verification failed' }
    Write-Host "Verified local backup: $backup"
    Set-SecretFromFile 'TAURI_SIGNING_PRIVATE_KEY' $key
    Write-Host 'Enter the SAME nonempty password used during key generation at the GitHub CLI prompt.'
    gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD --repo $repo
    Check-Exit 'Upload password secret'
    gh secret list --repo $repo
    Check-Exit 'List secret names'
    Write-Host 'Public key only (safe to share for the updater configuration):'
    Get-Content -LiteralPath "$key.pub" -Raw
} finally {
    Pop-Location
}
