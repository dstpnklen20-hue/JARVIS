"""Запуск обучения piper1-gpl без сохранения по оценке val_mos.

Встроенный в piper.train второй ModelCheckpoint следит за val_mos (модель
UTMOS из интернета); при --model.mos_metric none метрики нет и Lightning
падает в конце первой эпохи. Оставляем только сохранение по val_mel; свои
(каждые 20 эпох) — в train_config.yaml. Аргументы — как у `python -m piper.train`.
"""

import sys

import piper.train.__main__ as piper_train

piper_train._DEFAULT_CALLBACKS[:] = piper_train._DEFAULT_CALLBACKS[:1]

# Продолжение (--ckpt_path): Lightning берёт настройки модели из чекпоинта,
# в том числе warmstart_ckpt первого запуска, и аргументом его не перебить.
# piper применяет тёплый старт в on_fit_start — уже после восстановления весов,
# и обучение незаметно начинается заново с dmitri. При продолжении — отключаем.
if "--ckpt_path" in sys.argv:
    from piper.train.vits.lightning import VitsModel

    _on_fit_start = VitsModel.on_fit_start

    def _resume_on_fit_start(self):
        self._warmstart_ckpt = None
        self._vocoder_warmstart_ckpt = None
        _on_fit_start(self)

    VitsModel.on_fit_start = _resume_on_fit_start
piper_train.main()
