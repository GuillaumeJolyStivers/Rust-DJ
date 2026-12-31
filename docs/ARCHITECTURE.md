# Architecture

## 1. Arborescence

```
Cargo.toml                    versions communes, profils
crates/
  dj-core/                    aucune E/S, testable hors ligne
    src/engine.rs             moteur de mixage, files de commandes, routage master/casque
    src/deck.rs               lecture, cue, boucles, jog, sync, anti-clic
    src/command.rs            événements discrets (file SPSC)
    src/params.rs             réglages continus (atomiques)
    src/shared.rs             état publié vers l'UI et les LED
    src/track.rs              piste en mémoire, remplie pendant la lecture
    src/dsp/                  EQ 3 bandes, filtre, crossfader, lissage, écrêteur
    src/analysis/             BPM, grille, forme d'onde multi-résolution
    tests/                    moteur, zéro allocation, non-régression
    examples/engine_bench.rs  coût CPU sans carte son
  dj-audio/
    src/capture.rs            son d'une entrée ou, sous Windows, d'une sortie (pour les visuels)
    src/output.rs, stats.rs   ouverture des flux (cpal), mesures prises dans le callback
    src/wasapi.rs             Windows faible latence : partagé rapide et exclusif
    src/decode.rs, loader.rs  décodage progressif, threads de travail
    src/library.rs            SQLite
    examples/rt_probe.rs      gigue et coupures sur la vraie carte son
    examples/wasapi_caps.rs   périodes acceptées par chaque sortie Windows
    examples/analyze.rs       BPM d'un fichier en ligne de commande
  dj-visual/                   visuels wgpu et IA, dans un processus séparé (voir VISUELS.md)
  dj-midi/
    src/mapping.rs            format TOML et validation
    src/translate.rs, led.rs  MIDI vers commandes, état vers LED
    src/device.rs             ports
    mappings/                 mappings fournis
  dj-ui/src/                  application egui
    settings.rs               réglages gardés, dans settings.toml
    journal.rs                incidents, dans journal.log
    awake.rs                  écran gardé allumé pendant la lecture
```

## 2. Dépendances

| Crate | Pourquoi |
|---|---|
| `rtrb` | File SPSC *wait-free*, allouée une seule fois. C'est la seule dépendance de `dj-core`. |
| `cpal` (+ `realtime`) | WASAPI, CoreAudio, ALSA. **Sans la feature `realtime`, cpal n'élève pas la priorité du thread audio sous Windows.** |
| `windows` | WASAPI exclusif et `IAudioClient3`, que cpal n'expose pas. Windows seulement, même version que celle de cpal. |
| `symphonia` | MP3, FLAC, WAV, OGG Vorbis en pur Rust : pas de FFmpeg à distribuer. |
| `rusqlite` (`bundled`) | SQLite compilé avec le projet, donc même version partout. |
| `midir` | MIDI sur les trois systèmes. |
| `serde`, `toml` | Mappings éditables à la main, avec messages d'erreur localisés. |
| `crossbeam-channel` | Canaux entre threads **non** temps réel. |
| `eframe` / `egui` | Rendu GPU immédiat, adapté à des ondes redessinées à chaque image. |
| `rfd` | Sélecteur de dossier natif. |
| `thiserror` | Erreurs typées. |

Backends optionnels de `dj-audio` : `jack`, `pipewire`, `asio`. Ils activent la compilation dans
cpal, mais n'ont pas été essayés. L'application ouvre encore l'hôte par défaut : le choix de
l'hôte reste à ajouter.

## 3. Flux de données

```mermaid
flowchart LR
  subgraph W[Threads de travail]
    D[Décodage] --> T[(TrackBuffer)]
    D --> N[Analyse BPM et onde]
    N <--> S[(SQLite)]
  end
  subgraph U[Thread UI]
    V[Vues egui]
    R[Reclaimer]
  end
  subgraph M[Threads MIDI]
    I[Entrée]
    L[LED, 30 Hz]
  end
  subgraph A[Thread audio temps réel]
    E[Engine] --> O[Callback cpal]
  end
  V -- file SPSC 1 --> E
  I -- file SPSC 2 --> E
  V -- Params atomiques --> E
  I -- Params atomiques --> E
  E -- DeckState atomique --> V
  E -- DeckState atomique --> L
  T -- lecture sans verrou --> E
  E -- pistes à libérer, file SPSC --> R
  D -- événements --> V
```

Chaîne audio d'un deck :

```
lecture interpolée → gain → EQ 3 bandes → filtre ─┬→ volume × crossfader → Σ → master → écrêteur → 1-2
                                                  └→ PFL → Σ → mix cue/master → casque → 3-4
```

### Quatre canaux, quatre besoins

