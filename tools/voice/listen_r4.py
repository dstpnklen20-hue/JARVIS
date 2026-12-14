"""Страница прослушивания раунда 4 (разнообразие ответов): out/listen_r4.html.

По одной фразе — лучший дубль (pick_tts.py f5v2 r4_). Для каждой: «в пакет»
или «убрать». Выбор хранится в браузере и собирается в текст внизу страницы.
Открывается как локальный файл, никуда не отправляется.

Запуск: tools\\voice\\.venv\\Scripts\\python.exe tools\\voice\\listen_r4.py
Открыть: локальный сервер папки out/ (например, `python -m http.server 8765 --bind 127.0.0.1
--directory tools\\voice\\out`), адрес http://127.0.0.1:8765/listen_r4.html
"""

from __future__ import annotations

import csv
import html
from pathlib import Path

OUT = Path(__file__).resolve().parent / "out"
REPORT = OUT / "f5v2_report_r4.csv"
PAGE = OUT / "listen_r4.html"

TITLES = {
    "wake": "На «Джарвис»",
    "ok": "Готово (после команды)",
    "not_understood": "Не понял",
    "not_heard": "Не расслышал",
    "failed": "Не удалось",
    "denied": "Отмена",
    "thinking": "Думаю",
}


def group_of(pid: str) -> tuple[str, bool]:
    """r4_ok_rare_2 → ("ok", True)."""
    body = pid.removeprefix("r4_").rsplit("_", 1)[0]
    rare = body.endswith("_rare")
    return body.removesuffix("_rare"), rare


def main() -> None:
    with open(REPORT, encoding="utf-8-sig") as f:
        rows = list(csv.DictReader(f, delimiter=";"))
    sections: dict[str, list[str]] = {}
    for r in rows:
        group, rare = group_of(r["id"])
        words = float(r["words"])
        warn = "" if words >= 0.99 else f' <span class="warn">распознано: «{html.escape(r["heard"])}»</span>'
        sections.setdefault(group, []).append(
            f'<div class="row" data-id="{r["id"]}"><div class="text">{html.escape(r["text"])}'
            f'{" <span class=rare>редкая</span>" if rare else ""}{warn}</div>'
            f'<audio controls preload="auto" src="f5v2_best/{r["id"]}.wav"></audio>'
            f'<div class="pick"><label><input type="radio" name="{r["id"]}" value="keep" checked> в пакет</label>'
            f' <label><input type="radio" name="{r["id"]}" value="drop"> убрать</label></div></div>'
        )
    body = "".join(
        f"<h2>{TITLES.get(g, g)}</h2>{''.join(items)}"
        for g, items in sorted(sections.items(), key=lambda kv: list(TITLES).index(kv[0]) if kv[0] in TITLES else 99)
    )
    page = f"""<!DOCTYPE html>
<html lang="ru"><head><meta charset="utf-8"><title>Джарвис — новые фразы</title>
<style>
body {{ font: 15px/1.45 system-ui, sans-serif; max-width: 880px; margin: 24px auto; padding: 0 16px; color: #222; }}
h1 {{ font-size: 22px; }} h2 {{ font-size: 17px; margin-top: 28px; border-bottom: 1px solid #ddd; padding-bottom: 4px; }}
.row {{ padding: 8px 6px; border-bottom: 1px solid #eee; }} .row:nth-child(odd) {{ background: #f7f7f7; }}
.text {{ font-weight: 500; margin-bottom: 4px; }} .pick {{ margin-top: 4px; }} .pick label {{ margin-right: 14px; }}
.rare {{ font-size: 12px; color: #8a5a00; background: #fff3d6; border-radius: 4px; padding: 1px 6px; }}
.warn {{ display: block; font-size: 12px; color: #a33; }}
audio {{ height: 32px; width: 100%; max-width: 360px; }}
textarea {{ width: 100%; height: 120px; font: 13px monospace; }}
.row.drop .text {{ text-decoration: line-through; color: #999; }}
</style></head><body>
<h1>Новые фразы Джарвиса</h1>
<p>Для каждой фразы — лучший из дублей (отобран автоматически). Плохо звучит, не та интонация или
ударение — отметьте «убрать». Выбор сохраняется в браузере; когда закончите, напишите в чат «готово»
(или скопируйте текст внизу).</p>
{body}
<h2>Итог</h2>
<textarea id="out" readonly></textarea>
<script>
const KEY = "jarvis-r4";
const saved = JSON.parse(localStorage.getItem(KEY) || "{{}}");
for (const [id, v] of Object.entries(saved)) {{
  const input = document.querySelector(`input[name="${{id}}"][value="${{v}}"]`);
  if (input) input.checked = true;
}}
function update() {{
  const state = {{}}, drop = [];
  document.querySelectorAll(".row[data-id]").forEach(tr => {{
    const v = tr.querySelector("input:checked").value;
    state[tr.dataset.id] = v;
    tr.classList.toggle("drop", v === "drop");
    if (v === "drop") drop.push(tr.dataset.id + " | " + tr.querySelector(".text").firstChild.textContent);
  }});
  localStorage.setItem(KEY, JSON.stringify(state));
  document.getElementById("out").value = drop.length ? "Убрать:\\n" + drop.join("\\n") : "Все фразы — в пакет.";
  window.jarvisChoice = state;
}}
document.addEventListener("change", update);
update();
</script></body></html>"""
    PAGE.write_text(page, encoding="utf-8")
    print(PAGE)


if __name__ == "__main__":
    main()
