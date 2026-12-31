# Plan de développement

Mis à jour le 28 décembre 2026, après l'ajout des visuels, à partir du code, des
[limites du moteur](ARCHITECTURE.md#6-limites-connues) et de [celles des visuels](VISUELS.md#limites).

**Objectif de la version 1.0 : jouer un set complet de deux heures, avec un contrôleur, un casque et des
visuels sur un second écran, sans incident.** Tout ce qui n'y contribue pas vient après.

**Où on en est** : le moteur, l'interface et les visuels fonctionnent et sont testés, mais presque
tout a été vérifié par des mesures. Il manque l'épreuve du réel : oreille, vrais morceaux, contrôleur,
projecteur. Les prochaines étapes servent d'abord à cela.

| Étape | Résultat | Taille | Dépend de |
|---|---|---|---|
| 0. Socle ✔ | Windows et Linux vérifiés en local, macOS à chaque version | S | – |
| 1. Fiabilité | L'application tient des heures et se remet des pannes | M | 0 |
| 2. Rythme | Grilles justes sur de vrais morceaux, sync continu | L | 0 |
| 3. Matériel | Un contrôleur réel et une pré-écoute casque validés | M | 1, et le matériel |
| **→ 0.5** | **Premier vrai set, chez soi** | | 1, 2, 3 |
| 4. Visuels sur scène | Un vrai style, un vrai projecteur, réglages gardés | M | 1 ; 2 pour le calage |
| 5. Son | Key-lock, limiteur, enregistrement | L | 1 |
| 6. Bibliothèque | Préparer un set : playlists, tri, gain automatique, auto-mix | M | 2 |
| 7. Distribution | Installeurs Windows, macOS et Linux | M | 0 à 6 |
| **→ 1.0** | **Set de deux heures en conditions réelles, avec visuels** | | tout |

Tailles relatives (S, M, L), pas des durées : le rythme dépendra surtout des écoutes et des essais
sur du vrai matériel. Les étapes 1 et 2 sont indépendantes et peuvent s'inverser, comme les étapes 4, 5 et 6.

**Prochaine action** : la suite de l'étape 1, à commencer par l'écoute.

## Étape 0 : socle (S)

- [x] Clippy et tests sous Windows et Linux (WSL), en local : `pwsh scripts/check.ps1`.
- [x] Clippy et tests sous macOS sur GitHub, seulement pour une version (étiquette `v*`) ou à la
      demande.
- [x] Version de Rust fixée par un `rust-toolchain.toml`.
- [x] Licence « MIT OR Apache-2.0 », textes ajoutés.

**Terminé quand** les trois systèmes sont au vert. Cela prouve la compilation et les tests, pas le
son : ces vérifications n'ouvrent aucune carte audio.

## Étape 1 : fiabilité (M)

- [ ] **Écouter.** Tous les essais ont été muets. Écouter chaque mode de sortie, les EQ, le filtre,
      les boucles, le scratch.
- [x] **Réglages mémorisés** : sortie, mode de latence, routage casque, contrôleur, courbe de
      crossfader, type de visuels, retard du son, avance de l'image.
- [x] **Moteur perdu** : un successeur reprend pistes, positions, cues et boucles. Un pilote figé ne
      bloque plus l'interface, et un son arrêté sans erreur est relancé.
- [ ] **Retour au mode standard** quand la sortie exclusive est prise : essayer dans l'application.
- [x] **Journal** dans le dossier de données : coupures, pannes de sortie, erreurs de décodage,
      plantages. Écrit hors du thread audio.
- [x] **Endurance** de l'application : quatre heures en mode standard, avec les visuels. 0 coupure, 0 panne,
      mémoire stable, 70 images/s (29 décembre 2026, `scripts/endurance.ps1`).
- [ ] Endurance en mode exclusif, à 3 ms : `rt_probe`, puis l'application.
- [x] **Écran gardé allumé** et ordinateur éveillé pendant la lecture, sur les trois systèmes. Écran éteint,
      les visuels tombaient de 70 à 4 images/s. À vérifier encore sur un vrai bureau Linux et un vrai Mac.
- [ ] **Enceintes Bluetooth gardées en éveil** : sur une sortie Bluetooth, envoyer en continu un bruit
      blanc très faible, inaudible. Sinon l'enceinte passe en économie d'énergie pendant les silences,
      et le son revient avec un gros retard ou un début coupé.
  - Actif seulement en Bluetooth, détecté à l'ouverture de la sortie, avec un réglage auto / oui / non.
  - Ajouté en toute fin de chaîne, après le volume master : présent aussi decks à l'arrêt ou volume à
    zéro. Absent des VU, des visuels et de l'enregistrement.
  - Niveau à trouver sur de vraies enceintes : assez fort pour les garder en éveil (un signal trop
    faible peut compter comme du silence), assez faible pour ne pas s'entendre.
  - Ne supprime pas la latence normale du Bluetooth : le signaler dans l'interface, et en tenir compte
    dans le retard des visuels.
- [ ] Latence totale, du bouton au son, mesurée avec un micro ou un câble de bouclage.

**Terminé quand** quatre heures de lecture donnent 0 coupure et une mémoire stable, et qu'une carte
son débranchée puis rebranchée n'arrête pas le set. En Bluetooth, le son repart sans retard ajouté
après dix minutes de silence. Une heure de lecture sans toucher l'ordinateur laisse l'écran allumé.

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

## Étape 4 : visuels sur scène (M)

Déjà fait : processus séparé, synchro mesurée, IA locale, test de l'ordinateur, rendu jusqu'en 4K.

- [ ] **Un vrai modèle de style.** Tout a été mesuré avec un modèle d'essai aux poids aléatoires : la
      vitesse est connue, pas le résultat à l'œil. En choisir ou en entraîner deux ou trois, avec une
      licence qui permet de les distribuer, puis les exporter en 384, 512 et 768.
- [ ] Changer de style depuis le panneau, puis sans coupure visible pendant le set.
- [ ] **Vrai second écran ou projecteur** : plein écran sur l'écran choisi, retard filmé (son et image
      ensemble), « Avance de l'image » réglée. Essayer un écran 4K.
