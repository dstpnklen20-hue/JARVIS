"""Таблица гласных для Rust (crates/jarvis-audio/src/stress/vowels.tsv) и проверочные
примеры перестановки ударения (crates/jarvis-audio/src/stress/restress_cases.tsv)."""
import random, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
from learn import collect, build_table, restress, ipa_nuclei, letter_vowels

ROOT = Path(__file__).resolve().parents[2]

def main():
    rows = collect(int(sys.argv[1]) if len(sys.argv) > 1 else 300000, seed=1)
    random.seed(5); random.shuffle(rows)
    cut = len(rows) * 9 // 10
    full, short = build_table(rows[:cut])
    vt = ROOT / "crates/jarvis-audio/src/stress/vowels.tsv"
    vt.parent.mkdir(parents=True, exist_ok=True)
    lines = ["# буква\tположение\tперед ней\tзвук — сгенерировано tools/stress/export.py, не править руками",
             "# положение: S ударная, P1 перед ударной, P раньше, T после, L последняя (за ней согласные), F последняя буква слова"]
    lines += [f"{f[0]}\t{f[1]}\t{f[2]}\t{s}" for f, s in sorted(full.items())]
    lines += [f"{f[0]}\t{f[1]}\t*\t{s}" for f, s in sorted(short.items())]
    vt.write_text("\n".join(lines) + "\n", encoding="utf-8")
    # проверка: восстановление ударения в отложенных словах (звуки espeak = правда)
    test = rows[cut:]
    same = total = 0
    examples = []
    random.seed(7)
    for w, ipa, s, vow, nuc in test:
        others = [i for i in range(len(vow)) if i != s]
        wrong = restress(w, ipa, random.choice(others), full, short)
        back = restress(w, wrong, s, full, short) if wrong else None
        total += 1
        same += back == ipa
        if len(examples) < 400 and back:
            examples.append((w, wrong, s, back))
    fx = ROOT / "crates/jarvis-audio/src/stress/restress_cases.tsv"
    # примеры: слово, звуки с неверным ударением, номер верного, что дал образец на Python
    # (в ~99 % случаев это ровно звуки espeak) — Rust должен давать то же самое
    fx.write_text("".join(f"{w}\t{wrong}\t{s}\t{back}\n" for w, wrong, s, back in examples), encoding="utf-8")
    print(f"таблица: {len(full)} + {len(short)}; туда-обратно совпало {same}/{total} = {same/total:.4f}")

if __name__ == "__main__":
    main()
