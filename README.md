# Rust-DJ

Logiciel de DJ à deux decks, en Rust. Le thread audio est strictement séparé de l'interface.

![Deux decks synchronisés](docs/capture.png)

## Lancer

```sh
cargo run --release -p dj-ui                            # application
cargo run --release -p dj-ui -- piste1.flac piste2.mp3  # avec deux pistes chargées
```

Sous Linux, il faut les en-têtes ALSA (`libasound2-dev` sous Debian et Ubuntu) et `pkg-config`.
Un compilateur C est nécessaire partout, pour SQLite.

Le bouton **Raccourcis** liste les touches. Elles sont au même endroit en AZERTY et en QWERTY.

## Organisation

| Crate | Rôle |
|---|---|
| `dj-core` | Moteur de mixage, DSP, analyse BPM et forme d'onde. Aucune E/S. |
| `dj-audio` | Sortie audio, décodage, bibliothèque SQLite. |
| `dj-midi` | Contrôleurs : mapping TOML, jogwheels, LED. |
| `dj-ui` | Interface (egui). |

Conception, flux de données, plan de test et limites : [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
Prochaines étapes : [docs/PLAN.md](docs/PLAN.md).

## Contrôleur MIDI

Copier [generic.toml](crates/dj-midi/mappings/generic.toml) dans le dossier `mappings/` à côté de
`library.db`, puis adapter `ports` et les numéros. Ce dossier de données est `%APPDATA%\RustDJ`
(Windows), `~/Library/Application Support/RustDJ` (macOS) ou `~/.local/share/rust-dj` (Linux).
La variable `RUST_DJ_DATA` permet d'en choisir un autre.

## Licence

Au choix : [MIT](LICENSE-MIT) ou [Apache 2.0](LICENSE-APACHE).