- [ ] **Mixer avec le retard du son** : vérifier à l'oreille que le casque reste en direct pendant que
      la salle est retardée. Dépend de la carte à quatre canaux de l'étape 3.
- [x] **Son externe** : les visuels suivent une sortie Windows ou une entrée, avec tempo en direct.
- [x] Son externe avec la DJControl Inpulse 500 : les visuels suivent le son.
- [ ] Son externe : justesse du tempo sur de vrais mixes, débranchement en marche, capture d'une entrée.
- [ ] Autres scènes que le kaléidoscope, et choix de la scène au contrôleur.
- [x] Correctif du plantage Intel (Vulkan exclu sous Windows, 0.1.2) confirmé sur le PC Intel : l'interface et
      les visuels s'ouvrent. Cadence non mesurée.
- [ ] Au moins une carte AMD ou Intel, et un portable sur batterie.
- [ ] Si l'IA en 768×768 vaut le coup à l'œil : partager les images sur la carte sans passer par la
      mémoire centrale, pour dépasser les 20 images d'IA par seconde.

**Terminé quand** un set d'une heure se joue avec un vrai style sur un projecteur, sans panne, et que
l'image paraît calée sur le kick à quelqu'un qui n'a pas développé le logiciel.

## Étape 5 : son (L)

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

## Étape 6 : bibliothèque (M)

- [ ] Reconnaître un fichier déplacé ou renommé. Les pistes sont identifiées par leur chemin : leurs
      cues sont perdus sinon.
