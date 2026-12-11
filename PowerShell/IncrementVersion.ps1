<#
.SYNOPSIS
Increments Fabric Recorder's version.

.DESCRIPTION
Fabric Recorder is one crate, fabric_recorder: this increments its version, the patch, or the minor or major with
-minor or -major. (It's written as Fabric UI's and Fabric Media's are, which keep a version for each of their many
crates, so the three libraries are published the same way.) In versions before 1.0 a minor version is a breaking
change, and after 1.0 a major one is.

Publish.ps1 runs this when a commit changes code, with -SkipIncremented.

.PARAMETER Crates
The crate to increment, fabric_recorder (the default).

.PARAMETER major
Increment the major version and reset the minor and patch to 0.

.PARAMETER minor
Increment the minor version and reset the patch to 0.

.PARAMETER SkipIncremented
Leave the crate alone when it was already incremented since the last commit by as much as is asked now: it isn't published until
committed, so once is enough. Publish.ps1 uses this, so running it again before a
commit goes ahead (one cancelled or failed) increments nothing twice. A crate incremented by less (a patch, when a minor
is asked now) is incremented from its version in the last commit, so a breaking change found after a cancelled commit
still gets its minor or major. A crate new since the last commit is left at the version it's written with, which it's
first published as.
#>
Param (
    [string[]]$Crates = @(),
    [Switch]$major,
    [Switch]$minor,
    [Switch]$SkipIncremented
)
$ErrorActionPreference = 'Stop'
# Exit codes are checked here, after each program: one ending non-zero on purpose (git show of a file new since the
# last commit) mustn't throw, as it does where whatever runs this turned this on (Task Proxy's commit script does)
$PSNativeCommandUseErrorActionPreference = $false

$root = Split-Path $PSScriptRoot -Parent
$workspace = Join-Path $root 'Cargo.toml'
$rgxVersion = '(?m)^(version\s*=\s*")([0-9]+)\.([0-9]+)\.([0-9]+)(")'

# The crates and their manifests: fabric_recorder is the workspace's root package, and the others are its members as
# Cargo resolves them (globs, comments and all), each in its folder. Each manifest is named by its place under $root, so the root package's is
# the workspace's, written once with both changes.
# (Paths as they are: a folder named with [ ] is never read as a wildcard)
$workspaceText = Get-Content -LiteralPath $workspace -Raw
$global:LASTEXITCODE = 0
$json = cargo metadata --no-deps --format-version 1 --manifest-path $workspace
if ($LASTEXITCODE) { throw "cargo metadata failed with exit code $LASTEXITCODE for $workspace; nothing was changed." }
$metadata = ($json -join "`n") | ConvertFrom-Json
$manifests = [ordered]@{}
$packages = foreach ($package in $metadata.packages) {
    # (A crate never published, publish = false, has no version to increment: the end-to-end tests')
    if ($null -ne $package.publish -and -not @($package.publish).Count) { continue }
    $folder = [IO.Path]::GetRelativePath($metadata.workspace_root, (Split-Path $package.manifest_path -Parent))
    [pscustomobject]@{ Name = $package.name; Manifest = if ($folder -eq '.') { $workspace } else { Join-Path $root $folder 'Cargo.toml' } }
}
# The root package first, then the members by name
foreach ($crate in @($packages | Sort-Object { $_.Manifest -ne $workspace }, Name)) { $manifests[$crate.Name] = $crate.Manifest }
if (-not $manifests.Count) { throw "No crates were found in $workspace; nothing was changed." }

# The crates each depends on, from its [dependencies] and [target.*.dependencies] (not its dev-dependencies, which
# those using it never get, nor the root manifest's [workspace.dependencies], which only gives every member's version)
function Get-Dependencies([string]$text) {
    $names = @()
    $section = ''
    foreach ($line in $text -split "`n") {
        if ($line -match '^\s*\[([^\]]+)\]') { $section = $Matches[1]; continue }
        if ($section -match '(^|\.)dependencies$' -and $section -notmatch 'dev-dependencies' -and $section -notmatch '^\s*workspace\.' -and $line -match '^\s*(fabric_\w+)\b') { $names += $Matches[1] }
    }
    return $names
}
$dependents = @{}
foreach ($crate in $manifests.Keys) {
    foreach ($dependency in Get-Dependencies (Get-Content -LiteralPath $manifests[$crate] -Raw)) {
        if (-not $dependents[$dependency]) { $dependents[$dependency] = @() }
        $dependents[$dependency] += $crate
    }
}

$named = @(if ($Crates.Count) { $Crates | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ } } else { $manifests.Keys })
foreach ($crate in $named) { if (-not $manifests.Contains($crate)) { throw "There is no crate named $crate. The crates are $(@($manifests.Keys) -join ', ')." } }

# What each crate is incremented by: those named as asked, and with a breaking change, those depending on them (and on
# those) the same, since a crate handing on a dependency's types changes its own API with it
$kind = if ($major) { 'major' } elseif ($minor) { 'minor' } else { 'patch' }
$bumps = [ordered]@{}
foreach ($crate in $named) { $bumps[$crate] = $kind }
if ($major -or $minor) {
    $queue = [System.Collections.Generic.Queue[string]]::new([string[]]$named)
    while ($queue.Count) {
        foreach ($dependent in @($dependents[$queue.Dequeue()])) {
            if ($dependent -and -not $bumps.Contains($dependent)) { $bumps[$dependent] = $kind; $queue.Enqueue($dependent) }
        }
    }
}

