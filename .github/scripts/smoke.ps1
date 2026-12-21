# Starts the built NextIDE as a user does: a solution opened, twice in a row (the second start
# has a recent project: the taskbar list, the tray icon, the crash watchdog all run), then asked
# to quit. Fails when it stops on its own, does not answer, or does not quit normally.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) 'nextide-smoke'
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
$sample = New-Item -ItemType Directory -Force (Join-Path $root 'Sample')
Set-Content (Join-Path $sample 'Sample.csproj') '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>'
Set-Content (Join-Path $sample 'Program.cs') 'System.Console.WriteLine("Hello");'
$env:NEXTIDE_HOME = Join-Path $root 'home'
New-Item -ItemType Directory -Force $env:NEXTIDE_HOME | Out-Null
$runs = Join-Path $env:NEXTIDE_HOME 'workspace/runs'
$log = Join-Path $env:NEXTIDE_HOME 'workspace/logs/crash.log'

foreach ($start in 1, 2) {
    $process = Start-Process $Exe -ArgumentList '--open', "`"$(Join-Path $sample 'Sample.csproj')`"" -PassThru
    $null = $process.Handle # keeps the exit code readable
    if ($process.WaitForExit(20000)) {
        if (Test-Path $log) { Get-Content $log }
        throw ('Start {0}: NextIDE stopped on its own, exit code 0x{1:X8}' -f $start, $process.ExitCode)
    }
    Write-Host "Start ${start}: running after 20 s"
    Start-Process $Exe -ArgumentList '--quit-others' -Wait
    if (-not $process.WaitForExit(20000)) {
        $title = (Get-Process -Id $process.Id).MainWindowTitle
        Stop-Process -Id $process.Id -Force
        throw "Start ${start}: NextIDE did not quit when asked (window: '$title')"
    }
    if ($process.ExitCode -ne 0) { throw ('Start {0}: exit code 0x{1:X8}' -f $start, $process.ExitCode) }
    if (Get-ChildItem $runs -ErrorAction SilentlyContinue) { throw "Start ${start}: it did not quit normally (its run record is left)" }
    Write-Host "Start ${start}: quit normally"
}
if (Test-Path $log) { Get-Content $log; throw 'An internal error was written in crash.log' }
