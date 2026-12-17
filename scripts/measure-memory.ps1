param([int]$Minutes = 180, [int]$IntervalSeconds = 15, [string]$Output = 'memory-soak.csv', [double]$LimitMiB = 20)
$ErrorActionPreference = 'Stop'
if ($Minutes -lt 1 -or $IntervalSeconds -lt 1 -or $LimitMiB -le 0) { throw 'Invalid sampling interval or duration' }
if (Test-Path $Output) { throw 'Output already exists; choose a new filename.' }
$end = (Get-Date).AddMinutes($Minutes)
$peak = 0.0
$missing = 0
$over = 0
$first = $null
$last = $null
$initialIds = $null
$changed = 0
 do {
    $p = @(Get-Process -Name Hwiniland -ErrorAction SilentlyContinue)
    $ids = ($p.Id | Sort-Object) -join ','
    if ($null -eq $initialIds) { $initialIds = $ids }
    if ($ids -ne $initialIds) { $changed++ }
    if ($p.Count -eq 0) { $missing++ }
    $ws = [double](($p | Measure-Object WorkingSet64 -Sum).Sum) / 1MB
    $private = [double](($p | Measure-Object PrivateMemorySize64 -Sum).Sum) / 1MB
    if ($ws -gt $LimitMiB) { $over++ }
    if ($ws -gt $peak) { $peak = $ws }
    if ($null -eq $first) { $first = $ws }; $last = $ws
    [pscustomobject]@{Time=(Get-Date).ToString('o'); Processes=$p.Count; Pids=$ids; WorkingSetMiB=[math]::Round($ws,3); PrivateMiB=[math]::Round($private,3); Handles=($p | Measure-Object HandleCount -Sum).Sum; Threads=($p | ForEach-Object {$_.Threads.Count} | Measure-Object -Sum).Sum} | Export-Csv -Path $Output -Append -NoTypeInformation
    if ((Get-Date) -ge $end) { break }
    Start-Sleep -Seconds $IntervalSeconds
} while ($true)
Write-Host "Peak working set MiB: $peak; first: $first; last: $last; samples above ${LimitMiB} MiB: $over; missing: $missing; changed PID samples: $changed"
if ($over -gt 0 -or $missing -gt 0 -or $changed -gt 0) { throw 'Soak acceptance failed; inspect CSV.' }