- [ ] Playlists, tri par colonne, historique du set.
- [ ] Volume perçu (LUFS) et gain automatique au chargement.
- [ ] Tonalité et suggestion de morceaux compatibles.
- [ ] AAC/M4A, puis Opus si besoin.
- [ ] Hot cues nommés et colorés, boucles enregistrées.
- [ ] **Auto-mix** : enchaîner seul les morceaux d'un dossier, avec des transitions simples, le temps
      d'une petite pause pendant le set.
  - Choisir un dossier, puis un bouton. L'auto-mix prend la suite du morceau en cours, sans le couper.
  - Transition : fondu de 16 ou 32 temps, tempos calés et basses échangées. Si les tempos sont trop
    éloignés ou la grille douteuse, simple fondu de quelques secondes.
  - Ordre du dossier ou aléatoire, sans répétition avant la fin du dossier. Silences de début et de fin
    sautés, volumes égalisés par le gain automatique.
  - Reprendre la main à tout moment : toucher un deck ou le crossfader arrête l'auto-mix, sans saut de
    son. Le morceau suivant et le temps avant la transition restent affichés.
  - Un fichier illisible est sauté et noté dans le journal : jamais de silence.

**Terminé quand** un set se prépare entièrement dans l'application, avec 10 000 pistes sans ralentissement,
et que l'auto-mix tient une heure sans silence ni intervention.

## Étape 7 : distribution (M)

- [ ] Essais réels sous Linux (PipeWire) et macOS : son, MIDI, dialogues, endurance.
- [ ] Icône dans le programme lui-même (fenêtre, `.exe`, application macOS), pas seulement dans
      l'installeur.
- [x] Archives sans installeur pour Windows, macOS et Linux, depuis la version 0.1.0.
- [x] Installeurs avec icône : Windows (Inno Setup), macOS (image disque), Ubuntu (`.deb`). Voir
      `packaging/`.
- [ ] Signature Windows et notarisation macOS : comptes payants.
- [ ] Licences des dépendances jointes aux installeurs (MPL-2.0 pour symphonia, polices d'egui…).
- [ ] **Visuels sans manipulation** : ONNX Runtime et les modèles se posent aujourd'hui à la main.
      Les joindre à l'installeur ou les proposer au téléchargement, avec contrôle d'intégrité.
- [ ] Guide d'utilisation court et mappings documentés.

**Terminé quand** une autre personne installe l'application et mixe sans aide.

## Après la 1.0

Quatre decks (le moteur en suppose deux partout : `DeckId`, `Params`, `Engine`), stems, ASIO, HID,
vinyle à timecode, tempo variable, casque sur une deuxième carte son, textes et
logos dans les visuels.

## Règles valables à chaque étape

1. Ni allocation, ni verrou, ni E/S sur le thread audio. `no_alloc` couvre toute nouvelle commande.
2. Un changement de son voulu met à jour l'empreinte `golden`, dans un commit à part.
3. `engine_bench` avant et après tout ajout au moteur.
4. Toute limite découverte rejoint `ARCHITECTURE.md` ou `VISUELS.md`.
5. Les visuels ne doivent jamais gêner le son : 0 coupure avec eux, y compris quand ils plantent.

## Risques

| Risque | Effet | Parade |
|---|---|---|
| BPM faux sur de vrais morceaux | Sync, boucles et effets inutilisables | Mesurer dès le début, grille modifiable |
| Key-lock décevant ou trop lourd | Retard de l'étape 5 | Maquette d'abord ; la 0.5 n'en dépend pas |
| Pas de contrôleur sous la main | Étape 3 bloquée | Le choisir dès maintenant, avancer 1 et 2 |
| Style décevant à l'œil, ou licence qui interdit de le distribuer | Visuels limités aux shaders | Essayer plusieurs modèles tôt ; les shaders seuls restent utilisables |
| Projecteur au retard inconnu | Image décalée du son | Le filmer sur place, régler « Avance de l'image » |
| Pilote audio instable en exclusif | Coupures en public | Endurance sur la machine du set, mode 5 ou 10 ms |
| Une régression macOS passe inaperçue jusqu'à la version | Correction tardive | Lancer la vérification à la demande après un changement propre à un système |

## Décisions à prendre

Déjà décidé : diffusion publique.

| Question | Nécessaire pour |
|---|---|
| Quel contrôleur, avec quelle carte son ? | Étape 3 |
| Quels styles de musique ? | Corpus de l'étape 2 |
| Quels styles visuels, trouvés ou entraînés ? | Étape 4 |
| Quel écran ou projecteur ? | Étape 4 |
| Linux et macOS dès la 1.0 ? | Étape 7 |
