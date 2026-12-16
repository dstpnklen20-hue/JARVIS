"""Страница раунда 5 (переделка по отметкам listen_all): out/listen_r5.html.

Для каждой отмеченной фразы — как звучит сейчас («было») и варианты: три лучших
дубля новой озвучки (pick_tts.py f5v2 r5_ 3) или та же запись после правки
(ускорение, пауза — out/r5_fix/). Выбор: один из вариантов или «оставить как
было». Выбор хранится в браузере и собирается в текст внизу.

Запуск: tools\\voice\\.venv\\Scripts\\python.exe tools\\voice\\listen_r5.py
Открыть: http://127.0.0.1:8765/listen_r5.html (сервер «voice-listen»)
"""

from __future__ import annotations

import html
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
OUT = HERE / "out"
PACK = ROOT / "sounds" / "jarvis"
BEST = OUT / "f5v2_best"
FIX = OUT / "r5_fix"
AUDIO = OUT / "listen_r5"
PAGE = OUT / "listen_r5.html"
sys.path.insert(0, str(HERE))
# Конец громче порога — слово срезано: такой вариант не показывать.
from pick_tts import END_DB, end_db  # noqa: E402
from verify import load  # noqa: E402

# (файл пакета или None — новая фраза, текст, ваша пометка, [новая озвучка id], [правка])
ITEMS = [
    ("wake_r4_3.wav", "Я здесь.", "в конце обрывается", ["r5_t_wake_here", "r5_s_wake_here"], []),
    ("wake_r4_7.wav", "Чем могу помочь?", "ускорить на 10%", [], ["wake_r4_7.wav"]),
    ("wake_rare_1.wav", "Вы звали, сэр?", "голос чище", ["r5_n_wake_called"], []),
    ("wake_rare_3.wav", "Да, сэр. Чем займёмся?", "«чём» вместо «чем»", ["r5_n_wake_what"], []),
    ("ok_r4_1.wav", "Готово.", "в конце обрывается", ["r5_t_ok_ready", "r5_s_ok_ready"], []),
    ("ok_r4_2.wav", "Сделано.", "в конце обрывается", ["r5_t_ok_done", "r5_s_ok_done"], []),
    ("ok_r4_7.wav", "Всё сделано.", "«все» вместо «всё»", ["r5_n_ok_all"], []),
    ("not_understood_r4_1.wav", "Не понял.", "голос чище", ["r5_n_nu"], []),
    ("not_heard_3.wav", "Простите, сэр, я не расслышал.", "ускорить на 10%", [], ["not_heard_3.wav"]),
    ("failed_r4_1.wav", "Не вышло.", "в конце обрывается", ["r5_s_failed"], []),
    ("ask_1.wav", "Разрешите?", "ускорить на 5%", [], ["ask_1.wav"]),
    ("denied_3.wav", "Отменяю, сэр.", "голос чище, в конце обрывается", ["r5_s_denied_sir"], []),
    ("denied_r4_1.wav", "Хорошо, не буду.", "пауза после запятой", ["r5_n_denied_ok"], ["denied_r4_1.wav"]),
    ("denied_r4_2.wav", "Отменяю.", "в конце обрывается", ["r5_t_denied", "r5_s_denied"], []),
    ("denied_r4_3.wav", "Как скажете.", "в конце обрывается", ["r5_s_denied_as"], []),
    ("thinking_r4_1.wav", "Секунду.", "в конце обрывается", ["r5_t_thinking", "r5_s_thinking"], []),
    ("thinking_rare_1.wav", "Дайте подумать, сэр.", "спокойнее на «сэр»", ["r5_n_think_sir"], []),
    (None, "Дайте подумать.", "новая: версия без «сэр» (редкая «Думаю»)", ["r5_n_think"], []),
    ("extra/ask_1_1.wav", "Сэр, разрешите выполнить?", "голос чище (запасная)", ["r5_n_ask_exec"], []),
    ("extra/ask_3_1.wav", "Сэр, вы уверены?", "голос чище (запасная)", ["r5_n_ask_sure"], []),
]


