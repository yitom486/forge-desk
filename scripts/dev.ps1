#Requires -Version 7.0
# Launch the local desktop developer build. The GUI owns its watcher and
# stops watching when closed. No terminal or background service is needed.
[CmdletBinding()]
param(
    [Parameter(Position = 0)][string]$Workspace = (Split-Path -Parent $PSScriptRoot),
    [switch]$BuildOnly
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\debug\forge-desk-dev-a.exe'
$project = Get-Item -LiteralPath $Workspace
if (-not $project.PSIsContainer) { throw 'Workspace must be a directory.' }
if (Get-Process -Name 'forge-desk-dev-a','forge-desk-dev-b' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and (Split-Path -Parent $_.Path) -eq (Split-Path -Parent $exe) }) {
    throw 'A developer window is already watching this checkout.'
}
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $exe) | Out-Null
$info = [System.Diagnostics.ProcessStartInfo]::new()
$info.FileName = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source
$info.WorkingDirectory = $root
$info.UseShellExecute = $false
$info.CreateNoWindow = $true
$info.RedirectStandardError = $true
$info.RedirectStandardOutput = $true
foreach ($arg in @('rustc','--locked','--profile','dev-fast','--features','dev-reload','--bin','forge-desk','--',"--emit=link=$exe")) {
    $info.ArgumentList.Add($arg)
}
$proc = [System.Diagnostics.Process]::Start($info)
try {
    $output = $proc.StandardOutput.ReadToEndAsync()
    $errors = $proc.StandardError.ReadToEndAsync()
    $proc.WaitForExit()
    if ($proc.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw ($errors.Result + $output.Result)
    }
} finally {
    $proc.Dispose()
}
if ($BuildOnly) {
    Write-Output $exe
} else {
    $app = [System.Diagnostics.ProcessStartInfo]::new()
    $app.FileName = $exe
    $app.WorkingDirectory = $root
    $app.UseShellExecute = $false
    $app.ArgumentList.Add('--dev-watch')
    $app.ArgumentList.Add($project.FullName)
    [System.Diagnostics.Process]::Start($app).Dispose()
}