# A manifest's package version, from its text
function Get-Version([string]$text) {
    $found = [regex]::Match($text, $rgxVersion)
    if ($found.Success) { "$($found.Groups[2].Value).$($found.Groups[3].Value).$($found.Groups[4].Value)" }
}
# Whether $now is $was incremented by at least $bump (patch, minor or major)
function Test-Incremented([string]$was, [string]$now, [string]$bump) {
    $a = [int[]]($was -split '\.')
    $b = [int[]]($now -split '\.')
    switch ($bump) {
        'major' { return $b[0] -gt $a[0] }
        'minor' { return $b[0] -gt $a[0] -or ($b[0] -eq $a[0] -and $b[1] -gt $a[1]) }
        default { return [version]$now -gt [version]$was }
    }
}
# The version a crate is incremented from, when not its manifest's (incremented by less than asked since the last commit)
$from = @{}
if ($SkipIncremented) {
    $global:LASTEXITCODE = 0
    git -C $root --no-optional-locks rev-parse --verify --quiet HEAD *> $null
    $hasCommit = -not $LASTEXITCODE
    $global:LASTEXITCODE = 0
    foreach ($crate in @($bumps.Keys)) {
        $path = $manifests[$crate]
        $relative = [IO.Path]::GetRelativePath($root, $path).Replace('\', '/')
        $global:LASTEXITCODE = 0
        $committed = git -C $root --no-optional-locks show "HEAD:$relative" 2>$null
        if ($LASTEXITCODE) {
            $global:LASTEXITCODE = 0
            # A crate new since the last commit isn't published yet: it goes out at the version it's written with, so
            # it's left alone (incremented, it went up again on every run before the commit). With no commit yet,
            # nothing to compare with
            if ($hasCommit) {
                Write-Host "${crate}: new since the last commit, left at its version" -ForegroundColor DarkGray
                $bumps.Remove($crate)
            }
            continue
        }
        $was = Get-Version ($committed -join "`n")
        $now = Get-Version (Get-Content -LiteralPath $path -Raw)
        if (-not $was -or -not $now -or $was -eq $now) { continue }
        if (Test-Incremented $was $now $bumps[$crate]) {
            Write-Host "${crate}: $now already, from $was in the last commit" -ForegroundColor DarkGray
            $bumps.Remove($crate)
        } else {
            $from[$crate] = $was
        }
    }
    if (-not $bumps.Count) { Write-Host 'Every crate to increment was incremented already.' -ForegroundColor Yellow }
}

# Every manifest is read and checked before any is written, so a problem changes nothing
$writes = [ordered]@{}
$newVersions = [ordered]@{}
foreach ($crate in $bumps.Keys) {
    $path = $manifests[$crate]
    $text = if ($writes.Contains($path)) { $writes[$path] } else { Get-Content -LiteralPath $path -Raw }
    # The package's version: the first line starting with version, which is in [package]
    $found = [regex]::Match($text, $rgxVersion)
    if (-not $found.Success) { throw "No version was found in $path; nothing was changed." }
    $old = "$($found.Groups[2].Value).$($found.Groups[3].Value).$($found.Groups[4].Value)"
    $base = if ($from.Contains($crate)) { $from[$crate] } else { $old }
    $vmajor, $vminor, $vpatch = [int[]]($base -split '\.')
    switch ($bumps[$crate]) {
        'major' { $vmajor++; $vminor = 0; $vpatch = 0 }
        'minor' { $vminor++; $vpatch = 0 }
        default { $vpatch++ }
    }
    $version = "$vmajor.$vminor.$vpatch"
    $newVersions[$crate] = $version
    Write-Host "${crate}: $old -> $version" -ForegroundColor Green
    $writes[$path] = $text.Substring(0, $found.Index) + $found.Groups[1].Value + $version + $found.Groups[5].Value + $text.Substring($found.Index + $found.Length)
}
# The version the others depend on each crate at, for those others depend on (a crate in another's dependencies
# must be in [workspace.dependencies], which gives the version)
$workspaceNew = if ($writes.Contains($workspace)) { $writes[$workspace] } else { $workspaceText }
foreach ($crate in $newVersions.Keys) {
    $rgxDependency = "(?m)^($crate\s*=\s*\{[^}\n]*version\s*=\s*"")([0-9.]+)("")"
    if (-not [regex]::IsMatch($workspaceNew, $rgxDependency)) {
        if ($dependents[$crate]) { throw "$crate's version wasn't found in [workspace.dependencies] of $workspace; nothing was changed." }
        continue
    }
    $workspaceNew = ([regex]$rgxDependency).Replace($workspaceNew, "`${1}$($newVersions[$crate])`${3}", 1)
}
if ($workspaceNew -ne $workspaceText) { $writes[$workspace] = $workspaceNew }

foreach ($path in $writes.Keys) {
    Set-Content -LiteralPath $path -Value $writes[$path] -NoNewline -Encoding utf8NoBOM
    Write-Host "Updated - $path" -ForegroundColor Green
}