def main() -> None:
    if AUDIO.exists():
        shutil.rmtree(AUDIO)
    AUDIO.mkdir(parents=True)
    rows = []
    for n, (file, text, note, ids, fixes) in enumerate(ITEMS, 1):
        rid = file or f"new_{n}"
        options = []
        if file:
            dst = AUDIO / f"{n}_was.wav"
            shutil.copyfile(PACK / file, dst)
            options.append(("keep", "оставить как было", dst.name))
        for fix in fixes:
            dst = AUDIO / f"{n}_fix.wav"
            shutil.copyfile(FIX / fix, dst)
            options.append((f"fix:{fix}", "после правки", dst.name))
        names = [f"{pid}{s}.wav" for pid in ids for s in ("", "~2", "~3") if (BEST / f"{pid}{s}.wav").exists()]
        whole = [nm for nm in names if end_db(load(BEST / nm)) < END_DB]
        # Все с громким концом — показать все с пометкой: решает слух.
        doubt = "" if whole or not names else " (конец, возможно, срезан)"
        for k, name in enumerate(whole or names, 1):
            dst = AUDIO / f"{n}_{name.replace('~', '_')}"
            shutil.copyfile(BEST / name, dst)
            options.append((f"new:{name}", f"новый вариант {k}{doubt}", dst.name))
        if not file:
            options.append(("skip", "не добавлять", None))
        picks = "".join(
            f'<div class="opt"><label><input type="radio" name="{html.escape(rid)}" value="{html.escape(v)}"'
            f'{" checked" if i == 0 else ""}> {label}</label>'
            + (f'<audio controls preload="none" src="listen_r5/{src}"></audio>' if src else "")
            + "</div>"
            for i, (v, label, src) in enumerate(options)
        )
        rows.append(
            f'<div class="row" data-id="{html.escape(rid)}"><div class="text">{html.escape(text)}'
            f' <span class="note">— {html.escape(note)}</span> <span class="file">{html.escape(rid)}</span></div>{picks}</div>'
        )
    page = f"""<!DOCTYPE html>
<html lang="ru"><head><meta charset="utf-8"><title>Джарвис — переделка фраз</title>
<style>
body {{ font: 15px/1.45 system-ui, sans-serif; max-width: 920px; margin: 24px auto; padding: 0 16px; color: #222; }}
h1 {{ font-size: 22px; }} .row {{ padding: 10px 6px; border-bottom: 1px solid #ddd; }}
.row:nth-child(even) {{ background: #f7f7f7; }} .text {{ font-weight: 600; margin-bottom: 6px; }}
.note {{ font-weight: 400; color: #8a5a00; }} .file {{ font-size: 11px; color: #999; font-weight: 400; }}
.opt {{ display: flex; align-items: center; gap: 10px; margin: 2px 0; }} .opt label {{ min-width: 250px; }}
audio {{ height: 30px; width: 320px; }} textarea {{ width: 100%; height: 160px; font: 13px monospace; }}
</style></head><body>
<h1>Переделка фраз (раунд 5)</h1>
<p>У каждой фразы: «было» — как звучит сейчас, ниже — варианты (новая озвучка: три лучших дубля;
или та же запись после правки). Выберите лучший или оставьте как было. Выбор сохраняется в браузере;
когда закончите, напишите «готово».</p>
{"".join(rows)}
<h2>Итог</h2><textarea id="out" readonly></textarea>
<script>
const KEY = "jarvis-r5";
const saved = JSON.parse(localStorage.getItem(KEY) || "{{}}");
for (const [id, v] of Object.entries(saved)) {{
  const el = [...document.querySelectorAll(`input[name="${{CSS.escape(id)}}"]`)].find(i => i.value === v);
  if (el) el.checked = true;
}}
function update() {{
  const state = {{}}, lines = [];
  document.querySelectorAll(".row").forEach(r => {{
    const v = r.querySelector("input:checked").value;
    state[r.dataset.id] = v;
    if (v !== "keep" && v !== "skip") lines.push(r.dataset.id + " → " + v);
  }});
  localStorage.setItem(KEY, JSON.stringify(state));
  document.getElementById("out").value = lines.length ? "Заменить:\\n" + lines.join("\\n") : "Всё оставить как было.";
  window.jarvisChoice = state;
}}
document.addEventListener("change", update);
update();
</script></body></html>"""
    PAGE.write_text(page, encoding="utf-8")
    print(PAGE)


if __name__ == "__main__":
    main()
