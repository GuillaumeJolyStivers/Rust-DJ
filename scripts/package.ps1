# Prépare les archives Windows et Linux (WSL) d'une version : pwsh scripts/package.ps1
# Écrit target/paquet/rust-dj-<version>-{windows-x64.zip, linux-x64.tar.gz} et leurs empreintes SHA-256.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
$version = (Select-String Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$name = "rust-dj-$version-windows-x64"
$out = Join-Path $root 'target/paquet'
$dir = Join-Path $out $name
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $dir | Out-Null

# Sans cela, l'exécutable garde les chemins du dossier personnel de qui l'a compilé.
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$sysroot = rustc --print sysroot
$sep = [char]0x1f
$env:CARGO_ENCODED_RUSTFLAGS = "--remap-path-prefix=$HOME=~", "--remap-path-prefix=$root=rust-dj", "--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$sysroot=rust" -join $sep
$env:CFLAGS = "-ffile-prefix-map=$($cargoHome -replace '\\', '/')=cargo"
cargo build --release --locked -j 8 -p dj-ui --target-dir target/paquet-build
if ($LASTEXITCODE) { throw 'Compilation impossible' }
$exe = Join-Path $root 'target/paquet-build/release/rust-dj.exe'
$text = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($exe))
$user = Split-Path $HOME -Leaf
if ($text -match "Users[\\/]+$([regex]::Escape($user))") { throw "L'exécutable contient encore un chemin personnel" }

Copy-Item $exe, README.md, LICENSE-MIT, LICENSE-APACHE $dir
Copy-Item docs, crates/dj-midi/mappings $dir -Recurse
python scripts/licences.py (Join-Path $dir 'LICENCES-TIERCES.txt') x86_64-pc-windows-gnu
if ($LASTEXITCODE) { throw 'Licences incomplètes' }
$zip = Join-Path $out "$name.zip"
Compress-Archive $dir $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
[IO.File]::WriteAllText("$zip.sha256", "$hash  $name.zip`n")
Get-Item $zip, $exe | Select-Object Name, Length
$hash
wsl --cd $root -e bash scripts/package-unix.sh linux
if ($LASTEXITCODE) { throw 'Paquet Linux impossible' }
