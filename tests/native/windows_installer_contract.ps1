#requires -Version 5.1
# Native Windows fixture only. No download, no real Codex/backend execution,
# no administrator/system changes, isolated temporary owner directory.
$ErrorActionPreference='Stop'
Set-StrictMode -Version Latest
$repo=Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
. (Join-Path $repo 'scripts\install.ps1')
. (Join-Path $repo 'scripts\start-local.ps1')
function Check($Condition,[string]$Message) { if (-not $Condition) { throw $Message } }
function Expect-Failure([scriptblock]$Action,[string]$Message) {
    $failed=$false; try { & $Action | Out-Null } catch { $failed=$true }
    Check $failed $Message
}
function Test-PE([UInt16]$Machine) {
    $bytes=[byte[]]::new(70)
    $bytes[0]=0x4d; $bytes[1]=0x5a; $bytes[60]=64
    $bytes[64]=0x50; $bytes[65]=0x45
    $machineBytes=[BitConverter]::GetBytes($Machine)
    $bytes[68]=$machineBytes[0];$bytes[69]=$machineBytes[1]
    return ,$bytes
}
function New-TestBundle([string]$Place,[string]$Version,[string]$Sha,[switch]$UnsafeEntry,[switch]$WrongArch,[switch]$NoLauncher) {
    [void][IO.Directory]::CreateDirectory($Place)
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        # Windows PowerShell 5.1 needs the enum/ZipArchive assembly loaded
        # explicitly before the ZipFile facade is evaluated.
        Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
        Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    }
    $archive=Join-Path $Place $script:Bundle; $checksum=Join-Path $Place ($script:Bundle+'.sha256')
    $zip=[IO.Compression.ZipFile]::Open($archive,[IO.Compression.ZipArchiveMode]::Create)
    try {
        $machine=if ($WrongArch){[UInt16]0xaa64}else{[UInt16]0x8664}
        $entries=@{
            'VERSION'=[Text.Encoding]::UTF8.GetBytes("$Version"+[char]10);
            'SOURCE_SHA'=[Text.Encoding]::UTF8.GetBytes("$Sha"+[char]10);
            'install.ps1'=[Text.Encoding]::UTF8.GetBytes('# fixture, not executed');
            'bin/herder-http.exe'=(Test-PE $machine);
            'bin/ahap-owner-bootstrap.exe'=(Test-PE $machine);
            'web-static/index.html'=[Text.Encoding]::UTF8.GetBytes($Version)
        }
        if (-not $NoLauncher) {$entries['start-local.ps1']=[Text.Encoding]::UTF8.GetBytes('# fixture, not executed')}
        if ($UnsafeEntry) {$entries['../escaped.txt']=[byte[]]@(1)}
        foreach ($name in $entries.Keys) {
            $entry=$zip.CreateEntry('agent-herder/'+$name);$stream=$entry.Open()
            try { $bytes=[byte[]]$entries[$name];$stream.Write($bytes,0,$bytes.Length) } finally { $stream.Dispose() }
        }
    } finally { $zip.Dispose() }
    [IO.File]::WriteAllText($checksum,((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()+'  '+$script:Bundle+[char]10))
    return @{archive=$archive;checksum=$checksum}
}
function Install-Test($Bundle,[string]$Selected,[bool]$NeedLocal=$false,[string]$Pinned='') {
    return Install-VerifiedBundle $root $Bundle.archive $Bundle.checksum $Selected $Pinned $NeedLocal
}
$root=Join-Path ([IO.Path]::GetTempPath()) ('herder-win-installer-'+[Guid]::NewGuid().ToString('N'))
New-PrivateDir $root
try {
    $a='a'*40;$b='b'*40
    $first=New-TestBundle (Join-Path $root 'fixture-stable') 'v0.3.0' $a
    $stable=Install-Test $first 'stable' $true $a
    Check ((Read-Current $root).version -eq 'v0.3.0') 'stable install failed'
    Check ((Install-Test $first 'stable') -eq $stable) 'idempotent install failed'
    $dev=New-TestBundle (Join-Path $root 'fixture-dev') 'dev-20261229.1000-bbbbbbbb' $b
    $devRelease=Install-Test $dev 'dev' $true $b
    Check ((Read-Current $root).channel -eq 'dev') 'channel not kept'
    # A different valid VERSION is not an exact release, even when the source
    # SHA and channel still match. Neither current read nor rollback may accept it.
    $pointer=Join-Path $root 'current.json'
    $pointerHash=(Get-FileHash -LiteralPath $pointer).Hash
    $devVersion=Join-Path $devRelease 'VERSION'
    $devVersionText=[IO.File]::ReadAllText($devVersion)
    [IO.File]::WriteAllText($devVersion,'dev-20261229.1001-bbbbbbbb')
    try { Expect-Failure {Read-Current $root} 'Wrong current VERSION with same SOURCE_SHA accepted' }
    finally { [IO.File]::WriteAllText($devVersion,$devVersionText) }
    $stableVersion=Join-Path $stable 'VERSION'
    $stableVersionText=[IO.File]::ReadAllText($stableVersion)
    [IO.File]::WriteAllText($stableVersion,'v0.3.1')
    try { Expect-Failure {Restore-Previous $root} 'Wrong rollback VERSION with same SOURCE_SHA accepted' }
    finally { [IO.File]::WriteAllText($stableVersion,$stableVersionText) }
    Check ((Get-FileHash -LiteralPath $pointer).Hash -eq $pointerHash) 'Wrong VERSION changed release pointer'
    Check ((Restore-Previous $root) -eq $stable) 'rollback failed'
    Check ((Read-Current $root).version -eq 'v0.3.0') 'rollback did not restore pointer'
    $badArch=New-TestBundle (Join-Path $root 'fixture-wrong-arch') 'v0.3.1' $a -WrongArch
    Expect-Failure {Install-Test $badArch 'stable'} 'wrong architecture accepted'
    $unsafe=New-TestBundle (Join-Path $root 'fixture-unsafe') 'v0.3.2' $a -UnsafeEntry
    Expect-Failure {Install-Test $unsafe 'stable'} 'ZIP traversal accepted'
    $missing=New-TestBundle (Join-Path $root 'fixture-no-launcher') 'v0.3.3' $a -NoLauncher
    Expect-Failure {Install-Test $missing 'stable' $true} 'unverified startup bundle accepted'
    Expect-Failure {Install-Test $first 'stable' $false $b} 'wrong commit accepted'
    [IO.File]::AppendAllText($first.archive,'tampered')
    Expect-Failure {Install-Test $first 'stable'} 'bad checksum accepted'
    Check ((Read-Current $root).version -eq 'v0.3.0') 'failed update changed pointer'
    Check (-not (Test-Path -LiteralPath (Join-Path $root 'escaped.txt'))) 'archive escaped extraction root'
    # Native readiness proof against a disposable known child only. It is not
    # a simulation of Herder's owner bootstrap or a production release.
    $local=Join-Path $root 'fixture-local';New-PrivateDir $local
    # The actual owner profile writer supplies the protected DACL at creation,
    # refuses replacement, and accepts only the same explicit policy on readback.
    $metadata=Join-Path $local 'profile.json'
    Write-PrivateJsonOnce $metadata @{generation='first'}
    $metadataAcl=Get-Acl -LiteralPath $metadata
    Check $metadataAcl.AreAccessRulesProtected 'Profile DACL was inherited, not protected at creation'
    Check ((Read-SmallJson $metadata).generation -eq 'first') 'Protected profile readback failed'
    $metadataHash=(Get-FileHash -LiteralPath $metadata).Hash
    $metadataSddl=$metadataAcl.Sddl
    Expect-Failure {Write-PrivateJsonOnce $metadata @{generation='replacement'}} 'Existing profile was overwritten'
    Check ((Get-FileHash -LiteralPath $metadata).Hash -eq $metadataHash) 'Profile collision changed bytes'
    Check ((Get-Acl -LiteralPath $metadata).Sddl -eq $metadataSddl) 'Profile collision changed ACL'
    $inherited=Join-Path $local 'inherited.json'
    [IO.File]::WriteAllText($inherited,'{"generation":"inherited"}')
    $inheritedSddl=(Get-Acl -LiteralPath $inherited).Sddl
    Expect-Failure {Read-SmallJson $inherited} 'Unprotected inherited profile was admitted'
    Check ((Get-Acl -LiteralPath $inherited).Sddl -eq $inheritedSddl) 'Readback repaired existing ACL'

    $codex=Join-Path $local 'codex-fixture.exe'
    [IO.File]::WriteAllBytes($codex,(Test-PE ([UInt16]0x8664)))
    $database=Join-Path $local 'db'; $gate=Join-Path $local 'gate'
    $codeHome=Join-Path $local 'codex-home'; $workspace=Join-Path $local 'workspace'
    $profile=[pscustomobject]@{database=$database;gate=$gate;generation='fixture-generation';
        owner=[pscustomobject]@{kind='codex';principal=("local-"+(Owner-Sid).Value);node=[Environment]::MachineName;
            instance='local-00000000000000000000000000000001';executable=$codex;code_home=$codeHome;cwd=$workspace;restrict_cwd=$true}}
    Assert-LocalProfileBinding $profile $database $gate 'fixture-generation' $codeHome $workspace
    $profile.owner.cwd=$local
    Expect-Failure {Assert-LocalProfileBinding $profile $database $gate 'fixture-generation' $codeHome $workspace} 'Foreign local workspace accepted'
    $profile.owner.cwd=$workspace; $profile.owner.restrict_cwd=$false
    Expect-Failure {Assert-LocalProfileBinding $profile $database $gate 'fixture-generation' $codeHome $workspace} 'Unrestricted profile accepted'
    Expect-Failure {Assert-InstallRootPath $local} 'Arbitrary temp directory accepted as installed OS profile'
    $emptyLog=Join-Path $local 'empty.log';[IO.File]::WriteAllBytes($emptyLog,[byte[]]::new(0))
    Check ((Read-LogTail $emptyLog) -eq '') 'empty initial child log should not fail readiness'
    $fake=Join-Path $local 'health-fixture.ps1'
    @'
param([int]$Port,[string]$Mode)
$ErrorActionPreference='Stop'
$listener=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,$Port)
$listener.Start()
try {
    [Console]::WriteLine("herder-http: listening on 127.0.0.1:$Port")
    [Console]::Out.Flush()
    $socket=$listener.AcceptTcpClient()
    try {
        $stream=$socket.GetStream()
        $reader=[IO.StreamReader]::new($stream)
        while (($line=$reader.ReadLine()) -ne '') { if ($null -eq $line) { break } }
        $body=if($Mode -eq 'good'){'{"ok":true}'}else{'{"ok":false}'}
        $bytes=[Text.Encoding]::UTF8.GetBytes($body)
        $header=[Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Type: application/json`r`nContent-Length: $($bytes.Length)`r`nConnection: close`r`n`r`n")
        $stream.Write($header,0,$header.Length);$stream.Write($bytes,0,$bytes.Length);$stream.Flush()
    } finally {$socket.Dispose()}
    Start-Sleep -Seconds 1
} finally {$listener.Stop()}
'@ | Set-Content -LiteralPath $fake -Encoding ASCII
    function Free-Port {
        $listener=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,0)
        $listener.Start(); try {return ([Net.IPEndPoint]$listener.LocalEndpoint).Port} finally {$listener.Stop()}
    }
    $shell=(Get-Process -Id $PID).Path
    $map=@{SystemRoot=$env:SystemRoot;WINDIR=$env:WINDIR;PATH=$env:PATH}
    $port=Free-Port
    Start-VerifiedCabinet $shell @('-NoProfile','-File',$fake,'-Port',"$port",'-Mode','good') $map $local $local $port 15
    $port=Free-Port
    Expect-Failure {Start-VerifiedCabinet $shell @('-NoProfile','-File',$fake,'-Port',"$port",'-Mode','bad') $map $local $local $port 15} 'nonhealthy child accepted'
    Write-Host 'Windows installer contract fixture passed.'
} finally { Remove-Item -LiteralPath $root -Recurse -Force }
