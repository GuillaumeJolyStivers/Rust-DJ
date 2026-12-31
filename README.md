# Rust-DJ

Logiciel de DJ à deux decks, en Rust. Le thread audio est strictement séparé de l'interface.

![Deux decks synchronisés](docs/capture.png)

## Télécharger

Sur la page de la [dernière version](https://github.com/GuillaumeJolyStivers/Rust-DJ/releases/latest) :

- **Windows 10 ou 11** : lancer `…-windows-x64-installeur.exe`. Aucun droit d'administrateur n'est demandé.
  Windows peut afficher un avertissement : « Informations complémentaires », puis « Exécuter quand même ».
- **macOS 11 ou plus récent**, Intel ou Apple Silicon : ouvrir `…-macos.dmg` et glisser Rust-DJ dans
  Applications. macOS la bloque la première fois : l'autoriser dans Réglages Système, Confidentialité et
  sécurité, « Ouvrir quand même ».
- **Ubuntu 26.04** : `sudo apt install ./rust-dj-…-linux-x64.deb`.
- **Autre Linux** 64 bits : extraire `…-linux-x64.tar.gz` et lancer `./rust-dj`. Il faut **glibc 2.43 ou plus
  récente** (`ldd --version` donne la version), ALSA (`libasound2`), un bureau Wayland ou X11, et
  `libxkbcommon-x11` sous X11. Sur un système plus ancien, compiler depuis les sources.

Les archives `.zip` contiennent le même programme, sans installation. Désinstaller ne supprime ni la
bibliothèque ni les réglages. Les avertissements viennent de l'absence de signature payante. Le son n'a été
essayé que sous Windows.

## Lancer depuis les sources

```sh
cargo run --release -p dj-ui                            # application
cargo run --release -p dj-ui -- piste1.flac piste2.mp3  # avec deux pistes chargées
```

Sous Linux, il faut les en-têtes ALSA (`libasound2-dev` sous Debian et Ubuntu) et `pkg-config`.
Un compilateur C est nécessaire partout, pour SQLite.

Le bouton **Raccourcis** liste les touches. Elles sont au même endroit en AZERTY et en QWERTY.

Le bouton **Visuels** lance des images synchronisées sur la musique, dans un processus séparé : si elles
plantent, le son continue. Elles peuvent aussi suivre un son venu d'ailleurs : autre logiciel ou platine,
sous Windows, et entrée de carte son partout. Détails dans [VISUELS.md](docs/VISUELS.md).

## Organisation

| Crate | Rôle |
|---|---|
| `dj-core` | Moteur de mixage, DSP, analyse BPM et forme d'onde. Aucune E/S. |
| `dj-audio` | Sortie audio, décodage, bibliothèque SQLite. |
| `dj-midi` | Contrôleurs : mapping TOML, jogwheels, LED. |
| `dj-visual` | Visuels synchronisés, stylisés par une IA locale. Voir [VISUELS.md](docs/VISUELS.md). |
| `dj-ui` | Interface (egui). |

Conception, flux de données, plan de test et limites : [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
Prochaines étapes : [docs/PLAN.md](docs/PLAN.md).

## Contrôleur MIDI

Copier [generic.toml](crates/dj-midi/mappings/generic.toml) dans le dossier `mappings/` à côté de
`library.db`, puis adapter `ports` et les numéros. Ce dossier de données est `%APPDATA%\RustDJ`
(Windows), `~/Library/Application Support/RustDJ` (macOS) ou `~/.local/share/rust-dj` (Linux).
La variable `RUST_DJ_DATA` permet d'en choisir un autre.

## Réglages

Sortie audio, latence, casque, contrôleur, crossfader et visuels sont gardés dans `settings.toml`, dans
le même dossier. Le supprimer remet tout à zéro.

## En cas de problème

`journal.log`, dans le même dossier, garde la trace des coupures, pannes et plantages, avec l'heure. Il
contient des noms de fichiers et d'appareils : le relire avant de le partager. Les messages des visuels
sont dans `visuels.log`.

Sous Windows, l'affichage passe par DirectX 12 : certains pilotes Vulkan d'Intel font planter le programme
dès l'ouverture. La variable d'environnement `WGPU_BACKEND` (`dx12`, `vulkan` ou `gl`) impose un autre choix, pour
l'interface et les visuels.

## Licence

Au choix : [MIT](LICENSE-MIT) ou [Apache 2.0](LICENSE-APACHE).
