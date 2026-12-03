"""Level and dominant frequency of a mono WAV (as written by bench.sh audio)."""
import sys
import wave

import numpy as np

if len(sys.argv) != 2:
    sys.exit("usage: audio_stats.py file.wav")
with wave.open(sys.argv[1]) as w:
    rate, n = w.getframerate(), w.getnframes()
    raw = w.readframes(n)
    width, ch = w.getsampwidth(), w.getnchannels()
dtype = {2: "<i2", 4: "<i4"}[width]
x = np.frombuffer(raw, dtype=dtype).astype(float)
x = x.reshape(-1, ch).mean(axis=1) / float(2 ** (8 * width - 1))
rms = float(np.sqrt(np.mean(x**2)))
peak = float(np.abs(x).max())
db = lambda v: 20 * np.log10(max(v, 1e-9))
spec = np.abs(np.fft.rfft(x * np.hanning(len(x))))
freqs = np.fft.rfftfreq(len(x), 1 / rate)
band = freqs > 50  # ignore mains hum / DC
f0 = freqs[band][spec[band].argmax()]
# Peak-to-median ratio: a pure tone is far above the spectral floor, noise is not.
tonal = spec[band].max() / max(np.median(spec[band]), 1e-9)
print(f"{sys.argv[1]}: {len(x)/rate:.1f}s rms={db(rms):.1f} dBFS peak={db(peak):.1f} dBFS "
      f"dominant={f0:.0f} Hz tonality={tonal:.0f}x")
