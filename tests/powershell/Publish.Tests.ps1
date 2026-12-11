# PowerShell/Publish.ps1 and the IncrementVersion.ps1 it runs, in a made-up crate in a git repo in a temporary folder,
# never in this repo. They need cargo and git, as Publish itself does. Run with PowerShell/TestScripts.ps1.

BeforeAll {
    $root = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
    $scripts = Join-Path $root 'PowerShell'
    $temps = [System.Collections.Generic.List[string]]::new()

    <# Runs a program to its end, and gives its exit code and output. #>
    function Invoke-Program([string]$File, [string[]]$Arguments = @(), [string]$WorkingDirectory) {
        $info = [System.Diagnostics.ProcessStartInfo]::new($File)
        foreach ($argument in $Arguments) { $info.ArgumentList.Add($argument) }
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
        [pscustomobject]@{ Code = $process.ExitCode; Output = $output.Result + $errors.Result }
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

    It "a change to the scripts' tests alone changes no version" {
        $dir = New-Crate '2.3.4' 'Library'
        Write-File $dir 'tests/powershell/Example.Tests.ps1' "# A test of the scripts`n"
        $result = Invoke-Publish $dir
        $result.Code | Should -Be 0 -Because $result.Output
        $result.Output | Should -MatchExactly (Text 'No code changed, so no version change.')
        Read-File $dir 'Cargo.toml' | Should -BeExactly (Get-Manifest '2.3.4')
    }
}
