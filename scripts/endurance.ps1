# Essai d'endurance de l'application, sans personne devant : lecture en boucle, muette, avec visuels.
#
#   pwsh scripts/endurance.ps1 -Minutes 240                 tout de suite
#   pwsh scripts/endurance.ps1 -Minutes 240 -At 03:00       au prochain 3 h
#
# Écrit target/endurance/{mesures.csv, data/journal.log}. L'ordinateur reste éveillé jusqu'à la fin,
# et l'écran allumé pendant l'essai. Code de sortie 1 si l'essai échoue.
param([double]$Minutes = 240, [string]$At, [int]$TrackSeconds = 210, [int]$Every = 60)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$dir = Join-Path $root 'target/endurance'
$data = Join-Path $dir 'data'
$visuals = Join-Path $root 'target/visuels'
Add-Type -Namespace Win -Name Power -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint f); [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, System.UIntPtr e);'
# Vaut pour ce programme seulement : aucun réglage de Windows n'est modifié.
function Set-Awake([uint32]$flags) { [void][Win.Power]::SetThreadExecutionState([uint32]2147483648 -bor $flags) }

# Une copie : recompiler pendant l'attente ne change pas ce qui est essayé.
New-Item -ItemType Directory -Force $data | Out-Null
Copy-Item (Join-Path $root 'target/release/rust-dj.exe') (Join-Path $dir 'rust-dj-endurance.exe') -Force
Remove-Item (Join-Path $data 'journal*.log'), (Join-Path $data 'visuels.log'), (Join-Path $data 'library.db*') -ErrorAction SilentlyContinue
$profileFile = Join-Path $visuals 'visual_profile.json'
if (Test-Path $profileFile) { Copy-Item $profileFile $data -Force }

# Deux pistes de longueurs différentes : un kick et une basse par temps.
function New-Track($path, $bpm, $seconds) {
    $sr = 44100; $n = [int]($sr * 60 / $bpm); $beat = [byte[]]::new($n * 4)
    for ($i = 0; $i -lt $n; $i++) {
        $t = $i / $sr
        $x = 0.6 * [Math]::Sin(6.2832 * (50 * $t + 3 * (1 - [Math]::Exp(-30 * $t)))) * [Math]::Exp(-12 * $t) + 0.15 * [Math]::Sin(6.2832 * 220 * $t)
        $b = [BitConverter]::GetBytes([int16]($x * 32000)); $beat[4*$i] = $beat[4*$i+2] = $b[0]; $beat[4*$i+1] = $beat[4*$i+3] = $b[1]
    }
    $beats = [int]($seconds * $bpm / 60); $size = $beats * $beat.Length
    $w = [IO.BinaryWriter][IO.File]::Create($path)
    try {
        $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + $size)); $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '))
        $w.Write(16); $w.Write([int16]1); $w.Write([int16]2); $w.Write($sr); $w.Write($sr * 4); $w.Write([int16]4); $w.Write([int16]16)
        $w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]$size)
        for ($k = 0; $k -lt $beats; $k++) { $w.Write($beat) }
    } finally { $w.Dispose() }
}
$a = Join-Path $dir 'a.wav'; $b = Join-Path $dir 'b.wav'
New-Track $a 124 $TrackSeconds; New-Track $b 126 ([int]($TrackSeconds * 1.45))

