# PowerShell/Publish.ps1 and the IncrementVersion.ps1 it runs, in a made-up crate in a git repo in a temporary folder,
# never in this repo. They need cargo and git, as Publish itself does. Run with PowerShell/TestScripts.ps1.

BeforeAll {
    $root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
    $scripts = Join-Path $root 'PowerShell'
    $temps = [System.Collections.Generic.List[string]]::new()

    <# Output with PowerShell's error lines that wrap (`     | …` after the first) joined to the line before, so a message is
    matched whole however wide the terminal running the tests is (2026-12-11: one split across two lines in a narrow
    one). #>
    function Join-Wrapped([string]$Text) { $Text -replace '\r?\n[ \t]*(?:\x1b\[[0-9;]*m)*\|[ \t]*(?:\x1b\[[0-9;]*m)*(?=\S)', ' ' }
    <# Runs a program to its end, and gives its exit code and output. #>
    function Invoke-Program([string]$File, [string[]]$Arguments = @(), [string]$WorkingDirectory, [hashtable]$Environment = @{}) {
        $info = [System.Diagnostics.ProcessStartInfo]::new($File)
        foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
        foreach ($key in $Environment.Keys) { $info.Environment[$key] = [string]$Environment[$key] }
        $info.WorkingDirectory = $WorkingDirectory
        $info.UseShellExecute = $false
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        try { $process = [System.Diagnostics.Process]::Start($info) }
        catch { throw "Could not run $File, which these tests need: $($_.Exception.Message)" }
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(180000)) {
            $process.Kill($true)
            throw "$File $($Arguments -join ' ') was still running after 3 minutes."
        }
        $process.WaitForExit()
        [pscustomobject]@{ Code = $process.ExitCode; Output = (Join-Wrapped ($output.Result + $errors.Result)) }
    }
    function Write-File([string]$Dir, [string]$Path, [string]$Text) {
        $file = Join-Path $Dir $Path
        [void][System.IO.Directory]::CreateDirectory((Split-Path $file -Parent))
        [System.IO.File]::WriteAllText($file, $Text)
    }
    function Read-File([string]$Dir, [string]$Path) { [System.IO.File]::ReadAllText((Join-Path $Dir $Path)) }
    function Text([string]$Value) { [regex]::Escape($Value) }
    function Get-Manifest([string]$Version) {
        "[package]`nname = `"fabric_made_up`"`nversion = `"$Version`"`nedition = `"2021`"`ndescription = `"A crate made up for the scripts' tests`"`nlicense = `"MIT OR Apache-2.0`"`n"
    }
    <# A crate committed at this version, in a folder of this name, with the scripts. #>
    function New-Crate([string]$Version, [string]$Folder) {
        $parent = [System.IO.Directory]::CreateTempSubdirectory('library-scripts-tests-').FullName
        # The real path, as the scripts see their folder (macOS's temporary folder is behind a link).
        if (-not $IsWindows) { $parent = (& realpath $parent) }
        $temps.Add($parent)
        $dir = Join-Path $parent $Folder
        foreach ($name in 'Publish.ps1', 'IncrementVersion.ps1') { Write-File $dir "PowerShell/$name" (Read-File $scripts $name) }
        Write-File $dir 'Cargo.toml' (Get-Manifest $Version)
        Write-File $dir 'src/lib.rs' "pub fn one() -> u32 { 1 }`n"
        Write-File $dir '.gitignore' "/.logs/`n/target/`n"
        foreach ($arguments in @('init', '-q'), @('config', 'user.email', 'tests@example.com'), @('config', 'user.name', 'Tests'), @('config', 'commit.gpgsign', 'false'), @('add', '-A'), @('commit', '-q', '-m', 'first')) {
            $run = Invoke-Program 'git' $arguments $dir
            if ($run.Code) { throw "git $($arguments -join ' ') failed: $($run.Output)" }
        }
        $dir
    }
    function Invoke-Publish([string]$Dir, [string[]]$Arguments = @()) {
        Invoke-Program 'pwsh' (@('-NoProfile', '-NonInteractive', '-File', (Join-Path $Dir 'PowerShell' 'Publish.ps1'), '-SkipCargoUpdate', '-SkipTests') + $Arguments) $Dir
    }
}

