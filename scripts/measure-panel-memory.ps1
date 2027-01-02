# Run from the repository root. Pass a saved test executable to compare revisions.
[CmdletBinding()]
param(
    [string] $TestBinary,
    [long] $CpuMask = 0,
    [ValidateSet('large_panel_timings', 'million_directory_timings', 'shared_selection_timings', 'interactive_panel_timings', 'interactive_sort_timings')]
    [string] $Benchmark = 'large_panel_timings'
)

$ErrorActionPreference = 'Stop'
if (-not $TestBinary) {
    $build = cargo test --locked --bin mcommander --no-run --message-format=json-render-diagnostics --config 'profile.test.package.mcommander.opt-level=2'
    if ($LASTEXITCODE) { throw "Cargo failed ($LASTEXITCODE)" }
    $TestBinary = $build | ConvertFrom-Json | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'mcommander' -and $_.profile.test -and $_.executable
    } | Select-Object -Last 1 -ExpandProperty executable
}
if (-not $TestBinary) { throw 'Test executable not found' }

$log = [IO.Path]::GetTempFileName()
$err = [IO.Path]::GetTempFileName()
try {
    $process = Start-Process -FilePath (Resolve-Path -LiteralPath $TestBinary).Path -WindowStyle Hidden -PassThru `
        -ArgumentList "$Benchmark --ignored --nocapture --test-threads=1" `
        -RedirectStandardOutput $log -RedirectStandardError $err
    if ($CpuMask) { $process.ProcessorAffinity = [IntPtr] $CpuMask }
    $peak = $privateBytes = 0L
    while (-not $process.HasExited) {
        $process.Refresh()
        $peak = [Math]::Max($peak, $process.PeakWorkingSet64)
        $privateBytes = [Math]::Max($privateBytes, $process.PrivateMemorySize64)
        Start-Sleep -Milliseconds 10
    }
    $process.WaitForExit()
    Get-Content -LiteralPath $log, $err
    if ($process.ExitCode -or -not (Select-String -LiteralPath $log -SimpleMatch '1 passed' -Quiet)) {
        throw 'Expected one successful panel benchmark'
    }
    'Peak working set {0:F2} MiB, sampled private bytes {1:F2} MiB' -f ($peak / 1MB), ($privateBytes / 1MB)
} finally {
    Remove-Item -LiteralPath $log, $err
}
