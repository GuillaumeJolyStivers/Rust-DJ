# Plan de développement

Établi le 28 décembre 2026, à partir du code (commit `d1ebea9`) et des
[limites connues](ARCHITECTURE.md#6-limites-connues).

**Objectif de la version 1.0 : jouer un set complet de deux heures, avec un contrôleur et un casque,
sans incident.** Tout ce qui n'y contribue pas vient après.

| Étape | Résultat | Taille | Dépend de |
|---|---|---|---|
| 0. Socle | Windows et Linux vérifiés en local, macOS à chaque version | S | – |
| 1. Fiabilité | L'application tient des heures et se remet des pannes | M | 0 |
| 2. Rythme | Grilles justes sur de vrais morceaux, sync continu | L | 0 |
| 3. Matériel | Un contrôleur réel et une pré-écoute casque validés | M | 1, et le matériel |
| **→ 0.5** | **Premier vrai set, chez soi** | | 1, 2, 3 |
| 4. Son | Key-lock, limiteur, enregistrement | L | 1 |
| 5. Bibliothèque | Préparer un set : playlists, tri, gain automatique | M | 2 |
| 6. Distribution | Installeurs Windows, macOS et Linux | M | 0 à 5 |
| **→ 1.0** | **Set de deux heures en conditions réelles** | | tout |

Tailles relatives (S, M, L), pas des durées : le rythme dépendra surtout des écoutes et des essais
sur du vrai matériel. Les étapes 1 et 2 sont indépendantes et peuvent s'inverser.

## Étape 0 : socle (S)

- [x] Clippy et tests sous Windows et Linux (WSL), en local : `pwsh scripts/check.ps1`.
- [x] Clippy et tests sous macOS sur GitHub, seulement pour une version (étiquette `v*`) ou à la
      demande.
- [x] Version de Rust fixée par un `rust-toolchain.toml`.
- [ ] Licence choisie et fichiers `LICENSE` ajoutés. `Cargo.toml` annonce « MIT OR Apache-2.0 »,
      sans les textes.

**Terminé quand** les trois systèmes sont au vert. Cela prouve la compilation et les tests, pas le
son : ces vérifications n'ouvrent aucune carte audio.

## Étape 1 : fiabilité (M)

- [ ] **Écouter.** Tous les essais ont été muets. Écouter chaque mode de sortie, les EQ, le filtre,
      les boucles, le scratch.
- [ ] **Réglages mémorisés** : sortie, mode de latence, routage casque, contrôleur, courbe de
      crossfader. Rien n'est conservé aujourd'hui.
- [ ] **Moteur perdu** : si le flux ne rend pas le moteur en une seconde, l'application demande un
      redémarrage. En recréer un et recharger les pistes.
- [ ] **Retour au mode standard** quand la sortie exclusive est prise : essayer dans l'application.
- [ ] **Journal** dans le dossier de données : coupures, pannes de sortie, erreurs de décodage. Écrit
      hors du thread audio.
- [ ] **Endurance** : quatre heures de `rt_probe`, puis quatre heures d'application en lecture.
- [ ] Latence totale, du bouton au son, mesurée avec un micro ou un câble de bouclage.

**Terminé quand** quatre heures de lecture donnent 0 coupure et une mémoire stable, et qu'une carte
son débranchée puis rebranchée n'arrête pas le set.

## Étape 2 : rythme (L)

Le plus gros risque fonctionnel : la détection n'a été testée que sur des rythmes synthétiques.

- [ ] **Mesurer d'abord** : environ 100 morceaux de tes styles, BPM vérifiés à la main. Rapport
      automatique : tempo exact, erreur d'octave (moitié ou double), phase fausse.
- [ ] Corriger l'algorithme selon ces erreurs, puis garder le corpus comme test de non-régression.
      Les fichiers restent hors du dépôt (droits d'auteur).
- [ ] **Migrations SQLite** : le schéma n'a qu'une version et aucun chemin de mise à niveau. À faire
      avant la grille modifiable, qui ajoute des colonnes.
- [ ] **Grille modifiable** : décaler, ×2, ÷2, tap tempo, placer le premier temps. À stocker à part :
      aujourd'hui, une nouvelle analyse écrase la grille enregistrée.
- [ ] **Premier temps de la mesure** : réglage manuel, détection automatique ensuite.
- [ ] **Sync continu** : un deck maître, l'autre suit son tempo et corrige la phase en douceur. SYNC ne
      cale qu'une fois aujourd'hui.
- [ ] *Quantize* : hot cues et boucles manuelles calés sur le temps. Les boucles de N temps le sont déjà.

**Terminé quand** au moins 95 % du corpus a le bon tempo, que le reste se corrige en quelques
secondes, et que deux morceaux synchronisés restent calés dix minutes, tempo modifié compris.

Le tempo variable (batteur, vieux disques) demande une autre représentation de la grille : après 1.0.

## Étape 3 : matériel (M)

- [ ] **Un seul contrôleur de référence**, vérifié bouton par bouton. Le mapping DDJ-400 a été
      écrit de mémoire.
- [ ] Reconnexion automatique du contrôleur débranché.
- [ ] **Assistant de mapping** : toucher un bouton, choisir l'action, enregistrer le TOML.
- [ ] Pré-écoute sur les sorties 3-4 d'une vraie carte à quatre canaux. Le mode standard utilise le
      format par défaut de Windows : vérifier qu'il expose bien quatre canaux.
- [ ] Réglage de la sensibilité des jogs, à la main.

**Terminé quand** un mix de 30 minutes se fait sans toucher au clavier ni à la souris.

## Étape 4 : son (L)

- [ ] **Key-lock** : changer le tempo sans changer la hauteur. Le point le plus technique du plan.
      Commencer par une maquette hors ligne, comparée à l'oreille, avant toute intégration.
      Vérifier la licence et le comportement temps réel de la bibliothèque retenue.
- [ ] **Limiteur** à anticipation sur le master, à la place du simple écrêteur. Il ajoute un peu de
      latence, à mesurer.
- [ ] **Enregistrement du mix** en WAV : file SPSC vers un thread d'écriture. Si le disque ralentit,
      l'enregistrement perd des données et le signale ; le son, jamais.
- [ ] Deux ou trois effets calés sur le tempo : écho, réverbération, *roll*.
- [ ] Filtre anti-repliement pour les fortes accélérations, si l'écoute montre qu'il manque.

**Terminé quand** chaque ajout passe le test zéro allocation, que le moteur reste sous 25 % du budget
à 3 ms dans le pire cas, et que le key-lock convient à l'oreille à ±8 %.

## Étape 5 : bibliothèque (M)

- [ ] Reconnaître un fichier déplacé ou renommé. Les pistes sont identifiées par leur chemin : leurs
      cues sont perdus sinon.
- [ ] Playlists, tri par colonne, historique du set.
- [ ] Volume perçu (LUFS) et gain automatique au chargement.
- [ ] Tonalité et suggestion de morceaux compatibles.
- [ ] AAC/M4A, puis Opus si besoin.
- [ ] Hot cues nommés et colorés, boucles enregistrées.

**Terminé quand** un set se prépare entièrement dans l'application, avec 10 000 pistes sans ralentissement.

## Étape 6 : distribution (M)

- [ ] Essais réels sous Linux (PipeWire) et macOS : son, MIDI, dialogues, endurance.
- [ ] Installeurs produits par l'intégration continue, avec icône et numéro de version.
- [ ] Signature Windows et notarisation macOS, si diffusion publique : comptes payants.
- [ ] Guide d'utilisation court et mappings documentés.

**Terminé quand** une autre personne installe l'application et mixe sans aide.

## Après la 1.0

Quatre decks (le moteur en suppose deux partout : `DeckId`, `Params`, `Engine`), stems, ASIO, HID,
vinyle à timecode, tempo variable, casque sur une deuxième carte son.

## Règles valables à chaque étape

1. Ni allocation, ni verrou, ni E/S sur le thread audio. `no_alloc` couvre toute nouvelle commande.
2. Un changement de son voulu met à jour l'empreinte `golden`, dans un commit à part.
3. `engine_bench` avant et après tout ajout au moteur.
4. Toute limite découverte rejoint `ARCHITECTURE.md`.

## Risques

| Risque | Effet | Parade |
|---|---|---|
| BPM faux sur de vrais morceaux | Sync, boucles et effets inutilisables | Mesurer dès le début, grille modifiable |
| Key-lock décevant ou trop lourd | Retard de l'étape 4 | Maquette d'abord ; la 0.5 n'en dépend pas |
| Pas de contrôleur sous la main | Étape 3 bloquée | Le choisir dès maintenant, avancer 1 et 2 |
| Pilote audio instable en exclusif | Coupures en public | Endurance sur la machine du set, mode 5 ou 10 ms |
| Une régression macOS passe inaperçue jusqu'à la version | Correction tardive | Lancer la vérification à la demande après un changement propre à un système |

## Décisions à prendre

| Question | Nécessaire pour |
|---|---|
| Usage personnel ou diffusion publique ? | Licence, signature, étape 6 |
| Quel contrôleur, avec quelle carte son ? | Étape 3 |
| Quels styles de musique ? | Corpus de l'étape 2 |
| Linux et macOS dès la 1.0 ? | Étape 6 |
