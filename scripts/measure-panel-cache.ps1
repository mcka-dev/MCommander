# PowerShell 7, interactive Windows desktop. Only the test window receives input.
param(
    [Parameter(Mandatory)][string] $Exe,
    [ValidateSet('brief', 'thumbs')][string] $View = 'brief',
    [ValidateRange(4, 160)][int] $Count = 80,
    [ValidateRange(1, 10)][int] $Passes = 1,
    [switch] $Unc,
    [switch] $NoShots
)
$ErrorActionPreference = 'Stop'
$target = [IO.Path]::GetFullPath("$PSScriptRoot\..\target")
$root = "$target\cache-$([guid]::NewGuid().ToString('N'))"
if ($root.Contains(',')) { throw 'The input script requires a path without commas' }
$data = "$root\data"
$path = $data
if ($Unc) {
    $path = '\\localhost\' + $data[0] + '$' + $data.Substring(2)
    if (!(Test-Path -LiteralPath (Split-Path (Split-Path $path)))) { throw "Loopback share unavailable: $path" }
}
$ini = "$root\test.ini"
$steps = @('Wait:1200', 'Ctrl+T', 'Wait:600', "Shot:$root\start.png", 'Wait:1200')
$stages = @('start')
for ($i = 1; $i -le $Count * $Passes; $i++) {
    $name = 'dir-{0:D3}' -f (1 + ($i - 1) % $Count)
    $steps += "Text:cd $path\$name", 'Enter', 'Wait:350'
    if ($i -in (1, [int]($Count / 2)) -or $i % $Count -eq 0) {
        $stages += $i
        $steps += "Shot:$root\$i.png", 'Wait:1500'
    }
}
$steps += 'Ctrl+W', 'Wait:1000', "Shot:$root\closed.png", 'Wait:5000', 'Exit'
if ($NoShots) { $steps = $steps -replace '^Shot:.*$', 'Wait:500' }
if (($steps -join ',').Length -gt 31000) { throw 'Too many input steps for a Windows command line' }
[void][IO.Directory]::CreateDirectory($data)
[IO.File]::WriteAllText($ini, "[Configuration]`nThumbnailSizeLimit=8`n[left]`nview=$View`n[right]`nview=full`n")
$files, $ext, $source = if ($View -eq 'brief') { 96, 'ico', 'mcommander.ico' } else { 24, 'png', 'mcommander-256.png' }
for ($i = 1; $i -le $Count; $i++) {
    $name = 'dir-{0:D3}' -f $i
    [void][IO.Directory]::CreateDirectory("$data\$name")
    for ($j = 0; $j -lt $files; $j++) {
        [IO.File]::Copy("$PSScriptRoot\..\res\$source", "$data\$name\$j.$ext")
    }
}
$category = [Diagnostics.PerformanceCounterCategory]::new('GPU Process Memory')
$info = [Diagnostics.ProcessStartInfo]::new((Resolve-Path -LiteralPath $Exe).Path)
$info.UseShellExecute = $false
foreach ($arg in '/N', "/I=$ini", "/L=$path", "/R=$data", '--size=1600x940', "--keys=$($steps -join ',')") {
    $info.ArgumentList.Add($arg)
}
Write-Host "$root ($View, UNC=$Unc)"
$process = [Diagnostics.Process]::Start($info)
$watch = [Diagnostics.Stopwatch]::StartNew()
$samples = while (!$process.HasExited) {
    if ($watch.Elapsed.TotalSeconds -gt (60 + 2 * $Count * $Passes)) { throw "Test window timed out, PID $($process.Id)" }
    $gpu = $category.ReadCategory()
    $ids = @($gpu['shared usage'].Keys | Where-Object { $_ -like "pid_$($process.Id)_*" })
    $shared = $dedicated = 0L
    foreach ($id in $ids) {
        $shared += $gpu['shared usage'][$id].RawValue
        $dedicated += $gpu['dedicated usage'][$id].RawValue
    }
    $process.Refresh()
    if ($process.HasExited) { break }
    [pscustomobject]@{
        ms = $watch.ElapsedMilliseconds
        WS = $process.WorkingSet64
        Private = $process.PrivateMemorySize64
        Shared = if ($ids.Count) { $shared }
        Dedicated = if ($ids.Count) { $dedicated }
        Handles = $process.HandleCount
    }
    Start-Sleep -Milliseconds 200
}
$samples | Export-Csv -LiteralPath "$root\memory.csv"
if ($process.ExitCode -or !($samples | Where-Object { $null -ne $_.Shared })) { throw 'Missing GPU counters or failed run' }
$profileLines = Get-Content -LiteralPath $ini
$visits = @{}
for ($i = 0; $i -lt $profileLines.Count; $i++) {
    if ($profileLines[$i] -match '^Path(\d+)=(.*\\dir-\d{3})\\?$') {
        $visits[$Matches[2]] = $profileLines[$i + 1] -eq "Count$($Matches[1])=$Passes"
    }
}
for ($i = 1; $i -le $Count; $i++) {
    $folder = '{0}\dir-{1:D3}' -f $path, $i
    if (!$visits[$folder]) { throw "Expected $Passes visits to $folder" }
}
if ($profileLines -match '^tab1=' -or $profileLines -notcontains "tab0=$path") { throw 'Unexpected tab state' }
if ($NoShots) {
    $samples | Where-Object { $_.ms -le $samples[-1].ms - 2000 } | Select-Object -Last 1
} else {
    foreach ($stage in ($stages + 'closed')) {
        $stamp = ((Get-Item -LiteralPath "$root\$stage.png").LastWriteTimeUtc - $process.StartTime.ToUniversalTime()).TotalMilliseconds
        $samples | Where-Object { $_.ms -gt $stamp + 800 } | Select-Object -First 1 -Property @{n='Stage';e={$stage}}, *
    }
}
foreach ($metric in 'WS', 'Private', 'Shared', 'Dedicated') {
    $peak = ($samples | Measure-Object -Property $metric -Maximum).Maximum
    Write-Host ('Peak {0}: {1:F1} MiB' -f $metric, ($peak / 1MB))
}
Write-Host "Inspect memory.csv in $root"
if ((Resolve-Path -LiteralPath $data).Path -eq $data -and [IO.Path]::GetDirectoryName($root) -eq $target) {
    Remove-Item -LiteralPath $data -Recurse -Force
}
