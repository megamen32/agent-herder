#requires -Version 5.1
# Foreground start for a future, fully verified Windows-native bundle. The
# existing Unix bootstrap is not a Windows bootstrap. Never substitute a
# dummy owner profile, bypass native admission, or expose a public listener.
[CmdletBinding()]
param([string]$InstallRoot,[string]$Release)
Set-StrictMode -Version Latest
$ErrorActionPreference='Stop'
. (Join-Path $PSScriptRoot 'install.ps1')

function Read-SmallJson([string]$Path) {
    Assert-NoReparse $Path
    # Inspect the same opened file that supplies the bounded JSON. The native
    # authority and eventual owner runtime still verify retained OS handles.
    $stream=[IO.File]::Open($Path,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::Read)
    try {
        $acl=if ($PSVersionTable.PSEdition -eq 'Desktop') { $stream.GetAccessControl() }
            else { [IO.FileSystemAclExtensions]::GetAccessControl($stream) }
        $owner=(Owner-Sid).Value
        if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $owner -or -not $acl.AreAccessRulesProtected) {
            throw "Unprotected or different owner metadata: $Path (unchanged)"
        }
        $ownAllow=$false
        foreach ($rule in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
            if ($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow -or
                $rule.IsInherited -or $rule.InheritanceFlags -ne [Security.AccessControl.InheritanceFlags]::None -or
                $rule.PropagationFlags -ne [Security.AccessControl.PropagationFlags]::None -or
                $rule.IdentityReference.Value -notin @($owner,'S-1-5-18')) {
                throw "Foreign or unexpected ACE in owner metadata: $Path (unchanged)"
            }
            if ($rule.IdentityReference.Value -eq $owner) { $ownAllow=$true }
        }
        if (-not $ownAllow -or $stream.Length -gt 65536) { throw "Invalid private owner metadata: $Path" }
        $reader=[IO.StreamReader]::new($stream,[Text.Encoding]::UTF8,$true,4096,$true)
        try { return ($reader.ReadToEnd() | ConvertFrom-Json) } finally { $reader.Dispose() }
    } finally { $stream.Dispose() }
}
function Write-PrivateJsonOnce([string]$Path,$Value) {
    Assert-PrivateDir ([IO.Path]::GetDirectoryName($Path))
    $bytes=[Text.Encoding]::UTF8.GetBytes(($Value|ConvertTo-Json -Depth 8 -Compress))
    if ($bytes.Length -gt 65536) { throw 'Oversized owner metadata.' }
    $owner=Owner-Sid
    $security=[Security.AccessControl.FileSecurity]::new()
    $security.SetOwner($owner)
    $security.SetAccessRuleProtection($true,$false)
    foreach ($sid in @($owner,[Security.Principal.SecurityIdentifier]::new('S-1-5-18'))) {
        $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid,
            [Security.AccessControl.FileSystemRights]::FullControl,[Security.AccessControl.AccessControlType]::Allow))
    }
    # Match the native private leaf policy: explicit owner/SYSTEM DACL at
    # CreateNew, never an inherited ACL or a post-create permission repair.
    $mode=[IO.FileMode]::CreateNew; $rights=[Security.AccessControl.FileSystemRights]::Write
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        $stream=[IO.FileStream]::new($Path,$mode,$rights,[IO.FileShare]::None,4096,[IO.FileOptions]::WriteThrough,$security)
    } else {
        $stream=[IO.FileSystemAclExtensions]::Create([IO.FileInfo]::new($Path),$mode,$rights,[IO.FileShare]::None,4096,[IO.FileOptions]::WriteThrough,$security)
    }
    try { $stream.Write($bytes,0,$bytes.Length); $stream.Flush($true) }
    finally { $stream.Dispose() }
}
function Assert-NativeAuthorityBinding([string]$Cabinet,[string]$OwnerDir) {
    Assert-X64Exe $Cabinet
    $result=@(& $Cabinet '--check-windows-authority' $OwnerDir)
    if ($LASTEXITCODE -ne 0) { throw 'Native Windows authority binding check refused; existing authority was preserved.' }
    $proof=($result -join [Environment]::NewLine) | ConvertFrom-Json
    if ($proof.authority_binding_verified -isnot [bool] -or -not $proof.authority_binding_verified -or
        $proof.gate_lock_verified -isnot [bool] -or -not $proof.gate_lock_verified) {
        throw 'Native Windows authority did not prove the exact binding and gate.'
    }
    # This read-only receipt is not runtime owner/writer admission or HTTP readiness.
}
function Assert-LocalProfileBinding($Profile,[string]$Database,[string]$Gate,[string]$Generation,[string]$CodeHome,[string]$Workspace) {
    $owner=$Profile.owner
    if ($Profile.database -ne $Database -or $Profile.gate -ne $Gate -or $Profile.generation -cne $Generation -or
        $owner.kind -cne 'codex' -or $owner.principal -cne ("local-"+(Owner-Sid).Value) -or
        $owner.node -ne [Environment]::MachineName -or $owner.instance -cnotmatch '^local-[0-9a-f]{32}$' -or
        $owner.code_home -ne $CodeHome -or $owner.cwd -ne $Workspace -or
        $owner.restrict_cwd -isnot [bool] -or -not $owner.restrict_cwd) {
        throw 'Existing local owner profile has different authority or owner/workspace binding; it was not changed.'
    }
    if ($owner.executable -isnot [string] -or $owner.executable -notmatch '^[A-Za-z]:\\' -or
        [IO.Path]::GetFullPath($owner.executable) -ne $owner.executable) { throw 'Invalid stored Codex executable path.' }
    Assert-PlainAncestors $owner.executable
    Assert-X64Exe $owner.executable
}
function Local-OwnerProfile([string]$Release,[string]$Local) {
    $ownerDir=Join-Path $Local 'herder-owner-home'; New-PrivateDir $ownerDir
    $codeHome=Join-Path $Local 'codex-home'; New-PrivateDir $codeHome
    $workspace=Join-Path $Local 'workspace'; New-PrivateDir $workspace
    $authority=Join-Path $ownerDir 'authority'
    $profilePath=Join-Path $authority 'profile.json'
    if (-not [IO.Directory]::Exists($authority) -or -not [IO.File]::Exists($profilePath)) {
        $codex=if ($env:AGENT_HERDER_CODEX_EXECUTABLE) {
            [IO.Path]::GetFullPath($env:AGENT_HERDER_CODEX_EXECUTABLE)
        } else {
            $cmd=Get-Command codex.exe -CommandType Application -ErrorAction SilentlyContinue
            if ($cmd) { $cmd.Source } else { $null }
        }
        if (-not $codex) { throw 'Install the native Codex CLI, or set AGENT_HERDER_CODEX_EXECUTABLE to its .exe. No substitute is used.' }
        Assert-X64Exe $codex
        if (-not [IO.Directory]::Exists($authority)) {
            if (Test-Path -LiteralPath $authority) { throw 'Unexpected owner authority path; preserved.' }
            # Exact same CLI contract as the existing release's native bootstrap.
            # A Windows binary implementing this safely must pass real native
            # tests before a Windows archive is published.
            & (Join-Path $Release 'bin\ahap-owner-bootstrap.exe') $ownerDir | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Native Windows owner bootstrap refused; authority files were preserved.' }
        }
    }
    Assert-PrivateDir $authority
    $seed=Read-SmallJson (Join-Path $authority 'seed.json')
    $database=Join-Path $authority 'state.db'; $gate=Join-Path $authority 'gate'
    if ($seed.database -ne $database -or $seed.gate -ne $gate -or -not $seed.generation) {
        throw 'Owner bootstrap did not return this exact database/gate/generation; preserved.'
    }
    Assert-NoReparse $database; Assert-NoReparse $gate
    if (-not [IO.File]::Exists($database) -or -not [IO.File]::Exists($gate)) { throw 'Incomplete owner authority; preserved.' }
    Assert-NativeAuthorityBinding (Join-Path $Release 'bin\herder-http.exe') $ownerDir
    if (-not [IO.File]::Exists($profilePath)) {
        if (Test-Path -LiteralPath $profilePath) { throw 'Unexpected owner profile path; preserved.' }
        Write-PrivateJsonOnce $profilePath @{database=$database;gate=$gate;generation=$seed.generation;
            owner=@{kind='codex';principal=("local-"+(Owner-Sid).Value);node=[Environment]::MachineName;
                instance=('local-'+[Guid]::NewGuid().ToString('N'));executable=$codex;code_home=$codeHome;cwd=$workspace;restrict_cwd=$true}}
    }
    $profile=Read-SmallJson $profilePath
    Assert-LocalProfileBinding $profile $database $gate $seed.generation $codeHome $workspace
    return @{profile=$profilePath;code_home=$codeHome;workspace=$workspace}
}
function Quote-ChildArg([string]$Value) {
    # All arguments here are fixed switches or normal absolute paths. Refuse
    # embedded quotes/control characters and ambiguous trailing backslashes.
    if ($Value -match '["\x00-\x1f]' -or $Value.EndsWith('\')) { throw 'Unsupported child argument.' }
    return '"' + $Value + '"'
}
function Read-LogTail([string]$Path) {
    $stream=[IO.File]::Open($Path,[IO.FileMode]::Open,[IO.FileAccess]::Read,[IO.FileShare]::ReadWrite)
    try {
        $length=[int][Math]::Min(65536,$stream.Length)
        if ($length -eq 0) { return '' }
        $stream.Position=$stream.Length-$length
        $data=[byte[]]::new($length)
        $count=$stream.Read($data,0,$length)
        return [Text.Encoding]::UTF8.GetString($data,0,$count)
    } finally { $stream.Dispose() }
}
function Test-ChildHealth($Process,[int]$Port,$Client) {
    if ($Process.HasExited) { return $false }
    # Bind health to the exact child, not merely an already-listening HTTP
    # process. A missing TCP identity is not a successful startup.
    $listeners=@(Get-NetTCPConnection -State Listen -LocalAddress '127.0.0.1' -LocalPort $Port -ErrorAction SilentlyContinue)
    if (-not ($listeners | Where-Object {$_.OwningProcess -eq $Process.Id})) { return $false }
    try {
        $reply=$Client.GetAsync("http://127.0.0.1:$Port/health").GetAwaiter().GetResult()
        try {
            if ([int]$reply.StatusCode -ne 200) { return $false }
            $data=$reply.Content.ReadAsStringAsync().GetAwaiter().GetResult() | ConvertFrom-Json
            return ($data.ok -is [bool] -and $data.ok -eq $true -and @($data.PSObject.Properties).Count -eq 1 -and -not $Process.HasExited)
        } finally { $reply.Dispose() }
    } catch { return $false }
}
function Start-VerifiedCabinet([string]$Executable,[string[]]$Arguments,[hashtable]$Environment,[string]$WorkingDir,[string]$Local,[int]$Port,[int]$TimeoutSeconds=30) {
    Assert-PrivateDir $Local
    $address="127.0.0.1:$Port"
    # Check port before launching; never kill or attach to another process.
    $listener=[Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,$Port)
    try { $listener.Start() } finally { $listener.Stop() }
    $run=Join-Path $Local ('run-'+[Guid]::NewGuid().ToString('N')); New-PrivateDir $run
    $stdout=Join-Path $run 'stdout.log'; $stderr=Join-Path $run 'stderr.log'
    $flags=[IO.FileOptions]::Asynchronous -bor [IO.FileOptions]::WriteThrough
    $out=[IO.FileStream]::new($stdout,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::Read,1,$flags)
    $err=[IO.FileStream]::new($stderr,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::Read,1,$flags)
    $process=$null; $outCopy=$null; $errCopy=$null; $client=$null
    try {
        $start=[Diagnostics.ProcessStartInfo]::new()
        $start.FileName=$Executable
        $start.Arguments=($Arguments | ForEach-Object { Quote-ChildArg $_ }) -join ' '
        $start.WorkingDirectory=$WorkingDir; $start.UseShellExecute=$false
        $start.RedirectStandardOutput=$true; $start.RedirectStandardError=$true
        $start.EnvironmentVariables.Clear()
        foreach ($key in $Environment.Keys) { $start.EnvironmentVariables[$key]=[string]$Environment[$key] }
        $process=[Diagnostics.Process]::Start($start)
        if (-not $process) { throw 'Could not start local cabinet.' }
        $outCopy=$process.StandardOutput.BaseStream.CopyToAsync($out)
        $errCopy=$process.StandardError.BaseStream.CopyToAsync($err)
        Add-Type -AssemblyName System.Net.Http
        $handler=[Net.Http.HttpClientHandler]::new(); $handler.UseProxy=$false
        $client=[Net.Http.HttpClient]::new($handler)
        $client.Timeout=[TimeSpan]::FromSeconds(1)
        $timer=[Diagnostics.Stopwatch]::StartNew(); $healthy=$false; $listening=$false
        while (-not $process.HasExited -and $timer.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
            $listening=$listening -or (Read-LogTail $stdout).Contains("herder-http: listening on $address") -or
                (Read-LogTail $stderr).Contains("herder-http: listening on $address")
            if ($listening -and (Test-ChildHealth $process $Port $client)) { $healthy=$true; break }
            Start-Sleep -Milliseconds 200
        }
        if (-not $healthy) { throw "Cabinet did not become healthy. See $run; local owner state was preserved." }
        Write-Host "Healthy local cabinet: http://$address/"
        Write-Host 'Keep this terminal open; closing it stops only this cabinet. Existing services are untouched.'
        while (-not $process.WaitForExit(200)) {}
        if ($process.ExitCode -ne 0) { throw "Local cabinet exited with code $($process.ExitCode). See $run." }
    } finally {
        if ($process) {
            # Only the actual child we started. No process enumeration, other
            # service restart or public binding. Native Windows release must
            # additionally prove its own process-scope cleanup on shutdown.
            if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
            if ($outCopy) { $outCopy.GetAwaiter().GetResult() }
            if ($errCopy) { $errCopy.GetAwaiter().GetResult() }
            $process.Dispose()
        }
        if ($client) { $client.Dispose() }
        $out.Dispose(); $err.Dispose()
    }
}
function Start-LocalMain {
    Require-WindowsX64
    Assert-InstallRootPath $InstallRoot
    Assert-PrivateDir $InstallRoot
    $current=Read-Current $InstallRoot
    if (-not $current -or $Release -ne (Join-Path (Join-Path $InstallRoot 'releases') $current.version)) {
        throw 'Start requires the current verified installed release.'
    }
    Assert-PrivateDir $Release; Assert-BundleFiles $Release $true
    $local=Join-Path $InstallRoot 'local'; New-PrivateDir $local
    $lockPath=Join-Path $local 'start.lock'
    if (Test-Path -LiteralPath $lockPath) { Assert-NoReparse $lockPath }
    $lock=[IO.File]::Open($lockPath,[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
    try {
        $port=18787
        if ($env:AGENT_HERDER_LOCAL_PORT) {
            if (-not [int]::TryParse($env:AGENT_HERDER_LOCAL_PORT,[ref]$port)) { throw 'Invalid local cabinet port.' }
        }
        if ($port -lt 1024 -or $port -gt 65535) { throw 'Choose a local port between 1024 and 65535.' }
        $owner=Local-OwnerProfile $Release $local
        $envMap=@{}
        foreach ($key in @('PATH','SystemRoot','WINDIR','COMSPEC','LANG')) {
            $value=[Environment]::GetEnvironmentVariable($key)
            if ($value) { $envMap[$key]=$value }
        }
        foreach ($name in @('home','tmp','leases','autopilot')) { New-PrivateDir (Join-Path $local $name) }
        $envMap['HOME']=Join-Path $local 'home'; $envMap['TEMP']=Join-Path $local 'tmp'; $envMap['TMP']=$envMap['TEMP']
        $envMap['CODEX_HOME']=$owner.code_home
        $envMap['HERDER_LEASE_DIR']=Join-Path $local 'leases'
        $envMap['AGENT_HERDER_AUTOPILOT_STATE_DIR']=Join-Path $local 'autopilot'
        $envMap['AGENT_HERDER_COORDINATION_DB']=Join-Path $local 'coordination.db'
        $envMap['AGENT_HERDER_OAUTH_STATE']=Join-Path $local 'oauth.json'
        Write-Host "Single-user loopback local mode only. First Codex sign-in: set CODEX_HOME to $($owner.code_home) and run codex login."
        Start-VerifiedCabinet (Join-Path $Release 'bin\herder-http.exe') @('--trusted-owner-profile',$owner.profile,
            '--listen',"127.0.0.1:$port",'--web-root',(Join-Path $Release 'web-static')) $envMap $owner.workspace $local $port
    } finally { $lock.Dispose() }
}
if ($MyInvocation.InvocationName -ne '.') { Start-LocalMain }
