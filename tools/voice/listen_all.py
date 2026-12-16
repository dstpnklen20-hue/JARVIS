"""Страница со ВСЕМИ фразами Джарвиса: out/listen_all.html.

Записанные голосом (звуковой пакет sounds/jarvis, запасные из extra, звуки личных
команд commands/my) — со звуком; фразы синтеза (варианты из
crates/jarvis-app/src/phrasing.rs) — текстом. Для каждой: «ок», «переделать»
(с пометкой, что не так) или «убрать». Выбор хранится в браузере и собирается в
текст внизу страницы.

Звук копируется в out/listen_all/ (пакет не трогается), чтобы страница
открывалась с локального сервера папки out/.

Запуск: tools\\voice\\.venv\\Scripts\\python.exe tools\\voice\\listen_all.py
Открыть: http://127.0.0.1:8765/listen_all.html (сервер «voice-listen» из .claude/launch.json)
"""

from __future__ import annotations

import html
import re
import shutil
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
OUT = HERE / "out"
PAGE = OUT / "listen_all.html"
AUDIO = OUT / "listen_all"
PACK = ROOT / "sounds" / "jarvis"
COMMANDS = ROOT / "commands" / "my"
PHRASING = ROOT / "crates" / "jarvis-app" / "src" / "phrasing.rs"

sys.path.insert(0, str(HERE))
from phrases import PHRASES  # noqa: E402

TITLES = {
    "wake": "На «Джарвис»",
    "ok": "Готово (после команды)",
    "not_understood": "Не понял",
    "not_heard": "Не расслышал",
    "failed": "Не удалось",
    "ask": "Вопрос-разрешение",
    "denied": "Отмена",
    "out_of_range": "Вне диапазона",
    "thinking": "Думаю",
    "offline": "Нет связи",
    "all_ok": "Самопроверка: всё в норме",
    "morning": "Приветствие: утро",
    "day": "Приветствие: день",
    "evening": "Приветствие: вечер",
    "night": "Приветствие: ночь",
}
# Фраза в пакете ↔ id в phrases.py, где имя файла этого не говорит.
GROUP_OF = {"not_understood_1": "not_heard", "status_1": "all_ok"}
EXTRA_TEXT = {"thinking_rare_2": "Дайте подумать.", "ok_0": "Запрос выполнен, сэр. (эталон из фильма)", "ask_generic_sir": "Разрешите, сэр?"}
SYNTH_TITLES = {
    "TIMER_SET": "Таймер поставлен",
    "TIMER_FIRED": "Таймер сработал",
    "TIMERS_NONE": "Таймеров нет",
    "TIMER_LEFT": "Сколько осталось (один таймер)",
    "TIMERS_LEFT": "Сколько осталось (несколько)",
    "TIMER_CANCELLED": "Таймер отменён",
    "TIMERS_CANCELLED": "Таймеры отменены",
    "LISTENING": "Слушаю (режим диалога)",
    "NOTE_SAVED": "Заметка записана",
    "CLAUDE_HANDOFF": "Передаю Клоду",
    "CLAUDE_STARTED": "Клод взялся за задачу",
    "CLAUDE_COMPOSING": "Составляю задачу для Клода",
    "BACK_ONLINE": "Снова на связи",
}
GREETING_ID = {"morning": "greeting_1", "day": "greeting_2", "evening": "greeting_3", "night": "greeting_4"}


def old_pack_texts() -> dict[str, str]:
    """Имя файла прежних раундов → текст: тот же порядок, что у make_pack.py
    (по id фраз, отобранных «эталоном», нумерация подряд внутри ответа)."""
    import make_pack  # там же — чтение оценок

    texts: dict[str, str] = {}
    counts: dict[str, int] = {}
    choices = make_pack.rated()
    choices["wake_1"] = [("yes", "")]
    choices.setdefault("ok_0", []).append(("etalon", ""))
    for pid in sorted(choices):
        group = GROUP_OF.get(pid, pid.rsplit("_", 1)[0])
        text = EXTRA_TEXT.get(pid) or PHRASES.get(pid, pid)
        for n, _ in enumerate(choices[pid], 1):
            if group in make_pack.REPLIES and group != "ask":
                counts[group] = counts.get(group, 0) + 1
                texts[f"{group}_{counts[group]}.wav"] = text
            else:
                texts[f"{pid}_{n}.wav"] = text
    texts["ask_1.wav"] = "Разрешите? (общий вопрос, подробности в окне)"
    return texts


