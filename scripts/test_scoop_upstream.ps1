$ErrorActionPreference = 'Stop'

$testRoot = Join-Path $env:RUNNER_TEMP "tyut-scoop-upstream-$PID"
$scoopRoot = Join-Path $testRoot 'scoop'
$configHome = Join-Path $testRoot 'config'
$webRoot = Join-Path $testRoot 'web'
$null = New-Item -ItemType Directory -Force -Path $webRoot
$null = New-Item -ItemType Directory -Force -Path (Join-Path $webRoot 'stable')

$env:SCOOP = $scoopRoot
$env:XDG_CONFIG_HOME = $configHome
$env:CI = 'true'

$server = $null

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Content
    )
    [System.IO.File]::WriteAllText(
        $Path,
        $Content,
        [System.Text.UTF8Encoding]::new($false)
    )
}

function New-FixtureArchive {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][string]$Version
    )
    $payload = Join-Path $testRoot "$Name-$Version"
    $null = New-Item -ItemType Directory -Force -Path $payload
    Write-Utf8NoBom -Path (Join-Path $payload 'payload.txt') -Content "$Name $Version"
    $archive = Join-Path $webRoot "$Name-$Version.zip"
    Compress-Archive -Path (Join-Path $payload '*') -DestinationPath $archive -Force
    return $archive
}

function Write-FixtureManifest {
    param(
        [Parameter(Mandatory = $true)][string]$ManifestPath,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$ArchivePath,
        [Parameter(Mandatory = $true)][int]$Port
    )
    $hash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $archiveName = [System.IO.Path]::GetFileName($ArchivePath)
    $manifest = [ordered]@{
        version = $Version
        description = 'Temporary Scoop upstream compatibility fixture'
        homepage = 'https://github.com/NoRegret-L/tyut-keepalive'
        license = 'MIT'
        url = "http://127.0.0.1:$Port/$archiveName"
        hash = $hash
    }
    Write-Utf8NoBom -Path $ManifestPath -Content ($manifest | ConvertTo-Json -Depth 8)
}

function Invoke-ScoopCommand {
    param([Parameter(Mandatory = $true)][string[]]$ScoopArguments)
    & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $script:ScoopScript @ScoopArguments
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "Scoop command failed ($exitCode): scoop $($ScoopArguments -join ' ')"
    }
}

function Set-ScoopLastUpdateStale {
    $configPath = Join-Path $env:XDG_CONFIG_HOME 'scoop\config.json'
    $config = if (Test-Path -LiteralPath $configPath) {
        [System.IO.File]::ReadAllText($configPath) | ConvertFrom-Json
    } else {
        [pscustomobject]@{}
    }
    # Four hours exceeds Scoop upstream's three-hour Core update threshold.
    $config | Add-Member -MemberType NoteProperty -Name 'last_update' -Value ([DateTime]::Now.AddHours(-4).ToString('o')) -Force
    $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $configPath)
    Write-Utf8NoBom -Path $configPath -Content ($config | ConvertTo-Json -Depth 16)
}

function Invoke-IsolatedScoopAppUpdate {
    $configPath = Join-Path $env:XDG_CONFIG_HOME 'scoop\config.json'
    $configBackup = if (Test-Path -LiteralPath $configPath) {
        [System.IO.File]::ReadAllBytes($configPath)
    } else {
        $null
    }
    $originalPath = $env:PATH
    $env:PATH = (($originalPath -split ';' | Where-Object { $_ -notmatch '(?i)\\Git\\' }) -join ';')

    try {
        if (Get-Command git -ErrorAction SilentlyContinue) {
            throw 'Git is still available on PATH during the isolated app update test.'
        }
        $config = if ($null -ne $configBackup) {
            [System.IO.File]::ReadAllText($configPath) | ConvertFrom-Json
        } else {
            [pscustomobject]@{}
        }
        $config | Add-Member -MemberType NoteProperty -Name 'last_update' -Value ([DateTime]::Now.ToString('o')) -Force
        $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $configPath)
        Write-Utf8NoBom -Path $configPath -Content ($config | ConvertTo-Json -Depth 16)
        Invoke-ScoopCommand -ScoopArguments @('update', 'tyut-keepalive')
    } finally {
        if ($null -ne $configBackup) {
            [System.IO.File]::WriteAllBytes($configPath, $configBackup)
        } elseif (Test-Path -LiteralPath $configPath) {
            Remove-Item -LiteralPath $configPath -Force
        }
        $env:PATH = $originalPath
    }

    if ($null -ne $configBackup) {
        $restored = [System.IO.File]::ReadAllBytes($configPath)
        if ([Convert]::ToBase64String($restored) -ne [Convert]::ToBase64String($configBackup)) {
            throw 'Scoop config was not restored byte-for-byte after the app update.'
        }
    }
}

