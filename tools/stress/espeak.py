"""espeak-ng через libespeak-ng.dll (ctypes): текст → звуки (IPA) так же, как их получает голос
Piper (espeak_TextToPhonemes, по фразам). Данные — из папки голоса, чтобы звуки были теми, на
которых он учился."""

import ctypes
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DLL_DIR = ROOT / "tools" / "voice" / "out" / "espeak-ng-1.52" / "files" / "eSpeak NG"
VOICE_DIR = ROOT / "models" / "vits-piper-ru_RU-jarvis"

AUDIO_OUTPUT_SYNCHRONOUS = 2
ESPEAK_CHARS_UTF8 = 1
PHONEMES_IPA = 0x02


class Espeak:
    def __init__(self, dll_dir: Path = DLL_DIR, data_parent: Path = VOICE_DIR):
        os.add_dll_directory(str(dll_dir))
        self.lib = ctypes.CDLL(str(dll_dir / "libespeak-ng.dll"))
        self.lib.espeak_Initialize.restype = ctypes.c_int
        self.lib.espeak_Initialize.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
        rate = self.lib.espeak_Initialize(AUDIO_OUTPUT_SYNCHRONOUS, 0, str(data_parent).encode(), 0)
        if rate <= 0:
            raise RuntimeError(f"espeak_Initialize: {rate}")
        self.lib.espeak_SetVoiceByName.argtypes = [ctypes.c_char_p]
        if self.lib.espeak_SetVoiceByName(b"ru") != 0:
            raise RuntimeError("голос ru не выбран")
        self.lib.espeak_TextToPhonemes.restype = ctypes.c_char_p
        self.lib.espeak_TextToPhonemes.argtypes = [ctypes.POINTER(ctypes.c_void_p), ctypes.c_int, ctypes.c_int]

    def clauses(self, text: str) -> list[str]:
        """Звуки по фразам (как их отдаёт espeak, без знаков препинания)."""
        buf = ctypes.create_string_buffer(text.encode("utf-8"))
        ptr = ctypes.c_void_p(ctypes.addressof(buf))
        out = []
        while ptr.value:
            res = self.lib.espeak_TextToPhonemes(ctypes.byref(ptr), ESPEAK_CHARS_UTF8, PHONEMES_IPA)
            out.append((res or b"").decode("utf-8"))
        return out

    def word(self, word: str) -> str:
        return " ".join(c for c in self.clauses(word) if c)


if __name__ == "__main__":
    import sys
    e = Espeak()
    out = [f"{w}\t{e.clauses(w)}" for w in sys.argv[2:]]
    Path(sys.argv[1]).write_text("\n".join(out) + "\n", encoding="utf-8")
