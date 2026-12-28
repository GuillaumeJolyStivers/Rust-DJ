# Vérifie le projet sous Windows et sous Linux (WSL), en même temps.
#
#   pwsh scripts/check.ps1                 les deux systèmes
#   pwsh scripts/check.ps1 -Only windows   un seul (windows ou linux)
param([ValidateSet('both', 'windows', 'linux')] [string] $Only = 'both')

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$root = Split-Path $PSScriptRoot -Parent

$checks = @{
    windows = {
        Set-Location $using:root
        $jobs = [Math]::Max(1, [int]([Environment]::ProcessorCount / 2))
        cargo clippy --workspace --all-targets --locked -j $jobs -- -D warnings 2>&1
        $clippy = $LASTEXITCODE
        cargo test --workspace --locked -j $jobs 2>&1
        "code=$([Math]::Max($clippy, $LASTEXITCODE))"
    }
    linux   = {
        # Dossier courant transmis par --cd : aucun chemin à convertir ni à protéger.
        wsl --cd $using:root -e bash scripts/check-linux.sh 2>&1
        "code=$LASTEXITCODE"
    }
}

$names = if ($Only -eq 'both') { 'windows', 'linux' } else { , $Only }
$running = foreach ($n in $names) { Start-ThreadJob -Name $n -ScriptBlock $checks[$n] }

$failed = $false
foreach ($job in $running) {
    $out = @(Receive-Job $job -Wait -ErrorAction Continue | ForEach-Object { "$_" })
    $ok = $out.Count -gt 0 -and $out[-1] -eq 'code=0'
    $tests = ($out | Select-String '^test result: \w+\. (\d+) passed' |
            ForEach-Object { [int]$_.Matches[0].Groups[1].Value } | Measure-Object -Sum).Sum
    if ($ok) {
        Write-Host "$($job.Name) : OK, $tests tests réussis" -ForegroundColor Green
    }
    else {
        $failed = $true
        $out | Select-Object -Last 80 | Write-Host
        Write-Host "$($job.Name) : ÉCHEC" -ForegroundColor Red
    }
}
Remove-Job $running
exit [int]$failed
