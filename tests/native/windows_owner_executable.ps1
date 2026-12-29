#requires -Version 5.1
# Real source-matched executables. No downloaded Codex or synthetic HTTP
# health server. Only a disposable current-user protected installation root.
param(
    [Parameter(Mandatory=$true)][string]$Bootstrap,
    [Parameter(Mandatory=$true)][string]$Cabinet
)
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
$repo=Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
. (Join-Path $repo 'scripts\install.ps1')
function Check($Condition,[string]$Message) { if (-not $Condition) { throw $Message } }
function Native-Result([string]$Executable,[string[]]$Arguments) {
    $before=$ErrorActionPreference
    $ErrorActionPreference='Continue'
    try {
        $lines=@(& $Executable @Arguments 2>&1)
        $code=$LASTEXITCODE
    } finally { $ErrorActionPreference=$before }
    return @{code=$code;text=($lines -join [Environment]::NewLine)}
}
function Snapshot([string]$Root,[string[]]$Paths) {
    return (($Paths | ForEach-Object {
        (Get-FileHash -LiteralPath (Join-Path $Root $_) -Algorithm SHA256).Hash
    }) -join ':')
}
$Bootstrap=[IO.Path]::GetFullPath($Bootstrap)
$Cabinet=[IO.Path]::GetFullPath($Cabinet)
Assert-X64Exe $Bootstrap
Assert-X64Exe $Cabinet
$install=Join-Path ([Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)) ('agent-herder-ci-'+[Guid]::NewGuid().ToString('N'))
# Nothing at an existing path is ever reused or permission-repaired.
Check (-not (Test-Path -LiteralPath $install)) 'Unexpected fixture collision'
New-PrivateDir $install
try {
    $local=Join-Path $install 'local'; New-PrivateDir $local
    $root=Join-Path $local 'herder-owner-home'; New-PrivateDir $root
    $empty=Native-Result $Cabinet @('--check-windows-authority',$root)
    Check ($empty.code -ne 0) 'Preflight accepted an unprovisioned root'
    Check (-not (Test-Path -LiteralPath (Join-Path $root 'bootstrap.lock'))) 'Preflight created a lock'
    Check (-not (Test-Path -LiteralPath (Join-Path $root 'authority'))) 'Preflight created an authority'
    $initial=Native-Result $Bootstrap @($root)
    Check ($initial.code -eq 0) ('Actual Windows owner bootstrap failed: '+$initial.text)
    $seedPath=Join-Path $root 'authority\seed.json'
    $seed=([IO.File]::ReadAllText($seedPath) | ConvertFrom-Json)
    Check ($seed.database -eq (Join-Path $root 'authority\state.db')) 'Bootstrap database not exact'
    Check ($seed.gate -eq (Join-Path $root 'authority\gate')) 'Bootstrap gate not exact'
    $paths=@('bootstrap.lock','authority.json','authority\gate','authority\state.db','authority\seed.json')
    $original=Snapshot $root $paths
    $good=Native-Result $Cabinet @('--check-windows-authority',$root)
    Check ($good.code -eq 0) ('Actual cabinet native authority preflight failed: '+$good.text)
    $proof=$good.text | ConvertFrom-Json
    Check ($proof.authority_binding_verified -eq $true) 'Native database binding not proven'
    Check ($proof.gate_lock_verified -eq $true) 'Exact gate lock not proven'
    Check ($proof.http_ready -eq $false -and $proof.writer_ready -eq $false) 'Preflight falsely claims runtime readiness'
    Check (@($proof.PSObject.Properties).Count -eq 4) 'Unexpected preflight contract'
    Check ((Snapshot $root $paths) -eq $original) 'Preflight changed existing authority bytes'
    $again=Native-Result $Bootstrap @($root)
    Check ($again.code -ne 0) 'Actual bootstrap adopted an existing authority'
    Check ((Snapshot $root $paths) -eq $original) 'Second bootstrap changed authority bytes'

    # The diagnostic must not recreate a missing gate, even with a valid seed.
    $gate=$seed.gate; $held=Join-Path (Split-Path $gate -Parent) 'held-gate'
    [IO.File]::Move($gate,$held)
    try {
        $missing=Native-Result $Cabinet @('--check-windows-authority',$root)
        Check ($missing.code -ne 0) 'Missing native gate was accepted'
        Check (-not (Test-Path -LiteralPath $gate)) 'Preflight recreated the missing gate'
    } finally { [IO.File]::Move($held,$gate) }
    Check ((Snapshot $root $paths) -eq $original) 'Missing-gate refusal changed authority bytes'

    # Verify that even owner-controlled metadata cannot redirect the DB or
    # replace the actual persisted generation. Restore only this test file.
    $raw=[IO.File]::ReadAllBytes($seedPath)
    try {
        $seed.generation='incorrect-generation'
        [IO.File]::WriteAllText($seedPath,($seed | ConvertTo-Json -Compress),[Text.UTF8Encoding]::new($false))
        $changedHash=(Get-FileHash -LiteralPath $seedPath -Algorithm SHA256).Hash
        $mismatch=Native-Result $Cabinet @('--check-windows-authority',$root)
        Check ($mismatch.code -ne 0) 'Changed generation was accepted'
        Check ((Get-FileHash -LiteralPath $seedPath -Algorithm SHA256).Hash -eq $changedHash) 'Preflight repaired tampered metadata'
    } finally { [IO.File]::WriteAllBytes($seedPath,$raw) }
    Check ((Snapshot $root $paths) -eq $original) 'Generation refusal changed authority bytes'

    # Normal product startup is still deliberately refused; this is not a
    # synthetic health endpoint, production writer authorization or release.
    $normal=Native-Result $Cabinet @('--trusted-owner-profile',(Join-Path $root 'authority\profile.json'),'--listen','127.0.0.1:0')
    Check ($normal.code -ne 0) 'Unverified product writer startup was accepted'
    Check ($normal.text -match 'trusted owner dispatch/writer is unavailable') 'Native startup refusal was not explicit'
    Check ((Snapshot $root $paths) -eq $original) 'Normal startup refusal changed authority bytes'
    Write-Host 'Windows actual executable native bootstrap and admission preflight passed; HTTP/writer unavailable.'
} finally {
    Remove-Item -LiteralPath $install -Recurse -Force
}
