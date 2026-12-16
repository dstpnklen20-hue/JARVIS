"""Выбор лучшего дубля синтезированных реплик (out/tts/<id>/*.wav).

Для каждого дубля: тембр (CAM++, похожесть на эталон «Запрос выполнен сэр»),
DNSMOS (quality.py), разборчивость (распознавание против текста).
Правило: среди дублей без потерянных слов (не ниже лучшего − 0.05 и не ниже
0.8) берётся дубль с наибольшим «тембр + 0.15 × OVRL»: главное — похожесть
на эталон, качество — при прочих равных. Для сравнения печатается, насколько
похожи на эталон настоящие реплики Джарвиса из фильма.

Источник — out/tts (Chatterbox, clone.py) или out/f5 (ESpeech, clone_f5.py).
Итог — out/<источник>_best/<id>.wav (громкость как у эталона), отчёт —
out/<источник>_report.csv.
Запуск: tools\\voice\\.venv\\Scripts\\python.exe tools\\voice\\pick_tts.py [tts | f5] [начало id]
"""

from __future__ import annotations

import csv
import sys
from collections import defaultdict

import numpy as np
import pyloudnorm
import soundfile as sf

from clean import TARGET_RATE, finalize
from polish import pitch_rise, polish
from quality import Quality
from select_best import REFERENCE, similarity, words
from verify import OUT, load, recognizer, transcribe

TTS = OUT / (sys.argv[1] if len(sys.argv) > 1 else "tts")
BEST = OUT / f"{TTS.name}_best"
# Только фразы с этим началом id (новый раунд): прежние итоги не трогаются,
# отчёт — в отдельный файл.
ONLY = sys.argv[2] if len(sys.argv) > 2 else ""
# Сколько лучших дублей сохранить: второй и дальше — <id>~2.wav (выбор на слух).
TOP = int(sys.argv[3]) if len(sys.argv) > 3 else 1
# Громче этого (дБ от пика) последние 50 мс — слово срезано.
END_DB = -30.0


def end_db(x: np.ndarray, rate: int = 16_000) -> float:
    """Громкость последних 50 мс звука (без тишины в конце) относительно пика."""
    nz = np.flatnonzero(np.abs(x) > 1e-4)
    if len(nz) == 0:
        return -100.0
    x = x[: nz[-1] + 1]
    win = max(1, int(0.02 * rate))
    peak = float(np.sqrt(np.convolve(x**2, np.ones(win) / win, "valid")).max()) if len(x) > win else 1.0
    tail = float(np.sqrt((x[-int(0.05 * rate) :] ** 2).mean()))
    return 20 * np.log10(tail / (peak or 1.0) + 1e-9)
MIN_WORDS = 0.8


def main() -> None:
    q = Quality()
    rec = recognizer()
    with open(OUT / "report.csv", encoding="utf-8-sig") as f:
        real = list(csv.DictReader(f, delimiter=";"))
    ref_row = next(r for r in real if r["file"] == REFERENCE)
    ref_path = OUT / "clean" / f"{ref_row['name']}.wav"
    ref_emb = q.embed(load(ref_path))

    BEST.mkdir(parents=True, exist_ok=True)
    rows, by_ref, extra_files = [], defaultdict(list), []
    for phrase_dir in sorted(p for p in TTS.iterdir() if p.is_dir() and p.name.startswith(ONLY)):
        text = (phrase_dir / "text.txt").read_text(encoding="utf-8")
        expected = words(text)
        takes = []
        for wav in sorted(phrase_dir.glob("*.wav")):
            x = load(wav)
            x = x / (np.abs(x).max() or 1.0)
            heard = transcribe(rec, x)
            sig, bak, ovr = q.mos(x)
            take = {
                "path": wav,
                "ref": wav.stem.rsplit("_", 1)[0],
                "heard": heard,
                "words": similarity(expected, heard),
                "timbre": float(q.embed(x) @ ref_emb),
                "sig": sig,
                "ovr": ovr,
                "rise": pitch_rise(x) if text.rstrip().endswith("?") else 0.0,
                "end_db": end_db(x),
            }
            takes.append(take)
            by_ref[take["ref"]].append(take)
        best_words = max(t["words"] for t in takes)
        intact = [t for t in takes if t["words"] >= max(best_words - 0.05, MIN_WORDS)] or takes
        # Конец не срезан: модель не уложилась в отведённое время — последние 50 мс
        # речи громкие (раунд 5: «в конце обрывается»). Такие — только если других нет.
        intact = [t for t in intact if t["end_db"] < END_DB] or intact
        # Вопрос — подъём тона к концу (раунд 1: «мало выражена вопросительная интонация»).
        ranked = sorted(
            intact,
            key=lambda t: t["timbre"] + 0.15 * t["ovr"] + 0.1 * float(np.clip(t["rise"] / 4, -1, 1)),
            reverse=True,
        )
        chosen = ranked[0]
        finalize(chosen["path"], BEST / f"{phrase_dir.name}.wav")
        for i, alt in enumerate(ranked[1:TOP], 2):
            finalize(alt["path"], BEST / f"{phrase_dir.name}~{i}.wav")
            extra_files.append(BEST / f"{phrase_dir.name}~{i}.wav")
        rows.append(
            {
                "id": phrase_dir.name,
                "text": text,
                "take": chosen["path"].stem,
                "timbre": round(chosen["timbre"], 2),
                "OVRL": round(chosen["ovr"], 2),
                "SIG": round(chosen["sig"], 2),
                "words": round(chosen["words"], 2),
                "rise": round(chosen["rise"], 1),
                "heard": chosen["heard"],
            }
        )
        print(
            f"{phrase_dir.name:<17} т{chosen['timbre']:.2f} {chosen['ovr']:.2f} р{chosen['words']:.2f} "
            f"{chosen['path'].stem:<12} «{text}» → «{chosen['heard']}»"
        )

    meter = pyloudnorm.Meter(TARGET_RATE, block_size=0.2)
    target = meter.integrated_loudness(sf.read(ref_path, dtype="float32")[0])
    for r in rows:
        polish(BEST / f"{r['id']}.wav", target)
    for path in extra_files:
        polish(path, target)
    suffix = f"_{ONLY.rstrip('_')}" if ONLY else ""
    with open(OUT / f"{TTS.name}_report{suffix}.csv", "w", newline="", encoding="utf-8-sig") as f:
        writer = csv.DictWriter(f, fieldnames=list(rows[0]), delimiter=";")
        writer.writeheader()
        writer.writerows(rows)

    print("\nОбразцы (все дубли): тембр / OVRL / разборчивость")
    for ref, takes in sorted(by_ref.items()):
        a = np.mean([(t["timbre"], t["ovr"], t["words"]) for t in takes], axis=0)
        print(f"  {ref:<10} {a[0]:.2f} / {a[1]:.2f} / {a[2]:.2f}")
    top = [r for r in real if r["tier"] == "как эталон" and r["file"] != REFERENCE]
    print(
        f"Для сравнения, настоящие реплики «как эталон»: тембр {np.mean([float(r['timbre']) for r in top]):.2f}, "
        f"OVRL {np.mean([float(r['OVRL']) for r in top]):.2f}"
    )
    chosen = np.mean([(r["timbre"], r["OVRL"]) for r in rows], axis=0)
    print(f"Выбранные дубли: тембр {chosen[0]:.2f}, OVRL {chosen[1]:.2f}")


if __name__ == "__main__":
    main()
