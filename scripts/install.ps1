#requires -Version 5.1
# Install an attested, prebuilt Windows release. No admin, PATH/registry changes,
# service restarts, or download-and-execute of arbitrary scripts.
[CmdletBinding()]
param(
    [ValidateSet('stable','dev')][string]$Channel,
    [switch]$Rollback,
    [switch]$StartLocal,
    [ValidatePattern('^[0-9a-f]{40}$')][string]$ExpectedSourceSha
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$script:Bundle = 'agent-herder-x86_64-pc-windows-msvc.zip'
$script:Base = 'https://github.com/megamen32/agent-herder/releases'

function Require-WindowsX64 {
    if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT -or
        [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() -ne 'X64') {
        throw 'Prebuilt Windows releases require Windows x64. No emulated or ARM64 bundle is selected.'
    }
    $principal=[Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run as your ordinary Windows user, not elevated.' }
}
function Assert-NoReparse([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Reparse point refused: $Path" }
}
function Assert-PlainAncestors([string]$Path) {
    $next = [IO.Path]::GetFullPath($Path)
    while ($next) {
        Assert-NoReparse $next
        $parent = [IO.Directory]::GetParent($next)
        $next = if ($parent) { $parent.FullName } else { $null }
    }
}
function Owner-Sid { [Security.Principal.WindowsIdentity]::GetCurrent().User }
function Assert-PrivateDir([string]$Path) {
    Assert-NoReparse $Path
    if (-not [IO.Directory]::Exists($Path)) { throw "Expected directory: $Path" }
    $acl = Get-Acl -LiteralPath $Path
    $owner = (Owner-Sid).Value
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $owner) { throw "Different directory owner: $Path" }
    if (-not $acl.AreAccessRulesProtected) { throw "Expected protected private DACL: $Path (unchanged)" }
    $rules = @($acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]))
    if ($rules.Count -eq 0) { throw "Missing private DACL: $Path" }
    foreach ($rule in $rules) {
        if ($rule.AccessControlType -eq [Security.AccessControl.AccessControlType]::Allow -and
            $rule.IdentityReference.Value -notin @($owner,'S-1-5-18')) {
            throw "Foreign allow ACE in private directory: $Path (unchanged)"
        }
    }
}
function New-PrivateDir([string]$Path) {
    if (-not [IO.Directory]::Exists($Path)) {
        $parent = [IO.Directory]::GetParent($Path)
        if (-not $parent -or -not $parent.Exists) { throw "Missing directory parent: $Path" }
        Assert-NoReparse $parent.FullName
        if (Test-Path -LiteralPath $Path) { throw "Unexpected existing path: $Path" }
        $owner = Owner-Sid
        $security = New-Object Security.AccessControl.DirectorySecurity
        $security.SetOwner($owner)
        $security.SetAccessRuleProtection($true,$false)
        $inherit = [Security.AccessControl.InheritanceFlags]::ContainerInherit -bor [Security.AccessControl.InheritanceFlags]::ObjectInherit
        foreach ($sid in @($owner,[Security.Principal.SecurityIdentifier]::new('S-1-5-18'))) {
            $rule = [Security.AccessControl.FileSystemAccessRule]::new($sid,[Security.AccessControl.FileSystemRights]::FullControl,
                $inherit,[Security.AccessControl.PropagationFlags]::None,[Security.AccessControl.AccessControlType]::Allow)
            $security.AddAccessRule($rule)
        }
        # The DACL is supplied at creation, never by loosening/changing an existing ACL.
        if ($PSVersionTable.PSEdition -eq 'Desktop') {
            [void][IO.Directory]::CreateDirectory($Path,$security)
        } else {
            [void][IO.FileSystemAclExtensions]::CreateDirectory($security,$Path)
        }
    }
    Assert-PrivateDir $Path
}
function Assert-InstallRootPath([string]$InstallRoot) {
    $local = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if (-not $local) { throw 'Windows did not provide LocalApplicationData.' }
    $local = [IO.Path]::GetFullPath($local)
    if ($local -notmatch '^[A-Za-z]:\\') { throw 'A local, non-network profile is required.' }
    Assert-PlainAncestors $local
    $localAcl=Get-Acl -LiteralPath $local
    $owner=(Owner-Sid).Value
    if ($localAcl.GetOwner([Security.Principal.SecurityIdentifier]).Value -ne $owner) { throw 'LocalApplicationData is not owned by the current user.' }
    $writeMask=[Security.AccessControl.FileSystemRights]::Write -bor [Security.AccessControl.FileSystemRights]::DeleteSubdirectoriesAndFiles -bor [Security.AccessControl.FileSystemRights]::Delete -bor [Security.AccessControl.FileSystemRights]::ChangePermissions -bor [Security.AccessControl.FileSystemRights]::TakeOwnership
    foreach ($rule in $localAcl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq [Security.AccessControl.AccessControlType]::Allow -and
            $rule.IdentityReference.Value -notin @($owner,'S-1-5-18','S-1-5-32-544') -and
            ($rule.FileSystemRights -band $writeMask) -ne 0) { throw 'LocalApplicationData has a foreign write grant; permissions were not changed.' }
    }
    # Both installer and direct launcher must use this same OS-profile edge.
    $parent=[IO.Directory]::GetParent($InstallRoot)
    if ([IO.Path]::GetFullPath($InstallRoot) -ne $InstallRoot -or -not $parent -or $parent.FullName -ne $local) {
        throw 'AGENT_HERDER_HOME must be a dedicated child of LocalApplicationData.'
    }
}
function Resolve-Home {
    $local=[Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
    if (-not $local) { throw 'Windows did not provide LocalApplicationData.' }
    $InstallRoot=if ($env:AGENT_HERDER_HOME) { [IO.Path]::GetFullPath($env:AGENT_HERDER_HOME) } else { Join-Path $local 'agent-herder' }
    Assert-InstallRootPath $InstallRoot
    New-PrivateDir $InstallRoot
    return $InstallRoot
}
function Channel-Url([string]$Selected) {
    switch ($Selected) {
        'stable' { return "$script:Base/latest/download" }
        'dev' { return "$script:Base/download/dev" }
        default { throw "Unknown channel: $Selected" }
    }
}
function Assert-Version([string]$Version,[string]$Sha,[string]$Selected) {
    if ($Sha -cnotmatch '^[0-9a-f]{40}$') { throw 'Invalid SOURCE_SHA in bundle.' }
    if ($Selected -eq 'stable') {
        if ($Version -cnotmatch '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') { throw 'Stable bundle version is not vX.Y.Z.' }
    } elseif ($Selected -eq 'dev') {
        if ($Version -cnotmatch '^dev-[0-9]{8}\.[0-9]{4}-[0-9a-f]{8}$' -or
            -not $Version.EndsWith($Sha.Substring(0,8),[StringComparison]::Ordinal)) { throw 'Dev VERSION does not match SOURCE_SHA.' }
    } else { throw 'Invalid channel.' }
}
function Read-BundleIdentity([string]$Path,[string]$Selected,[string]$PinnedSha) {
    $versionPath=Join-Path $Path 'VERSION'; $shaPath=Join-Path $Path 'SOURCE_SHA'
    Assert-NoReparse $versionPath; Assert-NoReparse $shaPath
    if ((Get-Item -LiteralPath $versionPath).Length -gt 128 -or (Get-Item -LiteralPath $shaPath).Length -gt 64) { throw 'Oversized bundle identity.' }
    $version=[IO.File]::ReadAllText($versionPath).Trim()
    $sha=[IO.File]::ReadAllText($shaPath).Trim()
    Assert-Version $version $sha $Selected
    if ($PinnedSha -and $sha -cne $PinnedSha) { throw 'SOURCE_SHA does not match the requested commit.' }
    return @{version=$version; source_sha=$sha; channel=$Selected}
}
function Assert-X64Exe([string]$Path) {
    Assert-NoReparse $Path
    $stream=[IO.File]::OpenRead($Path)
    $reader=[IO.BinaryReader]::new($stream)
    try {
        if ($stream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5a4d) { throw "Missing PE header: $Path" }
        $stream.Position=60; $offset=$reader.ReadUInt32()
        if ($offset -lt 64 -or $offset -gt ($stream.Length-6)) { throw "Invalid PE offset: $Path" }
        $stream.Position=$offset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw "Not a Windows x64 PE binary: $Path" }
    } finally { $reader.Dispose() }
}
function Assert-BundleFiles([string]$Path,[bool]$NeedLocal) {
    Assert-X64Exe (Join-Path $Path 'bin\herder-http.exe')
    $installer=Join-Path $Path 'install.ps1'; Assert-NoReparse $installer
    if (-not [IO.File]::Exists($installer)) { throw 'Missing packaged Windows installer.' }
    $index=Join-Path $Path 'web-static\index.html'
    Assert-NoReparse $index
    if (-not [IO.File]::Exists($index)) { throw 'Missing web-static/index.html.' }
    if ($NeedLocal) {
        # The packaged Windows launcher is a release contract, not fabricated
        # by this installer. Native owner bootstrap and its startup proof are
        # prerequisites to publication; an incomplete bundle cannot start.
        Assert-X64Exe (Join-Path $Path 'bin\ahap-owner-bootstrap.exe')
        $launcher=Join-Path $Path 'start-local.ps1'
        Assert-NoReparse $launcher
        if (-not [IO.File]::Exists($launcher)) { throw 'This bundle has no verified Windows local launcher.' }
    }
}
function Assert-Checksum([string]$Archive,[string]$Sidecar) {
    if ((Get-Item -LiteralPath $Sidecar).Length -gt 256) { throw 'Oversized checksum file.' }
    $line=[IO.File]::ReadAllText($Sidecar).TrimEnd([char[]]@([char]13,[char]10))
    $match=[regex]::Match($line,('^([0-9a-f]{64})  '+[regex]::Escape($script:Bundle)+'$'))
    if (-not $match.Success) { throw 'Invalid release checksum format or archive name.' }
    $expected=$match.Groups[1].Value
    if ((Get-FileHash -LiteralPath $Archive -Algorithm SHA256).Hash.ToLowerInvariant() -cne $expected) {
        throw 'Checksum mismatch; installed version unchanged.'
    }
}
function Expand-VerifiedZip([string]$Archive,[string]$Stage) {
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        # Windows PowerShell 5.1 needs the enum/ZipArchive assembly loaded
        # explicitly before the ZipFile facade is evaluated.
        Add-Type -AssemblyName System.IO.Compression -ErrorAction Stop
        Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop
    }
    $zip=[IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        if ($zip.Entries.Count -gt 20000) { throw 'Too many ZIP entries.' }
        $seen=[Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
        $total=[long]0
        foreach ($entry in $zip.Entries) {
            $name=$entry.FullName
            if ($name -eq 'agent-herder/') { continue }
            if (-not $name.StartsWith('agent-herder/',[StringComparison]::Ordinal) -or $name.Contains('\')) { throw 'Unexpected ZIP root or separator.' }
            $isDir=$name.EndsWith('/')
            $relative=$name.Substring(13).TrimEnd('/')
            if (-not $relative) { throw 'Empty ZIP entry.' }
            foreach ($part in $relative.Split('/')) {
                if ($part -in @('','.' ,'..') -or $part -match '[<>:"|?*\x00-\x1f]' -or
                    $part.EndsWith('.') -or $part.EndsWith(' ') -or
                    $part -match '^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(\.|$)') { throw "Unsafe ZIP component: $part" }
            }
            if (-not $seen.Add($relative)) { throw "Duplicate ZIP path: $relative" }
            $unixType=($entry.ExternalAttributes -shr 16) -band 0xf000
            if (($entry.ExternalAttributes -band 0x400) -ne 0 -or
                ($unixType -ne 0 -and $unixType -ne 0x8000 -and $unixType -ne 0x4000)) { throw 'Special/linked ZIP entry refused.' }
            $total += $entry.Length
            if ($total -gt 2147483648) { throw 'ZIP expansion exceeds 2 GiB.' }
            $destination=Join-Path $Stage ($relative.Replace('/',[IO.Path]::DirectorySeparatorChar))
            if ($isDir) { if ($entry.Length -ne 0) { throw 'Directory entry has data.' }; [void][IO.Directory]::CreateDirectory($destination); continue }
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($destination))
            $out=[IO.File]::Open($destination,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
            try {
                $in=$entry.Open()
                try {
                    $buffer=[byte[]]::new(65536); $written=[long]0
                    while (($count=$in.Read($buffer,0,$buffer.Length)) -gt 0) {
                        $written += $count
                        if ($written -gt $entry.Length) { throw 'ZIP entry exceeds its declared length.' }
                        $out.Write($buffer,0,$count)
                    }
                    if ($written -ne $entry.Length) { throw 'Truncated ZIP entry.' }
                    $out.Flush($true)
                } finally { $in.Dispose() }
            } finally { $out.Dispose() }
        }
    } finally { $zip.Dispose() }
}
function Fingerprint-Tree([string]$Root) {
    $files=@{}
    $queue=[Collections.Generic.Queue[string]]::new()
    $queue.Enqueue($Root)
    while ($queue.Count) {
        $dir=$queue.Dequeue(); Assert-NoReparse $dir
        foreach ($item in Get-ChildItem -LiteralPath $dir -Force) {
            Assert-NoReparse $item.FullName
            if ($item.PSIsContainer) { $queue.Enqueue($item.FullName) }
            else { $files[$item.FullName.Substring($Root.Length+1)] = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash }
        }
    }
    return $files
}
function Assert-SameTree([string]$First,[string]$Second) {
    $a=Fingerprint-Tree $First; $b=Fingerprint-Tree $Second
    if ($a.Count -ne $b.Count) { throw 'Existing immutable release differs; not replaced.' }
    foreach ($key in $a.Keys) {
        if (-not $b.ContainsKey($key) -or $a[$key] -cne $b[$key]) { throw 'Existing immutable release differs; not replaced.' }
    }
}
function Read-Current([string]$InstallRoot) {
    $path=Join-Path $InstallRoot 'current.json'
    if (-not [IO.File]::Exists($path)) { return $null }
    Assert-NoReparse $path
    if ((Get-Item -LiteralPath $path).Length -gt 4096) { throw 'Invalid current release pointer.' }
    $state=[IO.File]::ReadAllText($path) | ConvertFrom-Json
    Assert-Version $state.version $state.source_sha $state.channel
    $dir=Join-Path (Join-Path $InstallRoot 'releases') $state.version
    Assert-NoReparse $dir
    $actual=Read-BundleIdentity $dir $state.channel $state.source_sha
    if ($actual.version -cne $state.version) { throw 'Installed VERSION does not match the current release pointer.' }
    return $state
}
function Write-Current([string]$InstallRoot,$State) {
    $path=Join-Path $InstallRoot 'current.json'
    $tmp=Join-Path $InstallRoot ('.pointer-'+[Guid]::NewGuid().ToString('N'))
    $stream=[IO.File]::Open($tmp,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None)
    try { $bytes=[Text.Encoding]::UTF8.GetBytes(($State | ConvertTo-Json -Depth 4 -Compress)); $stream.Write($bytes,0,$bytes.Length); $stream.Flush($true) }
    finally { $stream.Dispose() }
    try {
        if ([IO.File]::Exists($path)) {
            Assert-NoReparse $path
            $backup=Join-Path $InstallRoot ('.pointer-backup-'+[Guid]::NewGuid().ToString('N'))
            [IO.File]::Replace($tmp,$path,$backup)
            try { [IO.File]::Delete($backup) } catch { Write-Warning "Pointer committed; backup preserved: $backup" }
        }
        else { [IO.File]::Move($tmp,$path) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}
function Install-VerifiedBundle([string]$InstallRoot,[string]$Archive,[string]$Sidecar,[string]$Selected,[string]$PinnedSha,[bool]$NeedLocal) {
    Assert-PrivateDir $InstallRoot
    Assert-Checksum $Archive $Sidecar
    $releases=Join-Path $InstallRoot 'releases'; New-PrivateDir $releases
    $stage=Join-Path $InstallRoot ('.extract-'+[Guid]::NewGuid().ToString('N')); New-PrivateDir $stage
    try {
        Expand-VerifiedZip $Archive $stage
        $identity=Read-BundleIdentity $stage $Selected $PinnedSha
        Assert-BundleFiles $stage $NeedLocal
        $current=Read-Current $InstallRoot
        $destination=Join-Path $releases $identity.version
        if ([IO.Directory]::Exists($destination)) { Assert-PrivateDir $destination; Assert-SameTree $stage $destination }
        else { [IO.Directory]::Move($stage,$destination) }
        if ($current -and $current.version -eq $identity.version -and $current.source_sha -ceq $identity.source_sha) {
            return $destination
        }
        $identity.previous=if ($current) { @{version=$current.version;source_sha=$current.source_sha;channel=$current.channel} } else { $null }
        Write-Current $InstallRoot $identity
        return $destination
    } finally { if ([IO.Directory]::Exists($stage)) { Remove-Item -LiteralPath $stage -Recurse -Force } }
}
function Restore-Previous([string]$InstallRoot) {
    $current=Read-Current $InstallRoot
    if (-not $current -or -not $current.previous) { throw 'No previous release.' }
    $previous=$current.previous
    Assert-Version $previous.version $previous.source_sha $previous.channel
    $path=Join-Path (Join-Path $InstallRoot 'releases') $previous.version
    Assert-PrivateDir $path
    $actual=Read-BundleIdentity $path $previous.channel $previous.source_sha
    if ($actual.version -cne $previous.version) { throw 'Installed VERSION does not match the previous release pointer.' }
    Assert-BundleFiles $path $false
    Write-Current $InstallRoot @{version=$previous.version;source_sha=$previous.source_sha;channel=$previous.channel;
        previous=@{version=$current.version;source_sha=$current.source_sha;channel=$current.channel}}
    return $path
}
function Main {
    Require-WindowsX64
    $InstallRoot=Resolve-Home
    $lockPath=Join-Path $InstallRoot 'install.lock'
    if (Test-Path -LiteralPath $lockPath) { Assert-NoReparse $lockPath }
    $lock=[IO.File]::Open($lockPath,[IO.FileMode]::OpenOrCreate,[IO.FileAccess]::ReadWrite,[IO.FileShare]::None)
    try {
        if ($Rollback) {
            if ($StartLocal -or $Channel -or $ExpectedSourceSha) { throw 'Rollback is a separate operation.' }
            $release=Restore-Previous $InstallRoot
        } else {
            $current=Read-Current $InstallRoot
            $selected=if ($Channel) {$Channel} elseif ($current) {$current.channel} else {'stable'}
            $url=Channel-Url $selected
            $download=Join-Path $InstallRoot ('.download-'+[Guid]::NewGuid().ToString('N')); New-PrivateDir $download
            try {
                foreach ($name in @($script:Bundle,($script:Bundle+'.sha256'))) {
                    Invoke-WebRequest -UseBasicParsing -Uri "$url/$name" -OutFile (Join-Path $download $name) -TimeoutSec 120
                }
                $release=Install-VerifiedBundle $InstallRoot (Join-Path $download $script:Bundle) (Join-Path $download ($script:Bundle+'.sha256')) $selected $ExpectedSourceSha $StartLocal.IsPresent
            } finally { if ([IO.Directory]::Exists($download)) { Remove-Item -LiteralPath $download -Recurse -Force } }
        }
    } finally { $lock.Dispose() }
    Write-Host "Agent Herder installed: $release. Existing services were not changed."
    if ($StartLocal) {
        # Only the launcher from the verified immutable release is invoked.
        # It owns native bootstrap/start/health and must fail if unsupported.
        Assert-BundleFiles $release $true
        & (Join-Path $release 'start-local.ps1') -InstallRoot $InstallRoot -Release $release
    }
}
if ($MyInvocation.InvocationName -ne '.') { Main }