function Get-InstalledManifest {
    param([Parameter(Mandatory = $true)][string]$AppName)
    $path = Join-Path $env:SCOOP "apps\$AppName\current\scoop-manifest.json"
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Scoop did not create expected metadata file: $path"
    }
    return [System.IO.File]::ReadAllText($path) | ConvertFrom-Json
}

function Get-InstallInfo {
    param([Parameter(Mandatory = $true)][string]$AppName)
    $path = Join-Path $env:SCOOP "apps\$AppName\current\scoop-install.json"
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Scoop did not create expected install metadata file: $path"
    }
    return [System.IO.File]::ReadAllText($path) | ConvertFrom-Json
}

try {
    $archives = @{
        tyutV1 = New-FixtureArchive -Name 'tyut-keepalive' -Version '1.0.0'
        tyutV2 = New-FixtureArchive -Name 'tyut-keepalive' -Version '2.0.0'
        tyutV3 = New-FixtureArchive -Name 'tyut-keepalive' -Version '3.0.0'
        otherV1 = New-FixtureArchive -Name 'other-fixture' -Version '1.0.0'
        otherV2 = New-FixtureArchive -Name 'other-fixture' -Version '2.0.0'
    }

    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()

    $manifestPath = Join-Path $webRoot 'tyut-keepalive.json'
    $otherManifestPath = Join-Path $webRoot 'other-fixture.json'
    $stableManifestPath = Join-Path $webRoot 'stable\tyut-keepalive.json'
    $manifestUrl = "http://127.0.0.1:$port/tyut-keepalive.json"
    $otherManifestUrl = "http://127.0.0.1:$port/other-fixture.json"
    $stableManifestUrl = "http://127.0.0.1:$port/stable/tyut-keepalive.json"

    Write-FixtureManifest -ManifestPath $manifestPath -Version '1.0.0' -ArchivePath $archives.tyutV1 -Port $port
    Write-FixtureManifest -ManifestPath $otherManifestPath -Version '1.0.0' -ArchivePath $archives.otherV1 -Port $port

    $server = Start-Process -FilePath 'python' -ArgumentList @('-m', 'http.server', "$port", '--bind', '127.0.0.1') -WorkingDirectory $webRoot -PassThru -WindowStyle Hidden

    $serverReady = $false
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        try {
            $client = [System.Net.Sockets.TcpClient]::new()
            $client.Connect('127.0.0.1', $port)
            $client.Dispose()
            $serverReady = $true
            break
        } catch {
            Start-Sleep -Milliseconds 100
        }
    }
    if (-not $serverReady) {
        throw "Local fixture HTTP server did not start on port $port."
    }

    Write-Host 'Installing official upstream Scoop into an isolated temporary root...'
    Invoke-RestMethod -Uri 'https://get.scoop.sh' | Invoke-Expression
    $script:ScoopScript = Join-Path $env:SCOOP 'shims\scoop.ps1'
    if (-not (Test-Path -LiteralPath $script:ScoopScript)) {
        throw "Scoop installer did not create the expected shim: $script:ScoopScript"
    }

    Invoke-ScoopCommand -ScoopArguments @('install', $manifestUrl)
    Invoke-ScoopCommand -ScoopArguments @('install', $otherManifestUrl)

    $installInfo = Get-InstallInfo -AppName 'tyut-keepalive'
    if ($installInfo.url -ne $manifestUrl) {
        throw "Scoop did not persist the URL manifest source. Expected '$manifestUrl', got '$($installInfo.url)'."
    }
    if ([string]::IsNullOrWhiteSpace([string]$installInfo.architecture)) {
        throw 'Scoop install metadata is missing the architecture field.'
    }
    if ((Get-InstalledManifest -AppName 'tyut-keepalive').version -ne '1.0.0') {
        throw 'Scoop did not install the initial fixture version.'
    }

    Write-FixtureManifest -ManifestPath $manifestPath -Version '2.0.0' -ArchivePath $archives.tyutV2 -Port $port
    Write-FixtureManifest -ManifestPath $otherManifestPath -Version '2.0.0' -ArchivePath $archives.otherV2 -Port $port

    Write-Host 'Updating only tyut-keepalive from its recorded URL manifest, with Git unavailable...'
    Set-ScoopLastUpdateStale
    Invoke-IsolatedScoopAppUpdate
    if ((Get-InstalledManifest -AppName 'tyut-keepalive').version -ne '2.0.0') {
        throw 'scoop update tyut-keepalive did not install version 2.0.0.'
    }
    if ((Get-InstalledManifest -AppName 'other-fixture').version -ne '1.0.0') {
        throw 'Updating tyut-keepalive unexpectedly updated another installed Scoop app.'
    }
    if ((Get-InstallInfo -AppName 'tyut-keepalive').url -ne $manifestUrl) {
        throw 'Scoop did not retain the URL manifest source after updating.'
    }

    Write-FixtureManifest -ManifestPath $stableManifestPath -Version '3.0.0' -ArchivePath $archives.tyutV3 -Port $port
    $appRoot = Join-Path $env:SCOOP 'apps\tyut-keepalive'
    $oldVersionInfoPath = Join-Path $appRoot '1.0.0\scoop-install.json'
    if (-not (Test-Path -LiteralPath $oldVersionInfoPath)) {
        throw 'Scoop did not retain the previous version install metadata for reset.'
    }
    $oldVersionInfo = [System.IO.File]::ReadAllText($oldVersionInfoPath) | ConvertFrom-Json
    $oldVersionInfo.url = $stableManifestUrl
    Write-Utf8NoBom -Path $oldVersionInfoPath -Content ($oldVersionInfo | ConvertTo-Json -Depth 8)

    $currentInfoPath = Join-Path $appRoot 'current\scoop-install.json'
    $currentInfo = [System.IO.File]::ReadAllText($currentInfoPath) | ConvertFrom-Json
    $currentInfo.url = $stableManifestUrl
    Write-Utf8NoBom -Path $currentInfoPath -Content ($currentInfo | ConvertTo-Json -Depth 8)

    Write-Host 'Checking retained previous-version reset and restored stable manifest URL...'
    Invoke-ScoopCommand -ScoopArguments @('reset', 'tyut-keepalive@1.0.0')
    if ((Get-InstalledManifest -AppName 'tyut-keepalive').version -ne '1.0.0') {
        throw 'scoop reset did not restore the previous version.'
    }

    Set-ScoopLastUpdateStale
    Invoke-IsolatedScoopAppUpdate
    if ((Get-InstalledManifest -AppName 'tyut-keepalive').version -ne '3.0.0') {
        throw 'The restored stable manifest URL did not support the next Scoop update.'
    }
    if ((Get-InstallInfo -AppName 'tyut-keepalive').url -ne $stableManifestUrl) {
        throw 'Scoop did not preserve the stable manifest URL after the next update.'
    }
    if ((Get-InstalledManifest -AppName 'other-fixture').version -ne '1.0.0') {
        throw 'A second app changed during the targeted update sequence.'
    }

    Write-Host 'Checking Scoop running-process skip detection...'
    $configPath = Join-Path $env:XDG_CONFIG_HOME 'scoop\config.json'
    $config = [System.IO.File]::ReadAllText($configPath) | ConvertFrom-Json
    $config | Add-Member -MemberType NoteProperty -Name 'last_update' -Value ([DateTime]::Now.ToString('o')) -Force
    Write-Utf8NoBom -Path $configPath -Content ($config | ConvertTo-Json -Depth 16)
    $blockingExe = Join-Path $appRoot '3.0.0\tyut-keepalive-cli.exe'
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\ping.exe') -Destination $blockingExe -Force
    $blocker = Start-Process -FilePath $blockingExe -ArgumentList '-n', '40', '127.0.0.1' -PassThru -WindowStyle Hidden
    try {
        Write-FixtureManifest -ManifestPath $stableManifestPath -Version '4.0.0' -ArchivePath $archives.tyutV3 -Port $port
        $skipOutput = & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $script:ScoopScript update tyut-keepalive 2>&1 | Out-String
        $skipExitCode = $LASTEXITCODE
        if ($skipExitCode -ne 0) {
            throw "Scoop returned $skipExitCode instead of a silent skip while an app process was running: $skipOutput"
        }
        if ($skipOutput -notmatch 'Running process detected, skip updating') {
            throw "Expected Scoop to skip updating while an app process is running; got: $skipOutput"
        }
        if ((Get-InstalledManifest -AppName 'tyut-keepalive').version -ne '3.0.0') {
            throw 'Scoop changed the installed version despite detecting a running process.'
        }
    } finally {
        if (-not $blocker.HasExited) { Stop-Process -Id $blocker.Id -Force }
        Remove-Item -LiteralPath $blockingExe -Force -ErrorAction SilentlyContinue
    }

    Write-Host 'Scoop upstream install metadata, URL updates, targeted update, reset, running-process check and config restoration passed.'
} finally {
    if ($null -ne $server -and -not $server.HasExited) {
        Stop-Process -Id $server.Id -Force
    }
}