| Donnée | Mécanisme | Raison |
|---|---|---|
| Événements (play, cue, boucle…) | une file SPSC **par source** | Aucun ne doit être perdu. Une file par thread évite tout verrou entre UI et MIDI. |
| Réglages (faders, EQ…) | `f32` atomiques, lissés par le moteur | Seule la dernière valeur compte : rien ne peut saturer. |
| État (position, VU…) | atomiques publiés à chaque callback | Lecture par n'importe qui, sans effet sur l'audio. |
| Pistes déchargées | file SPSC de retour | Libérer des dizaines de Mo sur le thread audio le bloquerait. |

L'ordre est garanti dans une file, pas entre un réglage et un événement.

## 4. Invariants temps réel

- **Zéro allocation, zéro verrou** dans `Engine::process`. L'absence d'allocation est vérifiée par
  un allocateur espion.
- **Travail borné** : 32 commandes par source et par callback, le reste au suivant.
- **Taille de buffer quelconque**, variable d'un appel à l'autre. Rien ne suppose une taille fixe.
- **Taux d'échantillonnage** : la piste garde le sien, la conversion se fait à la lecture. Les
  positions sont donc toujours en trames *de la piste*.
- **Donnée absente = silence.** Si le décodage est en retard, la tête attend et l'incident est
  compté. Aucun `unwrap()`.
- **Pas de clic** : chaque saut, pause ou boucle croise l'ancienne et la nouvelle tête sur 4 ms.
- **Dénormaux désactivés** sur le thread audio, sinon les fins de filtre peuvent coûter très cher.
- **Réglages gardés** : `settings.toml`, écrit par le thread UI une seconde après le dernier
  changement et à la fermeture. Il contient les choix de l'utilisateur, jamais les replis automatiques.
  Illisible, il est mis de côté (`settings.toml.bad`) et l'application démarre quand même.
- **Changement de carte son** : cpal détruit le callback, mais le moteur est rendu à l'application
  avec pistes et positions.
- **Moteur perdu** : si le pilote ne le rend pas en une seconde, `Engine::succeed` en construit un autre
  d'après le dernier état publié : pistes, positions, cues, boucles, réglages. MIDI et visuels sont
  rebranchés sans s'arrêter. L'ancien, s'il se réveille, ne produit que du silence et ne publie plus.
- **Écran gardé allumé** dès qu'un deck joue ou que les visuels tournent, et trois minutes après. Demande au
  système (`SetThreadExecutionState`, `caffeinate`, `org.freedesktop.ScreenSaver`), sans réglage modifié. Un
  écran déjà éteint n'est pas rallumé. Sous Linux, un bureau sans cette interface éteint quand même : noté
  dans le journal.
- **Fenêtre réduite** : egui n'appelle plus `ui`. La surveillance du son, les chargements et la libération
  des pistes sont donc dans `App::logic`, qui continue. Ne rien y dessiner.
- **Journal** : `journal.log` note sorties ouvertes, coupures, pannes, erreurs de décodage et plantages de
  tout thread. Le thread audio ne fait qu'incrémenter des compteurs, relevés chaque seconde par
  l'interface ; un thread à part écrit. Deux fichiers de 1 Mo au plus.
- **Son arrêté sans erreur** : sans callback pendant 3 s, l'application rouvre la même sortie, puis la
  sortie par défaut si cela recommence dans les 30 s.

Les pistes sont décodées entièrement en mémoire, par blocs utilisables aussitôt : lecture possible
après quelques millisecondes, puis seek, boucles et scratch sans disque. Coût : environ 21 Mo par
minute à 44,1 kHz.

## 5. Plan de test

| Niveau | Contenu | Commande |
|---|---|---|
| DSP | EQ plate à ±0,1 dB, coupures, lois de crossfader, stabilité du filtre, interpolation | `cargo test -p dj-core --lib` |
| Moteur | cue, boucles, sync et dérive sur 20 s, clics, routage, famine, scratch | `cargo test -p dj-core --test engine` |
| Zéro allocation | toutes les commandes sous allocateur espion | `cargo test -p dj-core --test no_alloc` |
| Non-régression | mix scénarisé comparé à une empreinte RMS | `cargo test -p dj-core --test golden` |
| Fichiers | WAV, MP3, FLAC, fichiers abîmés, cache, chargeur | `cargo test -p dj-audio` |
| Visuels | kicks datés, latence cachée, paliers, garde-fou, WGSL, rendu sur GPU réel, plantage et relance du processus ; détails dans [VISUELS.md](VISUELS.md) | `cargo test -p dj-visual` |
| MIDI | 14 bits, prise en main douce, trois codages de jog, LED | `cargo test -p dj-midi` |
| Interface | clavier et souris simulés, sans fenêtre | `cargo test -p dj-ui` |
| Changement de mode audio | menu, vraie carte son, silencieux | `cargo test -p dj-ui -- --ignored` |
| Coût CPU | médiane, p99,9 et maximum selon le buffer | `cargo run --release -p dj-core --example engine_bench` |
| Endurance | application entière, muette, avec visuels : coupures, mémoire, GPU | `pwsh scripts/endurance.ps1 -Minutes 240` |
| Gigue, coupures | vraie carte son, silencieux, code de sortie 1 si incident | `cargo run --release -p dj-audio --example rt_probe -- 60 --exclusif --stress` |