def text_of(name: str, old: dict[str, str]) -> str:
    m = re.fullmatch(r"(\w+?)_(r4|rare)_(\d+)\.wav", name)
    if m:
        group, kind, n = m.groups()
        pid = f"r4_{group}_{n}" if kind == "r4" else f"r4_{group}_rare_{n}"
        return PHRASES.get(pid) or EXTRA_TEXT.get(name.removesuffix(".wav"), name)
    m = re.fullmatch(r"(\w+)_(\d+)\.wav", name)
    if name in old:
        return old[name]
    if name.removesuffix(".wav") in PHRASES:
        return PHRASES[name.removesuffix(".wav")]
    if m and m.group(1) in PHRASES:
        return PHRASES[m.group(1)]
    return EXTRA_TEXT.get(name.removesuffix(".wav"), name)


def row(rid: str, text: str, audio: str | None, tag: str = "") -> str:
    player = f'<audio controls preload="none" src="{audio}"></audio>' if audio else ""
    name = html.escape(rid)
    return (
        f'<div class="row" data-id="{name}"><div class="text">{html.escape(text)}{tag}'
        f' <span class="file">{name}</span></div>{player}'
        f'<div class="pick"><label><input type="radio" name="{name}" value="ok" checked> ок</label>'
        f' <label><input type="radio" name="{name}" value="redo"> переделать</label>'
        f' <label><input type="radio" name="{name}" value="drop"> убрать</label>'
        f' <input class="note" type="text" placeholder="что не так (ударение, интонация, текст…)"></div></div>'
    )


def recorded() -> str:
    old = old_pack_texts()
    pack = tomllib.loads((PACK / "pack.toml").read_text(encoding="utf-8"))
    if AUDIO.exists():
        shutil.rmtree(AUDIO)
    AUDIO.mkdir(parents=True)
    sections: list[str] = []

    def copy(src: Path, rid: str) -> str:
        shutil.copyfile(src, AUDIO / f"{rid}.wav")
        return f"listen_all/{rid}.wav"

    rare = pack.get("rare", {})
    for group in [g for g in TITLES if g in pack.get("replies", {})]:
        items = [row(f"pack/{f}", text_of(f, old), copy(PACK / f, f"pack_{f[:-4]}")) for f in pack["replies"][group]]
        items += [
            row(f"pack/{f}", text_of(f, old), copy(PACK / f, f"pack_{f[:-4]}"), ' <span class="rare">редкая</span>')
            for f in rare.get(group, [])
        ]
        sections.append(f"<h3>{TITLES[group]}</h3>{''.join(items)}")
    for part, files in pack.get("greetings", {}).items():
        text = PHRASES.get(GREETING_ID.get(part, ""), "")
        items = [row(f"pack/{f}", text or f, copy(PACK / f, f"pack_{f[:-4]}")) for f in files]
        sections.append(f"<h3>{TITLES.get(part, part)}</h3>{''.join(items)}")
    extra = sorted((PACK / "extra").glob("*.wav"))
    if extra:
        items = [row(f"extra/{p.name}", text_of(p.name, old), copy(p, f"extra_{p.stem}")) for p in extra]
        sections.append(f"<h3>Запасные (сейчас не звучат)</h3>{''.join(items)}")
    mine = sorted(COMMANDS.glob("*.wav")) if COMMANDS.is_dir() else []
    if mine:
        items = [
            row(f"commands/my/{p.name}", PHRASES.get(p.stem, p.stem), copy(p, f"my_{p.stem}"))
            for p in mine
        ]
        sections.append(f"<h3>Ваши команды (commands/my)</h3>{''.join(items)}")
    return "".join(sections)


def synthesized() -> str:
    """Варианты фраз синтеза из phrasing.rs (константы Variants)."""
    src = PHRASING.read_text(encoding="utf-8")
    sections: list[str] = []
    for m in re.finditer(r"pub const (\w+): Variants = Variants \{(.*?)\n\};", src, re.S):
        name, body = m.groups()
        common = re.search(r"common: &\[(.*?)\]", body, re.S)
        rare = re.search(r"rare: &\[(.*?)\]", body, re.S)
        strings = lambda block: re.findall(r'"((?:[^"\\]|\\.)*)"', block.group(1)) if block else []  # noqa: E731
        items = [row(f"synth/{name}/{i}", s, None) for i, s in enumerate(strings(common), 1)]
        items += [
            row(f"synth/{name}/rare{i}", s, None, ' <span class="rare">редкая</span>')
            for i, s in enumerate(strings(rare), 1)
        ]
        sections.append(f"<h3>{SYNTH_TITLES.get(name, name)}</h3>{''.join(items)}")
    return "".join(sections)


