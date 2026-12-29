"""Rassemble les licences des bibliothèques contenues dans le programme.

    python scripts/licences.py SORTIE.txt CIBLE...

Lit `cargo metadata` et les textes livrés avec chaque crate. Signale ceux qui n'en livrent pas.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

NAME = re.compile(r"(licen[cs]e|copying|notice|copyright|ofl|ufl)", re.I)

# Seulement ce qui finit dans le programme : ni outils de compilation, ni tests.
packages, used = {}, set()
for target in sys.argv[2:]:
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        check=True, capture_output=True).stdout)
    packages |= {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo, seen = [i for i in nodes if packages[i]["name"] == "dj-ui"], set()
    while todo:
        i = todo.pop()
        if i not in seen:
            seen.add(i)
            todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    used |= seen
assert used, "indiquer au moins une cible"

libs = sorted((packages[i] for i in used if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))
texts, missing, summary = {}, [], []
for p in libs:
    label = f"{p['name']} {p['version']}"
    summary.append(f"{label} : {p['license'] or 'voir le texte'} : {p['repository'] or 'https://crates.io/crates/' + p['name']}")
    folder = Path(p["manifest_path"]).parent
    files = [f for f in folder.rglob("*") if f.is_file() and NAME.search(f.name)
             and f.suffix.lower() in ("", ".txt", ".md", ".mit", ".apache", ".bsd", ".zlib", ".mpl")]
    for f in files:
        text = f.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n").strip()
        texts.setdefault(text, []).append(label)
    if not files:
        missing.append(f"{label} ({p['license']})")

rule = "\n\n" + "=" * 78 + "\n"
out = ["Rust-DJ contient les bibliothèques suivantes, sous leurs propres licences.\n"
       "Leur code source est disponible à l'adresse indiquée.\n\n" + "\n".join(summary)
       + "\n\nBibliothèque standard de Rust : MIT ou Apache-2.0, https://github.com/rust-lang/rust"]
if missing:
    out.append("Sans texte de licence dans le paquet publié, licence déclarée :\n\n" + "\n".join(missing))
out += [", ".join(sorted(set(who))) + "\n\n" + t for t, who in texts.items()]
Path(sys.argv[1]).write_text(rule.join(out) + "\n", encoding="utf-8", newline="\n")
sys.stdout.reconfigure(encoding="utf-8")
print(f"{len(libs)} bibliothèques, {len(texts)} textes, {len(missing)} sans texte : {', '.join(missing)}")
print("Licences :", ", ".join(sorted({p["license"] or "?" for p in libs})))
