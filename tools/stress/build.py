"""Таблицы ударений для Джарвиса из словарей RUAccent (MIT) и espeak-ng голоса.

- fixes.tsv.gz: слово<TAB>номер ударной гласной (с 0) — только слова, где espeak (голос)
  ставит ударение иначе, чем словарь RUAccent. Джарвис зовёт espeak и переставляет ударение
  лишь во фразах с такими словами — остальные звучат как раньше и без задержки.
- yo.tsv.gz: слово с «е»<TAB>то же с «ё» (однозначные случаи; «все/всё» сюда не входят).

Таблицы вшиваются в программу (crates/jarvis-audio/src/stress/*.tsv.gz).
Нужны: словари RUAccent в models/ruaccent/ (accents, omographs, yo_words .json.gz —
https://huggingface.co/ruaccent/accentuator, папка dictionary) и libespeak-ng.dll
(tools/voice/out/espeak-ng-1.52, см. tools/stress/espeak.py). Только стандартная библиотека Python.
Запуск: py -3 tools/stress/build.py
"""
import gzip, json, sys, time
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
from espeak import Espeak
from learn import ipa_nuclei, letter_vowels, stress_of

ROOT = Path(__file__).resolve().parents[2]
DICT = ROOT / "models" / "ruaccent"
OUT = ROOT / "crates" / "jarvis-audio" / "src" / "stress"

def load(name):
    return json.load(gzip.open(DICT / name, "rt", encoding="utf-8"))

def write_gz(path, text):
    """gzip без времени в заголовке: одинаковые таблицы — одинаковые файлы."""
    with open(path, "wb") as raw, gzip.GzipFile(filename="", mode="wb", compresslevel=9, fileobj=raw, mtime=0) as f:
        f.write(text.encode("utf-8"))

def main():
    OUT.mkdir(parents=True, exist_ok=True)
    acc, omo, yo = load("accents.json.gz"), load("omographs.json.gz"), load("yo_words.json.gz")
    e = Espeak()
    fixes, stats, t = [], {}, time.time()
    def count(k):
        stats[k] = stats.get(k, 0) + 1
    for w, form in acc.items():
        if w in omo:
            count("омограф — пока не трогаем"); continue
        if "ё" in w or form.count("+") != 1 or not w.isalpha() or w != w.lower():
            count("ё / несколько ударений / не буквы"); continue
        target = stress_of(form)
        vow = letter_vowels(w)
        if len(vow) < 2:
            count("один слог"); continue
        ipa = e.word(w)
        nuc, st = ipa_nuclei(ipa)
        if " " in ipa or len(nuc) != len(vow) or len(st) != 1:
            count("звуки не разложить по слогам"); continue
        if st[0] == target:
            count("совпало"); continue
        count("исправление"); fixes.append((w, target))
    fixes.sort(key=lambda x: x[0].encode("utf-8"))
    write_gz(OUT / "fixes.tsv.gz", "".join(f"{w}\t{n}\n" for w, n in fixes))
    yo_rows = sorted(((k, v) for k, v in yo.items() if k.isalpha() and len(k) == len(v)), key=lambda x: x[0].encode("utf-8"))
    write_gz(OUT / "yo.tsv.gz", "".join(f"{k}\t{v}\n" for k, v in yo_rows))
    report = [f"{time.time()-t:.0f} с", *(f"{k}: {v}" for k, v in sorted(stats.items(), key=lambda kv: -kv[1])), f"ё-слов: {len(yo_rows)}"]
    print("\n".join(report))

if __name__ == "__main__":
    main()