Tout vérifier sous Windows et Linux (WSL) à la fois : `pwsh scripts/check.ps1`. Dans WSL, il faut
Rust, `rsync`, un compilateur C, `pkg-config` et `libasound2-dev`. macOS est vérifié sur GitHub, pour les
versions seulement (étiquette `v*`) ou à la demande.

Après un changement sonore voulu : `UPDATE_GOLDEN=1 cargo test -p dj-core --test golden`.

### Mesures du 28 décembre 2026

Windows 11, i9-11900, sortie Realtek à 48 kHz :

| Mesure | Résultat |
|---|---|
| Coût du moteur, 2 decks, tous buffers | 0,5 % du budget (médiane) |
| Pire calcul observé, buffer de 64 trames | 0,32 ms pour 1,33 ms disponibles |
| Gigue des callbacks, 20 s | p50 ≤ 128 µs, p99 ≤ 512 µs, max ≤ 1 ms |
| Avec 15 threads de charge sur 16 | max ≤ 1 ms, 0 coupure |
| **Exclusif, buffer de 3 ms**, 12 s, avec et sans charge | gigue max ≤ 1 ms, pire calcul 0,43 ms, 0 coupure |
| Interface, deux decks en lecture | 70 images/s, 21 % d'un cœur |

Le détecteur de coupures du mode exclusif a été vérifié en gelant le processus 60 ms.

Ces essais durent 12 à 20 s. **Avant tout usage en public**, laisser `rt_probe` tourner plusieurs heures
sur la machine et la carte son visées.

## 6. Limites connues

**Latence**
- Sous Windows, trois modes. **Standard** : buffer de 10 ms, imposé par le système. **Partagé
  rapide** : proposé seulement si le pilote descend sous 10 ms, ce que ne font pas les sorties
  Realtek et NVIDIA essayées ; testé ici à 10 ms uniquement. **Exclusif** : 3 ms sur ces sorties.
- En exclusif, les autres applications perdent la sortie. Si elle est déjà prise ou si Windows
  l'interdit, l'application revient au mode standard et le signale.
- Ces durées sont celles d'un buffer. WASAPI exclusif en enchaîne deux, puis s'ajoute le délai du
  convertisseur : la latence totale, bouton vers son, n'a pas été mesurée.
- Pas d'ASIO : son SDK impose sa licence et une chaîne de compilation MSVC.

**Son**
- Pas de *key-lock* : changer le tempo change la hauteur, comme sur un vinyle.
- Interpolation cubique : léger repliement dans l'aigu quand on accélère nettement.
- L'écrêteur de sortie protège, ce n'est pas un limiteur de mastering.
- Pas de séparation en stems, d'effets, d'enregistrement ni de deck supplémentaire.

**Rythme**
- Tempo supposé constant. Un morceau joué par un batteur ou à tempo variable aura une grille fausse.
- Détection testée sur des rythmes synthétiques seulement, pas sur une collection réelle.
- Grille non modifiable à la main. Le premier temps de la *mesure* n'est pas détecté : les lignes
  fortes peuvent tomber sur le mauvais temps.
- SYNC cale une seule fois, il ne suit pas les changements de tempo ultérieurs.

**Matériel**
- Casque et master doivent être sur la même carte son. Deux cartes ont des horloges différentes et
  demanderaient un rééchantillonnage adaptatif.
- La sortie 3-4 est testée hors ligne, pas sur une vraie carte à 4 canaux.
- MIDI seulement, pas de HID propriétaire. Un seul contrôleur à la fois, sans reconnexion
  automatique.
- Le mapping DDJ-400 **n'a pas été vérifié** sur l'appareil. Aucun contrôleur réel n'a été testé.

**Plateformes**
- L'application n'a été utilisée que sous Windows. Linux et macOS compilent et passent les tests
  automatiques, mais ni le son, ni le MIDI, ni l'interface n'y ont été essayés.

**Fichiers**
- Pas d'AAC/M4A ni d'Opus. Au-delà de deux canaux, seuls les deux premiers sont lus.
- Le décodage OGG a été vérifié à la main, sans test automatique.
