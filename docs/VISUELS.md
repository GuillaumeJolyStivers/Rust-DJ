# Visuels synchronisés (`dj-visual`)

Visuels abstraits pilotés par le mix, stylisés par une IA locale quand la machine le permet.
Rien n'est téléchargé et rien ne sort de l'ordinateur.

## Utiliser

Dans Rust-DJ, bouton **Visuels**, puis **Démarrer**. Le son de la salle prend 500 ms de retard, le
casque reste en direct. Dans la fenêtre des visuels : **F** plein écran, **R** recalibre, **Échap**
quitte. Sans modèle installé, les visuels tournent avec les shaders seuls.

- Le retard ne change que lorsque rien ne joue, sinon le son sauterait. « Maintenant » force.
- Sans sortie casque, on entend aussi le retard : gênant pour caler un morceau à l'oreille.
- « Avance de l'image » compense un projecteur ou un téléviseur lent.

**Tester cet ordinateur** essaie chaque type de visuels et affiche un tableau : utilisable ou non,
images par seconde, retard du son nécessaire. « Choisir » applique les deux. Le test dure 15 à 25 s ;
les visuels se figent, pas le son. Le résultat, le type de visuels choisi, le retard et l'avance de l'image
sont gardés. Au démarrage, le choix n'est repris que si le test l'a trouvé fluide sur cet ordinateur :
après un changement de carte graphique ou de pilote, refaire le test. « Recalibrer » revient au choix
automatique.

### Suivre un autre son que Rust-DJ

« Son suivi par les visuels » propose, en plus de Rust-DJ :

- **Son joué par** une sortie, quel que soit le logiciel (Windows seulement). Pour une platine à carte son
  intégrée, choisir sa sortie. Un logiciel réglé en ASIO ou en mode exclusif échappe à Windows : le passer
  en WASAPI partagé ;
- **Entrée** : ligne ou micro d'une carte son, par exemple la sortie d'une platine reliée par câble.

Le choix est gardé. Débranchée, la source est réessayée toutes les deux secondes, et retrouvée par son nom sur
une autre prise USB.

Ce son est déjà audible quand il arrive : les mesures sont donc datées 60 ms plus tard (`external.rs`), et
l'image suit d'autant. Le retard de salle ne sert plus à rien, et l'IA n'a plus d'avance : ses images sont en
retard. Le tempo est cherché dans la régularité des kicks sur 10 s, entre 85 et 170 BPM (`tempo.rs`). Une
fois trouvé, il **prédit** les temps : rotation et anneaux restent calés malgré le retard.

Sans l'application :

```
cargo run --release -p dj-visual --example visuels -- "morceau.flac"
```

Les autres options sont décrites en tête de `crates/dj-visual/examples/visuels.rs`.

## Architecture

```
crates/dj-visual/
├── src/audio_bridge.rs     file SPSC → analyse (FFT, bandes, kicks, phase) → mesures datées
├── src/latency.rs          latence cachée de la carte son
├── src/external.rs         son venu d'ailleurs que de Rust-DJ
├── src/tempo.rs            tempo d'un son écouté en direct
├── src/host.rs             côté application : lance, surveille et relance le processus
├── src/ipc.rs              messages entre les deux processus
├── src/child.rs            processus des visuels : fenêtre et boucle d'affichage
├── src/timeline.rs         état musical à un instant donné
├── src/renderer_wgpu.rs    scène, réduction N×N, composition et agrandissement
├── src/ai_stylizer.rs      ONNX Runtime, choix de l'accélérateur, thread d'IA
├── src/profiler.rs         matériel, calibration, cache JSON
├── src/benchmark.rs        essai de chaque palier : cadence et retard nécessaires
├── src/quality_manager.rs  paliers et garde-fou
├── src/visual_engine.rs    assemble le rendu, une image par appel
├── shaders/                common, scene et post (WGSL)
└── examples/visuels.rs     démonstration et mesures
```