def main() -> None:
    body = f"<h2>Записанные голосом</h2>{recorded()}<h2>Фразы синтеза (говорит синтезатор, «{{}}» — подставляется)</h2>{synthesized()}"
    page = f"""<!DOCTYPE html>
<html lang="ru"><head><meta charset="utf-8"><title>Джарвис — все фразы</title>
<style>
body {{ font: 15px/1.45 system-ui, sans-serif; max-width: 920px; margin: 24px auto; padding: 0 16px; color: #222; }}
h1 {{ font-size: 22px; }} h2 {{ font-size: 19px; margin-top: 34px; }}
h3 {{ font-size: 16px; margin-top: 24px; border-bottom: 1px solid #ddd; padding-bottom: 4px; }}
.row {{ padding: 8px 6px; border-bottom: 1px solid #eee; }} .row:nth-child(even) {{ background: #f7f7f7; }}
.text {{ font-weight: 500; margin-bottom: 4px; }} .file {{ font-size: 11px; color: #999; font-weight: 400; }}
.pick {{ margin-top: 4px; display: flex; flex-wrap: wrap; gap: 4px 14px; align-items: center; }}
.note {{ flex: 1; min-width: 220px; font: inherit; font-size: 13px; padding: 2px 6px; display: none; }}
.row.redo .note, .row.drop .note {{ display: block; }}
.rare {{ font-size: 12px; color: #8a5a00; background: #fff3d6; border-radius: 4px; padding: 1px 6px; }}
audio {{ height: 32px; width: 100%; max-width: 360px; }}
textarea {{ width: 100%; height: 160px; font: 13px monospace; }}
.row.redo {{ background: #fff6e0 !important; }}
.row.drop .text {{ text-decoration: line-through; color: #999; }}
</style></head><body>
<h1>Все фразы Джарвиса</h1>
<p>Отметьте «переделать» (и коротко — что не так) или «убрать». Остальное — «ок». Выбор сохраняется
в браузере; когда закончите, напишите в чат «готово» или скопируйте текст внизу.</p>
{body}
<h2>Итог</h2>
<textarea id="out" readonly></textarea>
<script>
const KEY = "jarvis-all";
const saved = JSON.parse(localStorage.getItem(KEY) || "{{}}");
document.querySelectorAll(".row[data-id]").forEach(r => {{
  const s = saved[r.dataset.id];
  if (!s) return;
  const input = r.querySelector(`input[value="${{s.v}}"]`);
  if (input) input.checked = true;
  r.querySelector(".note").value = s.note || "";
}});
function update() {{
  const state = {{}}, redo = [], drop = [];
  document.querySelectorAll(".row[data-id]").forEach(r => {{
    const v = r.querySelector("input:checked").value, note = r.querySelector(".note").value.trim();
    state[r.dataset.id] = {{ v, note }};
    r.classList.toggle("redo", v === "redo");
    r.classList.toggle("drop", v === "drop");
    const line = r.dataset.id + " | " + r.querySelector(".text").firstChild.textContent + (note ? " — " + note : "");
    if (v === "redo") redo.push(line);
    if (v === "drop") drop.push(line);
  }});
  localStorage.setItem(KEY, JSON.stringify(state));
  const parts = [];
  if (redo.length) parts.push("Переделать:\\n" + redo.join("\\n"));
  if (drop.length) parts.push("Убрать:\\n" + drop.join("\\n"));
  document.getElementById("out").value = parts.length ? parts.join("\\n\\n") : "Всё ок.";
  window.jarvisChoice = state;
}}
document.addEventListener("change", update);
document.addEventListener("input", update);
update();
</script></body></html>"""
    PAGE.write_text(page, encoding="utf-8")
    print(PAGE, sum(1 for _ in AUDIO.iterdir()), "звуков")


if __name__ == "__main__":
    main()
