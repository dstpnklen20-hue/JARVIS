"""Как espeak (голос Джарвиса) записывает русские гласные в зависимости от ударения.

По словам, где ударение espeak совпало со словарём RUAccent, собирает таблицу
(буква, положение относительно ударения, что перед ней) → звук и проверяет, насколько
точно таблица воспроизводит записи espeak. Это основа перестановки ударения."""
import collections, gzip, json, random, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent))
from espeak import Espeak

ROOT = Path(__file__).resolve().parents[2]
VOWEL_LETTERS = "аеёиоуыэюя"
IPA_VOWELS = set("aɑʌəoɵuʉiɪyɨeɛæʊɐɔɒøɜ")
HARD = set("жшц")
SOFT = set("чщй")

def ipa_nuclei(ipa):
    """Индексы гласных звуков; ударный — после ˈ."""
    idx, stressed, pending = [], [], False
    for i, ch in enumerate(ipa):
        if ch == "ˈ":
            pending = True
        elif ch in IPA_VOWELS:
            idx.append(i)
            if pending:
                stressed.append(len(idx) - 1)
                pending = False
    return idx, stressed

def letter_vowels(word):
    """(буква, что перед ней, последняя ли) для каждой гласной буквы."""
    out = []
    for i, ch in enumerate(word):
        if ch not in VOWEL_LETTERS:
            continue
        prev = word[i - 1] if i else ""
        if not prev:
            ctx = "start"
        elif prev in VOWEL_LETTERS:
            ctx = "vowel"
        elif prev in "ъь":
            ctx = "sign"
        elif prev in HARD:
            ctx = "hard"
        elif prev in SOFT:
            ctx = "soft"
        elif prev == "-":
            ctx = "start"
        else:
            ctx = "cons"
        rest = word[i + 1:]
        if not rest:
            final = "end"
        elif not any(c in VOWEL_LETTERS for c in rest):
            final = "last"
        else:
            final = ""
        out.append((ch, ctx, final))
    return out

def position(i, stress, final):
    if i == stress:
        return "S"
    if i == stress - 1:
        return "P1"
    if i < stress:
        return "P"
    return {"end": "F", "last": "L"}.get(final, "T")

def stress_of(form):
    n = 0
    for ch in form:
        if ch == "+":
            return n
        if ch in VOWEL_LETTERS:
            n += 1
    return None

def collect(size, seed=1):
    acc = json.load(gzip.open(ROOT / "tools/voice/.venv-f5/Lib/site-packages/ruaccent/dictionary/accents.json.gz", "rt", encoding="utf-8"))
    random.seed(seed)
    e = Espeak()
    rows = []
    for w in random.sample(list(acc), size):
        if "ё" in w or "-" in w:
            continue
        target = stress_of(acc[w])
        vow = letter_vowels(w)
        if target is None or len(vow) < 2:
            continue
        ipa = e.word(w)
        if " " in ipa:
            continue
        nuc, st = ipa_nuclei(ipa)
        if len(nuc) != len(vow) or st != [target]:
            continue
        rows.append((w, ipa, target, vow, nuc))
    return rows

def features(vow, stress):
    return [(ch, position(i, stress, final), ctx) for i, (ch, ctx, final) in enumerate(vow)]

if __name__ == "__main__":
    out = Path(sys.argv[1]); size = int(sys.argv[2])
    rows = collect(size)
    random.seed(3); random.shuffle(rows)
    half = len(rows) * 4 // 5
    train, test = rows[:half], rows[half:]
    table = collections.defaultdict(collections.Counter)
    back = collections.defaultdict(collections.Counter)
    jpos = collections.Counter()
    for w, ipa, s, vow, nuc in train:
        for f, n in zip(features(vow, s), nuc):
            table[f][ipa[n]] += 1
            back[(f[0], f[1])][ipa[n]] += 1
        k = nuc[s]
        jpos["перед j" if ipa[k - 2:k] == "jˈ"[:0] + "ˈ" and False else ("ˈj" if ipa[k-2:k] == "ˈj" else ("ˈ+гласная" if ipa[k-1] == "ˈ" else "иначе"))] += 1
    def predict(f):
        c = table.get(f) or back.get((f[0], f[1]))
        return c.most_common(1)[0][0] if c else None
    ok_words = ok_n = total_n = 0
    errors = collections.Counter()
    for w, ipa, s, vow, nuc in test:
        good = True
        for f, n in zip(features(vow, s), nuc):
            total_n += 1
            p = predict(f)
            if p == ipa[n]:
                ok_n += 1
            else:
                good = False
                errors[(f, ipa[n], p)] += 1
        ok_words += good
    lines = [f"слов: обучение {len(train)}, проверка {len(test)}",
             f"гласные воспроизведены: {ok_n}/{total_n} = {ok_n/total_n:.4f}",
             f"слова целиком: {ok_words}/{len(test)} = {ok_words/len(test):.4f}",
             f"где стоит ˈ: {dict(jpos)}", "", "таблица (буква, положение, перед ней) → звуки:"]
    for f in sorted(table, key=lambda f: (f[0], f[1], f[2])):
        c = table[f]; tot = sum(c.values())
        lines.append(f"{f}\t{tot}\t" + " ".join(f"{k}:{v/tot:.2f}" for k, v in c.most_common(4)))
    lines += ["", "частые ошибки (признаки, правда, предсказано):"] + [f"{k}\t{v}" for k, v in errors.most_common(40)]
    out.write_text("\n".join(lines) + "\n", encoding="utf-8")


# ---------- перестановка ударения (образец для Rust) ----------

def build_table(rows):
    table = collections.defaultdict(collections.Counter)
    back = collections.defaultdict(collections.Counter)
    for w, ipa, s, vow, nuc in rows:
        for f, n in zip(features(vow, s), nuc):
            table[f][ipa[n]] += 1
            back[(f[0], f[1])][ipa[n]] += 1
    full = {f: c.most_common(1)[0][0] for f, c in table.items()}
    short = {f: c.most_common(1)[0][0] for f, c in back.items()}
    return full, short

def restress(word, ipa, target, full, short):
    """Звуки слова `ipa` (одно ударение) → те же звуки с ударением на гласной `target`.
    Гласные, чьё положение относительно ударения не изменилось, остаются как у espeak."""
    vow = letter_vowels(word)
    nuc, st = ipa_nuclei(ipa)
    if len(nuc) != len(vow) or len(st) != 1 or not 0 <= target < len(vow):
        return None
    old = st[0]
    if old == target:
        return ipa
    chars = list(ipa)
    old_f, new_f = features(vow, old), features(vow, target)
    for i, n in enumerate(nuc):
        if old_f[i][1] != new_f[i][1]:
            sym = full.get(new_f[i]) or short.get(new_f[i][:2])
            if sym:
                chars[n] = sym
    # убрать старый ˈ, поставить новый: перед гласной, у йотированной — перед j
    k = nuc[target]
    insert = k - 1 if k > 0 and chars[k - 1] == "j" and vow[target][0] in "еёюя" and vow[target][1] in ("start", "vowel", "sign") else k
    out = []
    for i, ch in enumerate(chars):
        if i == insert:
            out.append("ˈ")
        if ch != "ˈ":
            out.append(ch)
    return "".join(out)
