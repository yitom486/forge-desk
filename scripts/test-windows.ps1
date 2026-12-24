# Run from PowerShell without creating console windows for Cargo or its test runners.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$cargo = (Get-Command cargo.exe -CommandType Application | Select-Object -First 1).Source

function Invoke-ForgeDeskCargo {
    param([string] $Arguments, [string] $Peer)
    $start = [System.Diagnostics.ProcessStartInfo]::new($cargo, $Arguments)
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    if ($Peer) {
        $start.EnvironmentVariables['FORGEDESK_TEST_CODEX'] = $Peer
    }
    $process = [System.Diagnostics.Process]::Start($start)
    try {
        # Drain both pipes concurrently so warnings cannot block a test.
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        $process.WaitForExit()
        if ($output.Result) { Write-Output $output.Result }
        if ($errors.Result) { [Console]::Error.Write($errors.Result) }
        if ($process.ExitCode -ne 0) {
            throw "cargo $Arguments failed ($($process.ExitCode))"
        }
    } finally {
        $process.Dispose()
    }
}

Write-Output 'Building local Codex and ACP test programs...'
Invoke-ForgeDeskCargo 'install --quiet --locked acp-client --version =0.1.3 --debug --force --root target/test-peer --features test-agent,codex --bin codex-test-server --bin acp-test-agent --target-dir target/test-peer/build'
Write-Output 'Running ForgeDesk tests...'
Invoke-ForgeDeskCargo 'test --quiet --locked --features ui-tests,dev-reload -- --include-ignored --test-threads=1' -Peer (Join-Path $root 'target\test-peer\bin\codex-test-server.exe')