```
application                                              │ processus des visuels
thread audio ──▶ file SPSC ──▶ analyse et surveillance ──┼─tube─▶ rendu (GPU) ◀──▶ thread d'IA
(n'attend jamais)              (4 ms)                  ◀─┼─tube── état, kicks affichés
```

**Règle absolue.** Le thread audio copie le mix dans une file. Si elle est pleine, il jette la trame
et continue. Aucun appel de `dj-visual` ne s'exécute sur ce thread. `no_alloc` vérifie qu'il
n'alloue rien, même quand la file déborde ou que le retard change.

**Phase musicale.** Elle vient de la grille du deck le plus audible, pas d'une nouvelle détection sur
le mix : deux morceaux superposés n'ont pas un tempo unique.

**Kicks.** Détection d'attaque entre 120 et 500 Hz. Un tom ou une caisse claire grave compte aussi.

### Synchronisation

1. À chaque callback, la sortie audio note quand la prochaine trame sortira de la carte son.
2. Chaque mesure (bandes, kick, phase) reçoit l'heure où son bloc sera **entendu**, retard compris.
3. Le processus des visuels cale son horloge sur celle de l'application, puis dessine l'état musical
   de l'instant où l'image sera **visible**. L'image ne dépend que de cet instant.
4. Grâce au retard, l'IA travaille sur un instant futur, jusqu'à 300 ms d'avance. Ses images sont
   rangées par heure et affichées au bon moment. Sans retard, elles arrivent un peu tard, mais les
   shaders restent synchronisés.

**Latence cachée.** Les effets des pilotes ajoutent un délai que Windows n'annonce pas : 47 ms sur la
machine d'essai. Rust-DJ réécoute donc sa sortie une à deux secondes et cherche de combien elle est
en retard sur ce qu'il a calculé. La musique sert de repère, aucun son de test n'est joué. Mesure
refaite si la sortie change. Impossible en mode exclusif et hors Windows : la latence annoncée est
alors utilisée.

### Pannes

| Événement | Réaction |
|---|---|
| Plantage du processus des visuels | relancé en 1 à 2 s |
| Affichage figé 8 s | arrêté, puis relancé |
| 2ᵉ panne en 2 min | relancé sans IA |
| 4ᵉ panne en 2 min | abandon, message dans le panneau |
| Fenêtre fermée par l'utilisateur | pas de relance |
| Application arrêtée ou plantée | les visuels se ferment seuls |

Le retard du son ne change pas pendant une relance. Le journal est dans `visuels.log`, à côté de la
bibliothèque.

## Paliers

| Palier | Conditions | Affichage |
|---|---|---|
| `Max` | VRAM dédiée ≥ 10 Go, et seulement après le mini benchmark | jusqu'à 4K + IA 768×768 en continu |
| `Ultra` | VRAM dédiée ≥ 8 Go, inférence < 25 ms | jusqu'à 4K + IA 512×512 en continu |
| `Balanced` | unifiée ≥ 16 Go ou VRAM ≥ 6 Go, inférence ≤ 60 ms | jusqu'à 4K + IA 384×384 interpolée |
| `AsyncLoops` | inférence > 60 ms, ou unifiée de 8 à 16 Go | jusqu'à 4K + boucles de 4 temps générées en fond |
| `PureShaders` | VRAM < 6 Go, batterie, ou IA refusée | shaders seuls (de 540p à 4K) |

Choix faits là où le cahier des charges laissait un doute :

- L'inférence est mesurée en 512×512. Même à 25 ms, elle ne tient pas dans une image de 16,7 ms :
  l'IA tourne donc à part, à 30 images/s au plus, et le shader interpole.
- Mémoire unifiée ≥ 16 Go mais inférence > 60 ms : `AsyncLoops`. Idem pour une carte ≥ 8 Go lente.
- Les cartes « 8 Go » déclarent un peu moins de 8 Gio : le seuil réel est de 7,5 Gio (5,5 pour 6 Go).
- Enveloppe mémoire : 37,5 % de la RAM si elle est unifiée, sinon VRAM moins 2 Go. TensorRT, CUDA
  et ROCm reçoivent ce plafond. DirectML, CoreML, MIGraphX et QNN n'offrent pas ce réglage : elle
  sert alors seulement à choisir le palier.
