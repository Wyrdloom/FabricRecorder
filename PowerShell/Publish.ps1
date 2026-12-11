<#
.SYNOPSIS
Prepares a commit of Fabric Recorder: updates its Rust dependencies, runs its tests, and then increments its version when its code changed.

.DESCRIPTION
Select this script in Task Proxy's Git Controller (Run Before Commit) to run it before every commit. If any step fails,
the commit is cancelled.

Fabric Recorder is one crate, fabric_recorder: a commit that changes its code gets a new version. Files in .taskproxy/,
PowerShell/ and e2e/ (the end-to-end tests, never published), Markdown files, Cargo.lock, what its exclude leaves out of the crate, and a Cargo.toml changed only in
its version change no version. IncrementVersion.ps1 increments it, leaving it alone when it was already incremented
since the last commit by as much as -Version asks (by a Publish whose commit didn't go ahead), so running this again
before committing increments nothing twice.

.PARAMETER Version
Which part of the version to increment (patch, minor or major).

.PARAMETER All
Run every step whatever changed, incrementing the version.

.PARAMETER DryRun
Only report the changed files and the steps that would run. Changes nothing.

.PARAMETER SkipCargoUpdate
Do not run cargo update, so Cargo.lock keeps the dependency versions it has.

.PARAMETER SkipTests
Do not run the tests.

.PARAMETER SkipIncrementVersion
Leave the version as it is.
#>
[CmdletBinding()]
param(
    [ValidateSet('patch', 'minor', 'major')]
    [string]$Version = 'patch',
    [switch]$All,
    [switch]$DryRun,
    [switch]$SkipCargoUpdate,
    [switch]$SkipTests,
    [switch]$SkipIncrementVersion
)
$ErrorActionPreference = 'Stop'

# A Publish that fails leaves everything it printed in .logs (which git ignores), so the failure can be read after the
# terminal is gone. Each Publish starts by clearing the logs before it, and one that passes leaves none.
$publishLogs = Join-Path (Split-Path $PSScriptRoot -Parent) '.logs'
if (Test-Path -LiteralPath $publishLogs) { Get-ChildItem -LiteralPath $publishLogs -Force | Remove-Item -Recurse -Force }
$null = New-Item -ItemType Directory -Force -Path $publishLogs
$publishLog = Join-Path $publishLogs ('publish-{0:yyyy-MM-dd-HHmmss}.log' -f (Get-Date))
$null = Start-Transcript -LiteralPath $publishLog -UseMinimalHeader
# While the log is kept, PowerShell takes what programs print to stderr (cargo's progress, git's notes) for errors
# and shows it red. Show it plain; a real failure stops at the trap, which shows red again.
$publishErrorStyle = $PSStyle.Formatting.Error
$PSStyle.Formatting.Error = ''
trap {
    $PSStyle.Formatting.Error = $publishErrorStyle
    $null = Stop-Transcript
    Add-Content -LiteralPath $publishLog -Value ($_ | Out-String)
    Write-Host "Publish failed. What it printed is in $publishLog" -ForegroundColor Red
    break
}
function Complete-PublishLog {
    $PSStyle.Formatting.Error = $publishErrorStyle
    $null = Stop-Transcript
    Remove-Item -LiteralPath $publishLog -Force -ErrorAction SilentlyContinue
}
# Exit codes are checked here, after each program: one ending non-zero on purpose (git show of a file new since the
# last commit) mustn't throw, as it does where whatever runs this turned this on (Task Proxy's commit script does)
$PSNativeCommandUseErrorActionPreference = $false

# Some steps clear the screen when they start, which would hide what the earlier steps did.
function Clear-Host { }

$root = Split-Path $PSScriptRoot -Parent

function Invoke-Check([string]$Name, [scriptblock]$Command) {
    Write-Host "== $Name" -ForegroundColor Cyan
    if ($DryRun) { return }
    # (As it is: a folder named with [ ] is never read as a wildcard)
    # (Back with Set-Location -LiteralPath: Pop-Location reads [ ] in a folder's name as a wildcard, 2026-12-10)
    $startedIn = (Get-Location).ProviderPath
    Set-Location -LiteralPath $root
    try {
        $global:LASTEXITCODE = 0
        # (Its errors are read with its output, as text: a program's stderr run in a script block was written to the
        # log twice, 2026-12-08)
        & ([scriptblock]::Create("$Command 2>&1")) | ForEach-Object { "$_" } | Out-Host
        if ($LASTEXITCODE) { throw "$Name failed with exit code $LASTEXITCODE." }
    }
    finally {
        Set-Location -LiteralPath $startedIn
    }
}

# Checks that don't need each other's results, run at the same time: each in a PowerShell of its own, from the repository's
# root, with this one's environment, given as @{ Name; Command } (PowerShell, as text). Each one's output is shown once it
# ends, in the order given, so outputs never interleave, and every one that failed is named when Publish fails.
function Invoke-Together([object[]]$Checks) {
    $Checks = @($Checks | Where-Object { $_ })
    if ($Checks.Count -eq 0) { return }
    if ($DryRun) {
        foreach ($check in $Checks) { Write-Host "== $($check.Name)" -ForegroundColor Cyan }
        return
    }
    # PowerShell for them: pwsh where it's installed, else Proxy Terminal's proxsh, else this one
    $shell = (Get-Command pwsh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
    if (-not $shell) { $shell = (Get-Command proxsh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source }
    if (-not $shell) { $shell = (Get-Process -Id $PID).Path }
    $work = [System.IO.Directory]::CreateTempSubdirectory('publish-checks-').FullName
    $here = $root
    try {
        $started = for ($at = 0; $at -lt $Checks.Count; $at++) {
            $check = $Checks[$at]
            $script = Join-Path $work "check-$at.ps1"
            # (Its errors are read with its output, as text, as Invoke-Check reads them)
            Set-Content -LiteralPath $script -Value @(
                "Set-Location -LiteralPath $(ConvertTo-Quoted $here)"
                '$global:LASTEXITCODE = 0'
                "& { $($check.Command) } 2>&1 | ForEach-Object { `"`$_`" }"
                'exit $LASTEXITCODE'
            )
            Write-Host "== $($check.Name) (started)" -ForegroundColor Cyan
            $output = Join-Path $work "check-$at.out"
            $errors = Join-Path $work "check-$at.err"
            $process = Start-Process -FilePath $shell -ArgumentList "-NoProfile -NonInteractive -File `"$script`"" -RedirectStandardOutput $output -RedirectStandardError $errors -PassThru -NoNewWindow
            [pscustomobject]@{ Name = $check.Name; Output = $output; Errors = $errors; Process = $process }
        }
        $failed = foreach ($run in $started) {
            $run.Process.WaitForExit()
            Write-Host "== $($run.Name)" -ForegroundColor Cyan
            foreach ($file in $run.Output, $run.Errors) {
                if ((Test-Path -LiteralPath $file) -and (Get-Item -LiteralPath $file).Length -gt 0) { Get-Content -LiteralPath $file | Out-Host }
            }
            if ($run.Process.ExitCode) { "$($run.Name) failed with exit code $($run.Process.ExitCode)." }
        }
        if ($failed) {
            # (Each on a line of its own, as the error's own text is wrapped)
            foreach ($line in $failed) { Write-Host $line -ForegroundColor Red }
            throw ($failed -join ' ')
        }
    }
    finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# Text as a PowerShell string that reads as it is.
function ConvertTo-Quoted([string]$Text) { "'" + $Text.Replace("'", "''") + "'" }

# A file's text in the last commit, or $null when it isn't there (a new file, or no commit yet).
function Get-CommittedText([string]$File) {
    $global:LASTEXITCODE = 0
    $text = git -C $root --no-optional-locks show "HEAD:$File" 2>$null
    if ($LASTEXITCODE) { $global:LASTEXITCODE = 0; return $null }
    return ($text -join "`n")
}

# A manifest's text without the versions IncrementVersion.ps1 writes: its package's version, and those in
# [workspace.dependencies].
function Get-ManifestWithoutVersions([string]$Text) {
    $section = ''
    $lines = foreach ($line in ($Text -replace "`r`n", "`n") -split "`n") {
        if ($line -match '^\s*\[([^\]]+)\]') { $section = $Matches[1].Trim() }
        elseif ($section -eq 'package') { $line = $line -replace '^(\s*version\s*=\s*")[^"]*(")', '$1$2' }
        elseif ($section -eq 'workspace.dependencies') { $line = $line -replace '^(\s*fabric_\w+\s*=\s*\{[^}]*\bversion\s*=\s*")[^"]*(")', '$1$2' }
        $line
    }
    return ($lines -join "`n").TrimEnd()
}

# Whether $File is a Cargo.toml changed in nothing but those versions since the last commit.
function Test-VersionsOnly([string]$File) {
    if ((Split-Path $File -Leaf) -ne 'Cargo.toml') { return $false }
    $path = Join-Path $root $File
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
    $committed = Get-CommittedText $File
    if ($null -eq $committed) { return $false }
    return (Get-ManifestWithoutVersions (Get-Content -LiteralPath $path -Raw)) -ceq (Get-ManifestWithoutVersions $committed)
}

# The patterns a crate's manifest leaves out of it ([package] exclude).
function Get-Excludes([string]$Manifest) {
    $text = (Get-Content -LiteralPath $Manifest -Raw) -replace "`r`n", "`n"
    $package = [regex]::Match($text, '(?ms)^\s*\[package\]\s*$(.*?)(?=^\s*\[|\z)')
    if (-not $package.Success) { return @() }
    $exclude = [regex]::Match($package.Groups[1].Value, '(?ms)^\s*exclude\s*=\s*\[(.*?)\]')
    if (-not $exclude.Success) { return @() }
    return @([regex]::Matches($exclude.Groups[1].Value, '"([^"]*)"') | ForEach-Object { $_.Groups[1].Value })
}

# Whether $Path (relative to its crate's folder, with /) is left out by one of $Patterns, as Cargo reads them (as
# .gitignore does): a pattern with a / before its end is from the crate's folder, one without names a file or folder
# anywhere in it, and one ending with / only folders.
function Test-Excluded([string]$Path, [string[]]$Patterns) {
    $parts = $Path.Split('/')
    foreach ($pattern in $Patterns) {
        $folders = $pattern.EndsWith('/')
        $p = $pattern.TrimEnd('/')
        $anchored = $p.Contains('/')
        $p = $p.TrimStart('/')
        if (-not $p) { continue }
        $count = if ($folders) { $parts.Count - 1 } else { $parts.Count }
        for ($k = 1; $k -le $count; $k++) {
            $name = if ($anchored) { $parts[0..($k - 1)] -join '/' } else { $parts[$k - 1] }
            if ($name -clike $p) { return $true }
        }
    }
    return $false
}

# The files this commit changes, as git reports them (read only: --no-optional-locks keeps git status from refreshing
# the index), leaving out what changes no version. A file renamed is a change where it was and where it is, so the crate
# it left gets a new version as well as the one it joined.
function Get-CodeChanges {
    $global:LASTEXITCODE = 0
    $raw = git -C $root --no-optional-locks status --porcelain=v1 -z --untracked-files=all
    if ($LASTEXITCODE) { throw "git status failed with exit code $LASTEXITCODE." }
    $fields = ($raw -join "`0").Split([char]0, [StringSplitOptions]::RemoveEmptyEntries)
    $files = @()
    for ($i = 0; $i -lt $fields.Count; $i++) {
        $status = $fields[$i].Substring(0, 2)
        $files += $fields[$i].Substring(3)
        # (A rename or copy is followed by the path it came from: a renamed file is gone from there, and a copied one is
        # left as it was)
        if ($status -match '[RC]') {
            $i++
            if ($status -match 'R') { $files += $fields[$i] }
        }
    }
    $files = @($files | Where-Object { $_ -notmatch '^(\.taskproxy|PowerShell|tests/powershell|e2e)/' -and $_ -notmatch '\.md$' -and $_ -ne 'Cargo.lock' })
    if (-not $files.Count) { return @() }
    # Files a crate leaves out of itself, and manifests changed only in their versions
    $crates = @(Get-WorkspaceCrates | Sort-Object { $_.Folder.Length } -Descending)
    $excludes = @{}
    foreach ($crate in $crates) { $excludes[$crate.Folder] = @(Get-Excludes (Join-Path $root $crate.Folder 'Cargo.toml')) }
    return @($files | Where-Object {
            $file = $_
            $crate = $crates | Where-Object { -not $_.Folder -or $file.StartsWith("$($_.Folder)/", [StringComparison]::Ordinal) } | Select-Object -First 1
            $inCrate = if ($crate -and $crate.Folder) { $file.Substring($crate.Folder.Length + 1) } else { $file }
            -not ($crate -and (Test-Excluded $inCrate $excludes[$crate.Folder])) -and -not (Test-VersionsOnly $file)
        })
}

# The workspace's crates as Cargo resolves its members (globs, comments and all): each one's name and its folder
# relative to the workspace's root, with / between folder names ('' for the root package, fabric_recorder).
function Get-WorkspaceCrates {
    $global:LASTEXITCODE = 0
    $json = cargo metadata --no-deps --format-version 1 --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE) { throw "cargo metadata failed with exit code $LASTEXITCODE, so the crates the changes belong to aren't known." }
    $metadata = ($json -join "`n") | ConvertFrom-Json
    foreach ($package in $metadata.packages) {
        $folder = [IO.Path]::GetRelativePath($metadata.workspace_root, (Split-Path $package.manifest_path -Parent)).Replace('\', '/')
        [pscustomobject]@{ Name = $package.name; Folder = if ($folder -eq '.') { '' } else { $folder } }
    }
}

# The crates the changed files belong to: each file is the crate's whose folder holds it most closely (a crate nested
# in another's folder takes its own files), and everything outside the members' folders is the root package's.
function Get-ChangedCrates([string[]]$Files) {
    $all = @(Get-WorkspaceCrates)
    $rootCrate = ($all | Where-Object { -not $_.Folder } | Select-Object -First 1).Name
    if (-not $rootCrate) { $rootCrate = 'fabric_recorder' }
    $members = @($all | Where-Object { $_.Folder } | Sort-Object { $_.Folder.Length } -Descending)
    $crates = foreach ($file in $Files) {
        $member = $members | Where-Object { $file.StartsWith("$($_.Folder)/", [StringComparison]::Ordinal) } | Select-Object -First 1
        if ($member) { $member.Name } else { $rootCrate }
    }
    return @($crates | Select-Object -Unique)
}

# What crates.io checks only as a crate is uploaded, checked for every crate first (2026-12-04: a keyword holding part of
# fabric_wav's description stopped the first publish partway): a description and licence, at most five keywords, each
# at most 20 characters of letters, digits, _, - and +, starting with a letter or digit, and at most five categories.
function Assert-PublishDetails {
    $global:LASTEXITCODE = 0
    $json = cargo metadata --no-deps --format-version 1 --manifest-path (Join-Path $root 'Cargo.toml')
    if ($LASTEXITCODE) { throw "cargo metadata failed with exit code $LASTEXITCODE." }
    $problems = foreach ($package in (($json -join "`n") | ConvertFrom-Json).packages) {
        $name = $package.name
        if (-not "$($package.description)".Trim()) { "${name}: it has no description." }
        if (-not $package.license -and -not $package.license_file) { "${name}: it has no licence." }
        $keywords = @($package.keywords)
        if ($keywords.Count -gt 5) { "${name}: $($keywords.Count) keywords, and crates.io takes at most 5." }
        foreach ($keyword in $keywords) {
            if ($keyword -cnotmatch '^[A-Za-z0-9][A-Za-z0-9_+-]{0,19}$') { "${name}: the keyword '$keyword' isn't one crates.io takes (at most 20 letters, digits, _, - or +)." }
        }
        if (@($package.categories).Count -gt 5) { "${name}: more than 5 categories." }
    }
    if ($problems) { throw "crates.io would refuse these:`n$($problems -join "`n")" }
}

$changes = @(Get-CodeChanges)
$changes | ForEach-Object { Write-Host "  $_" -ForegroundColor DarkGray }
if (-not $All -and -not $changes.Count) {
    Write-Host 'No code changed, so no version change.' -ForegroundColor Yellow
    Complete-PublishLog
    Write-Host 'Ready to commit.' -ForegroundColor Green
    return
}
# First, so the tests use the updated dependencies (security fixes such as the ones Dependabot reports).
if (-not $SkipCargoUpdate) { Invoke-Check "Update Fabric Recorder's Rust dependencies" { cargo update } }
Invoke-Check "Check Fabric Recorder's details for crates.io" { Assert-PublishDetails }
if (-not $SkipTests) {
    # The unit tests need nothing outside the repository (ffmpeg is a stand-in in them); then the same checks against
    # this computer's ffmpeg, on this computer only (never in CI), which fail when it's missing.
    # The scripts' own tests (tests/powershell, with Pester), on this computer only
    # All at once (Invoke-Together)
    Invoke-Together @(
        if (Test-Path -LiteralPath (Join-Path $root 'tests/powershell')) { @{ Name = "Run the scripts' tests"; Command = "& $(ConvertTo-Quoted (Join-Path $root 'PowerShell/TestScripts.ps1'))" } }
        @{ Name = "Run Fabric Recorder's unit tests"; Command = 'cargo test -p fabric_recorder' }
        @{ Name = "Run Fabric Recorder's end-to-end tests"; Command = 'cargo test -p fabric_recorder_e2e' }
    )
}
# Last, once everything has passed, so a Publish that fails leaves the versions alone.
if (-not $SkipIncrementVersion) {
    $crates = if ($All) { @() } else { @(Get-ChangedCrates $changes) }
    Write-Host "== Increment the $Version version of $(if ($crates.Count) { $crates -join ', ' } else { 'every crate' })" -ForegroundColor Cyan
    if (-not $DryRun) {
        # (Those incremented as much since the last commit are left as they are)
        $arguments = @{ SkipIncremented = $true }
        if ($crates.Count) { $arguments.Crates = $crates }
        if ($Version -eq 'major') { $arguments.major = $true }
        if ($Version -eq 'minor') { $arguments.minor = $true }
        $global:LASTEXITCODE = 0
        & (Join-Path $PSScriptRoot 'IncrementVersion.ps1') @arguments
        if ($LASTEXITCODE) { throw "Incrementing the version failed with exit code $LASTEXITCODE." }
    }
    # (Cargo.lock names the crates' own versions too: only this updates them, without touching dependencies)
    Invoke-Check 'Update the versions in Cargo.lock' { cargo update --workspace --offline }
}
Complete-PublishLog
Write-Host 'Ready to commit.' -ForegroundColor Green
