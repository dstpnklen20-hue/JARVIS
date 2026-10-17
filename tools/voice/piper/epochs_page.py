"""Сравнение эпох дообучения на слух — с вашими настройками синтеза.

Те же фразы, что в listen_piper.py, каждой версией голоса с шумом 0.2 и
ритмом 0.2 (как в Джарвисе), сверху — образцы Джарвиса из фильма. Рядом —
сходство тембра с настоящим Джарвисом (CAM++, среднее по out/clean) и
DNSMOS SIG (чистота голоса; хрип он почти не ловит — решает слух).

Голоса — models/vits-piper-ru_RU-<имя> (ставит listen_piper.install).
Страница: out/piper_epochs.html.
Запуск: tools\\voice\\.venv\\Scripts\\python.exe tools\\voice\\piper\\epochs_page.py mix-e600 mix-e700 ...
"""

from __future__ import annotations

import html
import shutil
import sys
from pathlib import Path

import numpy as np
import soundfile as sf
import torch
import torchaudio.functional as AF

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))

from listen_piper import MODELS, SENTENCES  # noqa: E402
from noise_test import synth  # noqa: E402
from quality import Quality  # noqa: E402
from verify import OUT, RATE  # noqa: E402

DEST = OUT / "piper_epochs"
NOISE, NOISE_W = 0.2, 0.2


def load16(path: Path) -> np.ndarray:
    audio, rate = sf.read(path, dtype="float32")
    return AF.resample(torch.from_numpy(audio), rate, RATE).numpy()


def main() -> None:
    names = sys.argv[1:]
    if not names:
        sys.exit("укажите имена голосов, например: mix-e600 mix-e700")
    DEST.mkdir(parents=True, exist_ok=True)
    q = Quality()
    refs = sorted((OUT / "clean").glob("*.wav"))
    target = np.mean([q.embed(load16(p)) for p in refs], axis=0)
    target /= np.linalg.norm(target)

    rows: dict[int, list[str]] = {i: [] for i in range(len(SENTENCES))}
    summary = []
    for name in names:
        tts = synth(MODELS / f"vits-piper-ru_RU-{name}", NOISE, NOISE_W)
        files = []
        for i, text in enumerate(SENTENCES):
            audio = tts.generate(text, sid=0, speed=1.0)
            file = f"{i}__{name}.wav"
            sf.write(DEST / file, np.array(audio.samples, dtype=np.float32), audio.sample_rate)
            files.append(DEST / file)
            rows[i].append(
                f'<div class="row"><span class="name">{html.escape(name)}</span>'
                f'<audio controls preload="none" src="piper_epochs/{file}"></audio></div>'
            )
        timbre = np.mean([float(q.embed(load16(p)) @ target) for p in files])
        sig = np.mean([q.mos(load16(p))[0] for p in files])
        summary.append((name, timbre, sig))
        print(f"{name:<12} тембр {timbre:.3f}  SIG {sig:.2f}", flush=True)

    ref_rows = []
    for k, ref in enumerate(refs[:3]):
        shutil.copy(ref, DEST / f"ref_{k}.wav")
        ref_rows.append(
            f'<div class="row"><span class="name">Джарвис</span>'
            f'<audio controls preload="none" src="piper_epochs/ref_{k}.wav"></audio></div>'
        )
    table = "".join(
        f"<tr><td>{html.escape(n)}</td><td>{t:.3f}</td><td>{s:.2f}</td></tr>" for n, t, s in summary
    )
    blocks = [
        f"<section><h2>Образец: Джарвис из фильма</h2>{''.join(ref_rows)}</section>",
        "<section><h2>Сводка</h2><table><tr><th>версия</th><th>сходство с Джарвисом</th>"
        f"<th>чистота (SIG)</th></tr>{table}</table></section>",
    ]
    blocks += [
        f"<section><h2>{html.escape(SENTENCES[i])}</h2>{''.join(cells)}</section>" for i, cells in rows.items()
    ]
    page = f"""<!doctype html><meta charset="utf-8"><title>Эпохи голоса Джарвиса</title>
<style>
body{{background:#05090e;color:#d6e4ee;font:15px/1.45 "Segoe UI",sans-serif;max-width:760px;margin:24px auto;padding:0 16px}}
h1{{font:600 20px Bahnschrift,sans-serif;letter-spacing:.06em;color:#7fc4ff}} p{{color:#6c7f90}}
h2{{font-size:15px;font-weight:600;margin:0 0 10px}}
section{{background:#0b131b;border:1px solid #182532;border-left:2px solid #1e8cf0;padding:14px 16px;margin:14px 0}}
.row{{display:grid;grid-template-columns:140px 1fr;gap:8px;align-items:center;padding:3px 0}}
audio{{height:32px;width:100%}} table{{border-collapse:collapse}} td,th{{padding:3px 14px 3px 0;text-align:left}}
th{{color:#6c7f90;font-weight:400}}
</style>
<h1>ГОЛОС ДЖАРВИСА ПО ЭПОХАМ</h1>
<p>Каждая версия — с шумом {NOISE} и ритмом {NOISE_W}, как в Джарвисе. mix-e600 — нынешний голос.
Цифры — подсказка; хрип они почти не видят, решает слух.</p>
{''.join(blocks)}"""
    (OUT / "piper_epochs.html").write_text(page, encoding="utf-8")
    print("Страница:", OUT / "piper_epochs.html")


if __name__ == "__main__":
    main()