- `AdapterInfo` ne donne pas la VRAM : elle est lue par DXGI (Windows) ou Vulkan (Linux).

### Définition du fond

540p, 720p, 1080p, 1440p ou 4K. La plus haute que la carte tient, et jamais plus que la fenêtre n'en
montre : dans une petite fenêtre, le rendu reste en 1080p et passe en 4K en plein écran sur un écran
4K. Le panneau affiche la définition réellement calculée. L'image de l'IA garde sa taille (384, 512
ou 768) et prend les contours du fond.

### Calibration

Moins de 3 s de mesures : 30 images en 720p, 30 en 1080p, 30 en 4K si le
1080p est assez rapide, 2 inférences d'échauffement et 8 mesurées,
puis 30 images pendant que l'IA tourne. Le chargement du modèle est compté à part. Une marge de
25 % est exigée sur le budget de 16,7 ms.

Le résultat est gardé dans `visual_profile.json`, par GPU, pilote, backend, version d'ONNX Runtime et
modèles. Un changement de l'un d'eux relance la calibration. Sur batterie, rien n'est enregistré.

### Mini benchmark

La calibration choisit vite un palier. Le benchmark, lui, fait tourner le vrai moteur dans chacun des
paliers, hors écran, sur une musique simulée :

1. 1,3 s à la cadence de l'écran, pour mesurer ce que l'IA produit et en combien de temps ;
2. 0,5 s sans pause, pour connaître la cadence maximale. Peu chargée, une carte graphique ralentit :
   sans cette phase, 540p paraissait plus lent que 1080p.

Le fond seul est essayé de la 4K au 540p. Les paliers avec IA partent de la meilleure définition
fluide et descendent, jamais sous 1080p. `Max` n'est conseillé qu'à partir de 24 images d'IA par
seconde : plus nette mais plus saccadée, l'IA n'est pas meilleure. Au démarrage suivant, le palier
choisi est repris, sinon le palier conseillé.

| Résultat | Calcul |
|---|---|
| Images/s | 95 % des images plus rapides, 20 % de marge, limité par l'écran |
| Oui / saccadé / non | au moins 60, de 30 à 60, moins de 30 images/s |
| Retard du son | 1,5 image + 35 ms d'analyse ; avec l'IA en direct, + délai de l'IA (95 %) + 30 ms |

Le retard ne compte pas sur la latence de la carte son : il suffit donc même en mode exclusif. Un
palier est aussi refusé sur batterie, sans assez de mémoire, ou si l'IA demande plus de 300 ms.

```
cargo run --release -p dj-visual --example visuels -- --benchmark
```

### Garde-fou

À chaque image, il retient le pire de deux valeurs : la durée GPU de nos shaders, et l'âge des
images envoyées mais pas finies. La seconde voit le retard dû à l'IA ou à un autre travail, que les
horodatages GPU ignorent. Si la moyenne de 60 images dépasse 13,3 ms (80 %), la qualité baisse
d'un cran : retour au 1080p, puis palier, puis définition. L'image stylisée disparaît en fondu avant tout changement de
modèle. Il ne remonte jamais seul : utiliser « Recalibrer ».

## Installer l'IA

ONNX Runtime est chargé à l'exécution depuis un chemin précis. Jamais par son nom : Windows en a une
version ancienne dans System32. Version 1.22 ou plus récente.

```
%APPDATA%\RustDJ\           dossier de la bibliothèque ; target/visuels pour l'exemple
├── onnxruntime/           onnxruntime.dll et les fichiers livrés avec
└── models/                style_384, style_512 et style_768 en _fp16.onnx (et _int8 pour Snapdragon)
```

`ORT_DYLIB_PATH` et `RUST_DJ_MODELS` permettent d'autres emplacements.