AfterAll {
    foreach ($dir in $temps) { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
}

Describe 'Publish.ps1' {
    It 'increments a changed crate once, in a folder whose name has [ ] in it' {
        # (The folder was read as a wildcard, which no folder matched: Publish stopped at its first step, and
        # IncrementVersion.ps1 could not read or write the manifest)
        $dir = New-Crate '2.3.4' 'Library [old]'
        Write-File $dir 'src/lib.rs' "pub fn one() -> u32 { 2 }`n"
        $result = Invoke-Publish $dir
        $result.Code | Should -Be 0 -Because $result.Output
        $result.Output | Should -MatchExactly (Text 'Ready to commit.')
        Read-File $dir 'Cargo.toml' | Should -BeExactly (Get-Manifest '2.3.5')
        # Again before the commit: nothing is incremented twice
        $again = Invoke-Publish $dir
        $again.Code | Should -Be 0 -Because $again.Output
        Read-File $dir 'Cargo.toml' | Should -BeExactly (Get-Manifest '2.3.5')
    }

    # (A shell script stands in for cargo)
    It 'runs the tests at once, and names each that failed, leaving the version alone' -Skip:$IsWindows {
        $dir = New-Crate '2.3.4' 'Library'
        Write-File $dir 'src/lib.rs' "pub fn one() -> u32 { 2 }`n"
        $publish = Read-File $scripts 'Publish.ps1'
        $names = @([regex]::Matches($publish, "Name = `"([^`"]+)`"; Command = 'cargo test") | ForEach-Object { $_.Groups[1].Value })
        $names.Count | Should -BeGreaterThan 1
        # A cargo whose tests each log, then wait for all of them to have started (which they only do side by side),
        # then fail; anything else is the real cargo's
        $real = (Get-Command cargo -CommandType Application | Select-Object -First 1).Source
        $log = Join-Path $dir 'cargo.log'
        $bin = Join-Path $dir 'bin'
        Write-File $bin 'cargo' @"
#!/bin/sh
if [ "`$1" != test ]; then exec '$real' "`$@"; fi
echo "cargo `$*" >> '$log'
i=0
while [ `$(wc -l < '$log') -lt $($names.Count) ] && [ `$i -lt 1200 ]; do sleep 0.05; i=`$((i+1)); done
[ `$(wc -l < '$log') -ge $($names.Count) ] || exit 5
exit 7
"@
        [System.IO.File]::SetUnixFileMode((Join-Path $bin 'cargo'), [System.IO.UnixFileMode]'UserRead, UserWrite, UserExecute')
        $result = Invoke-Program 'pwsh' @('-NoProfile', '-NonInteractive', '-File', (Join-Path $dir 'PowerShell' 'Publish.ps1'), '-SkipCargoUpdate') $dir @{ PATH = "$bin$([System.IO.Path]::PathSeparator)$env:PATH" }
        $result.Code | Should -Not -Be 0
        @(Get-Content -LiteralPath $log).Count | Should -Be $names.Count
        foreach ($name in $names) { $result.Output | Should -MatchExactly (Text "$name failed with exit code 7.") }
        Read-File $dir 'Cargo.toml' | Should -BeExactly (Get-Manifest '2.3.4')
    }

    It "a change to the scripts' tests alone changes no version" {
        $dir = New-Crate '2.3.4' 'Library'
        Write-File $dir 'tests/powershell/Example.Tests.ps1' "# A test of the scripts`n"
        $result = Invoke-Publish $dir
        $result.Code | Should -Be 0 -Because $result.Output
        $result.Output | Should -MatchExactly (Text 'No code changed, so no version change.')
        Read-File $dir 'Cargo.toml' | Should -BeExactly (Get-Manifest '2.3.4')
    }
}