if ($At) {
    $start = [datetime]::Today.Add([timespan]::Parse($At)); if ($start -le (Get-Date)) { $start = $start.AddDays(1) }
    "Départ prévu : $start"
    Set-Awake 1
    while ((Get-Date) -lt $start) { Start-Sleep -Seconds ([Math]::Min(30, [Math]::Max(1, ($start - (Get-Date)).TotalSeconds))) }
}
Set-Awake 3
[Win.Power]::mouse_event(1, 1, 0, 0, [UIntPtr]::Zero)  # Rallume un écran éteint : souris d'un pixel.
$env:RUST_DJ_DATA = $data
$env:RUST_DJ_MODELS = Join-Path $visuals 'models'
$dll = Join-Path $visuals 'onnxruntime/onnxruntime.dll'; if (Test-Path $dll) { $env:ORT_DYLIB_PATH = $dll }
$smi = Get-Command nvidia-smi -ErrorAction SilentlyContinue
$inv = [cultureinfo]::InvariantCulture
"Départ : $(Get-Date), $Minutes min"
$app = Start-Process (Join-Path $dir 'rust-dj-endurance.exe') -PassThru -ArgumentList '--essai', $Minutes.ToString($inv), "`"$a`"", "`"$b`""
$null = $app.Handle  # Sans cela, le code de sortie est perdu.
$rows = [Collections.Generic.List[object]]::new()
$limit = (Get-Date).AddMinutes($Minutes + 3)
while (-not $app.WaitForExit($Every * 1000) -and (Get-Date) -lt $limit) {
    $app.Refresh()
    $kid = Get-CimInstance Win32_Process -Filter "ParentProcessId=$($app.Id)" | Where-Object Name -like 'rust-dj*' | Select-Object -First 1
    $k = if ($kid) { Get-Process -Id $kid.ProcessId -ErrorAction SilentlyContinue }
    $g = if ($smi) { (& $smi --query-gpu=memory.used,utilization.gpu,temperature.gpu --format=csv,noheader,nounits) -split ', ' } else { 0, 0, 0 }
    $rows.Add([pscustomobject]@{
        heure = Get-Date -Format 's'; app_mo = [int]($app.PrivateMemorySize64 / 1MB); app_handles = $app.HandleCount; app_cpu_s = [int]$app.TotalProcessorTime.TotalSeconds
        visuels_mo = [int]($k.PrivateMemorySize64 / 1MB); visuels_handles = $k.HandleCount; gpu_mo = [int]$g[0]; gpu_pct = [int]$g[1]; gpu_c = [int]$g[2]
    })
    $rows[-1] | Export-Csv (Join-Path $dir 'mesures.csv') -Append:($rows.Count -gt 1) -Encoding utf8
}
$stuck = -not $app.HasExited
if ($stuck) { Stop-Process -Id $app.Id -Force }
Set-Awake 0

"Fin : $(Get-Date), code $($app.ExitCode)$(if ($stuck) { ', ARRÊT FORCÉ' })"
# Après la mise en route : début contre fin, sur un dixième de l'essai chacun.
$n = [Math]::Max(1, [int]($rows.Count / 10)); $skip = [Math]::Min($n, $rows.Count - 1)
foreach ($c in 'app_mo', 'app_handles', 'visuels_mo', 'visuels_handles', 'gpu_mo', 'gpu_pct', 'gpu_c') {
    $first = ($rows | Select-Object -Skip $skip -First $n | Measure-Object $c -Average).Average
    $m = $rows | Measure-Object $c -Maximum
    $last = ($rows | Select-Object -Last $n | Measure-Object $c -Average).Average
    '{0,-16} début {1,7:0}   fin {2,7:0}   max {3,7:0}' -f $c, $first, $last, $m.Maximum
}
$log = Get-Content (Join-Path $data 'journal.log')
'--- journal, sans les relevés intermédiaires'
$log | Where-Object { $_ -notmatch '  Essai : ' } | Select-Object -Last 60
$log | Where-Object { $_ -match '  Essai : ' } | Select-Object -Last 1
# Toute ligne inattendue compte, de même que des pistes qui ne se rechargent plus.
$odd = @($log | Where-Object { $_ -cnotmatch "  (Démarrage, |Sortie ouverte : |Essai |Fermeture$)" })
$opened = @($log -cmatch '  Sortie ouverte : ').Count
$loads = if ("$($log -cmatch '  Essai : ' | Select-Object -Last 1)" -match '(\d+) chargements') { [int]$Matches[1] } else { 0 }
$expected = [Math]::Floor($Minutes * 60 / $TrackSeconds * (1 + 1 / 1.45) * 0.9)
"incidents : $($odd.Count), sorties ouvertes : $opened, chargements : $loads (au moins $expected attendus), relevés : $($rows.Count)"
$ok = -not $stuck -and $app.ExitCode -eq 0 -and ($log -cmatch '  Essai terminé') -and $odd.Count -eq 0 -and $opened -eq 1 -and $loads -ge $expected
if ($ok) { 'RÉSULTAT : OK' } else { 'RÉSULTAT : à examiner'; exit 1 }