| Machine | Ordre d'essai | Paquet PyPI contenant la bibliothèque |
|---|---|---|
| NVIDIA, Windows | TensorRT, CUDA, DirectML | `onnxruntime-directml` (léger) ou `onnxruntime-gpu` + CUDA |
| NVIDIA, Linux | TensorRT, CUDA | `onnxruntime-gpu` + CUDA |
| AMD ou Intel, Windows | DirectML | `onnxruntime-directml` |
| AMD, Linux | MIGraphX, ROCm | `onnxruntime-migraphx` |
| Apple | CoreML | `onnxruntime` |
| Snapdragon | QNN (INT8), DirectML | `onnxruntime-qnn` 1.x |

- `onnxruntime-directml` : copier `onnxruntime.dll` **et** `DirectML.dll`.
- ROCm a été [retiré d'ONNX Runtime 1.23](https://newreleases.io/project/pypi/onnxruntime/release/1.23.0)
  au profit de MIGraphX.
- `onnxruntime-qnn` 2.x est devenu [un module à enregistrer](https://github.com/onnxruntime/onnxruntime-qnn),
  ce que `dj-visual` ne fait pas encore.
- La première compilation TensorRT peut durer plusieurs minutes ; elle est ensuite relue du disque.

**Pas de repli sur le processeur.** `session.disable_cpu_ep_fallback` fait échouer le chargement dès
qu'une opération irait sur le processeur. Une inférence de plus de 400 ms est aussi refusée.

## Exporter un modèle

Contrat : une entrée et une sortie `[1, 3, N, N]`, `f32`, RVB de 0 à 1, taille fixe.

```
uv venv .venv-visuels
uv pip install --python .venv-visuels torch onnx onnxruntime onnxconverter-common pillow
```

Modèle d'essai, à poids **aléatoires** : il a le coût d'un vrai modèle, pas son style.

```
python tools/visuals/export_model.py --out target/visuels/models --demo
```

Vrai style : poids « fast neural style » de l'exemple officiel de PyTorch. Vérifier leur licence
avant de les distribuer.

```
python tools/visuals/export_model.py --out target/visuels/models --weights candy.pth
```

### GPU de 8 Go : FP16

- FP16 divise par deux la taille des poids et des images intermédiaires, avec un écart de 0,01
  niveau sur 255 sur le modèle d'essai. Entrée et sortie restent en `f32`.
- Taille fixe : exigée par CoreML et QNN, et TensorRT évite ainsi de recompiler.
- Trop lent ? `--width 16` divise le calcul par 4 environ, mais demande des poids entraînés à cette
  largeur.
- INT8 n'apporte en général rien sur GPU avec DirectML, et dégrade les dégradés.

### NPU Snapdragon : INT8

```
python tools/visuals/export_model.py --out target/visuels/models --weights candy.pth \
    --int8 --calibration target/visuels/captures
```

- Poids sur 8 bits, activations sur 16 bits : en 8 bits, les dégradés se découpent en bandes.
- Calibrer avec de vraies captures du visuel : `--mesure 60 --captures target/visuels/captures`.
- Si QNN refuse le modèle, la cause probable est `InstanceNormalization` : la remplacer par une
  normalisation par lot à l'entraînement. Le message exact s'affiche à la ligne « IA ».

## Interface graphique

`Gpu::backends` choisit pour les visuels et, sous Windows, pour l'interface : DirectX 12 sous Windows, Metal
sous macOS, Vulkan sous Linux. Vulkan est exclu sous Windows : le pilote Intel `igvk64.dll` 31.0.101.2127
plante (0xC0000005) pendant l'ouverture de la carte, et un plantage natif ne se rattrape pas. `WGPU_BACKEND`
l'emporte. La calibration étant gardée par backend, elle est refaite une fois après ce changement.

## Mesures

RTX 4060 Ti 16 Go, i9-11900, Windows 11, modèle d'essai, ONNX Runtime 1.24.4 avec DirectML.

| Mesure | Vulkan | DirectX 12 |
|---|---|---|
| Scène 1080p, p90 | 0,40 ms | 0,38 ms |
| Inférence 512×512, médiane | 7,8 ms | 7,7 ms |
| 1080p pendant l'IA, attente comprise, p90 | 1,0 ms | 2,6 ms |
| Images affichées | 60,0/s | 60,0/s |
| Images stylisées | 28,7/s | 29,9/s |
| Mesures de calibration | 654 ms | 665 ms |

- **Audio** : aucune coupure ni dépassement pendant tous les essais, y compris avec le processeur
  saturé, le rendu et l'IA actifs. Avec la copie du mix, le pire callback observé, tous essais
  confondus, a duré 0,85 ms sur les 10 ms disponibles.
- **Synchro**, son réécouté à la sortie de Windows, retard de 500 ms, IA active : heure prévue à
  +2,7 ms du son, image à +7,4 ms (médianes ; une image dure 16,7 ms). Retard nul : +4,1 et +5,1 ms.
- **Source externe**, sortie de Windows réécoutée, IA active, fenêtre ouverte : 70 images/s, kicks datés à
  -1,3 ms du son, image à +68 ms (médianes, de +59 à +81), images d'IA en retard de 82 ms. Tempo trouvé à moins
  d'un BPM près, y compris sur un son très faible joué par un autre programme.
- **Pannes** : plantage et blocage provoqués pendant la lecture, en partagé et en exclusif 3 ms.
  Aucune coupure audio.
- **Benchmark** (15 s) : tous les paliers à 60 images/s ou plus. Retards conseillés : Max 200 ms, Ultra
  160 ms, Balanced 180 ms, boucles et shaders 60 ms. Vérifiés en vrai : aucun retard de l'IA, image à moins de
  10 ms du son. En dessous, l'écart apparaît : IA en retard de 16 ms avec 50 ms, image en retard de
  38 ms sans retard en mode exclusif.
- **4K** : 1,66 ms par image (p90), contre 0,40 en 1080p. Essayée 8 s sans fenêtre, faute d'écran 4K :
  60 images/s, image à moins de 10 ms du son (médiane), aucune coupure, avec `Max`, `Ultra` et sans IA.
  Limite mesurée : 172 images/s avec `Max`. L'IA en 768×768 donne 20 images/s, contre 30 en 512×512.
- **Machine lente** simulée par un rendu logiciel sous Linux : 1080p et 720p saccadés (36 et 54
  images/s), 540p conseillé (63).
- **Garde-fou** : GPU saturé par 25 dessins 8K dans la même file, Ultra descend jusqu'à PureShaders
  540p en 4 s. Le rendu garde 60 images/s côté processeur, sans attente de plus de 2,3 ms.

## Limites

- **Non essayé** : macOS et CoreML, Snapdragon et QNN, AMD, TensorRT, CUDA, cartes de 6 à 8 Go,
  portable sur batterie. Le code existe, mais rien ne prouve qu'il marche.
- **Intel** : les visuels s'ouvrent sur un PC, sans mesure de cadence ni de synchro.
- **Source externe** : mesurée sur une seule sortie Realtek, avec des pistes au kick régulier. Avec une DJControl
  Inpulse 500, les visuels suivent le son, sans mesure. Aucune entrée essayée. Un tempo hors de 85 à 170 BPM est lu au double ou à la moitié, et la
  mesure (premier temps) n'est pas connue.
- Aucun vrai modèle de style n'a été essayé : la vitesse est représentative, pas l'esthétique.
- La latence de l'écran est estimée (1,5 balayage), pas mesurée : aucune caméra n'a filmé l'écran.
  Régler « Avance de l'image » à l'œil avec un projecteur.
- L'interface de Rust-DJ reste dans le processus du son : une panne de pilote qui la ferait planter
  couperait la musique.
- Les images passent par la mémoire centrale entre wgpu et ONNX Runtime. Un partage direct ferait
  gagner environ une image de retard, au prix de code propre à chaque plateforme.
- Le passage sur batterie n'est vu qu'au démarrage ou à la recalibration.
- « Recalibrer » fige les visuels environ une seconde ; le son continue.
