# .venv/bin/python gen_music.py  -> public/music_raw.wav
#
# The score and every sound effect, synthesized here from nothing: no samples,
# no loops. 12 bars at 144 BPM in E Phrygian dominant, the Goa scale. It reads
# the same src/timeline.json the picture does, so each key press, cut and drop
# lands on the same sample the frame does.
import json
import os
import wave

import numpy as np
from scipy.signal import butter, fftconvolve, sosfilt

T = json.load(open("src/timeline.json"))
SR = 48000
DUR = T["duration"]
N = int(SR * DUR)
BEAT = 60 / T["bpm"]
S16 = BEAT / 4
BAR = BEAT * 4
rng = np.random.default_rng(144)


def at(pos):
    bar, beat = pos
    return ((bar - 1) * 4 + beat) * BEAT


def B(bar, beat=0.0):
    return at([bar, beat])


DROP = at(T["drop"])
END = at(T["end"])
ROOT = 40  # E2


def mtof(m):
    return 440.0 * 2 ** ((m - 69) / 12)


def tt(n):
    return np.arange(n) / SR


def bus():
    return np.zeros((2, N))


def add(b, when, sig, gain=1.0, pan=0.0):
    """Mix a mono or stereo signal into bus `b` at `when` seconds."""
    i = int(round(when * SR))
    if i >= N or i < 0:
        return
    if sig.ndim == 1:
        l, r = np.cos((pan + 1) * np.pi / 4), np.sin((pan + 1) * np.pi / 4)
        sig = np.vstack([sig * l * 1.414, sig * r * 1.414])
    n = min(sig.shape[1], N - i)
    b[:, i : i + n] += gain * sig[:, :n]


def filt(x, kind, f, order=2):
    return sosfilt(butter(order, f, kind, fs=SR, output="sos"), x, axis=-1)


def saw(f, n, phase=0.0):
    ph = (phase + np.cumsum(np.full(n, f) if np.isscalar(f) else f) / SR) % 1.0
    return 2 * ph - 1


def adsr(n, a=0.005, r=0.03):
    e = np.ones(n)
    na, nr = min(n, int(a * SR)), min(n, int(r * SR))
    e[:na] = np.linspace(0, 1, na)
    e[n - nr :] *= np.linspace(1, 0, nr)
    return e


def svf(x, cutoff, res):
    """A resonant lowpass whose cutoff moves every sample: the acid filter."""
    out = np.empty_like(x)
    low = band = 0.0
    f = 2 * np.sin(np.pi * np.clip(cutoff, 40, 9000) / (SR * 2))
    q = 2 * (1 - res)
    xs, fs, qs = x.tolist(), f.tolist(), (q if not np.isscalar(q) else np.full(len(x), q)).tolist()
    for i in range(len(xs)):
        fi, qi, xi = fs[i], qs[i], xs[i]
        for _ in range(2):  # twice per sample, so it stays stable up high
            low += fi * band
            band += fi * (xi - low - qi * band)
        out[i] = low
    return out


def delay(x, time, feedback=0.45, mix=0.4, taps=6):
    """A ping-pong echo: each repeat lands on the other side."""
    out = x.copy()
    d = int(time * SR)
    for k in range(1, taps + 1):
        g = mix * feedback ** (k - 1)
        if k * d >= x.shape[1]:
            break
        src = x[::-1] if k % 2 else x
        out[:, k * d :] += g * src[:, : x.shape[1] - k * d]
    return out


def reverb(x, seconds=1.8, mix=0.25):
    n = int(seconds * SR)
    ir = rng.standard_normal((2, n)) * np.exp(-tt(n) / (seconds / 5))
    ir = filt(ir, "lowpass", 6000)
    wet = np.vstack([fftconvolve(x[c], ir[c])[: x.shape[1]] for c in range(2)])
    return x + mix * wet / np.sqrt(n / 40)


# ---------------- instruments ----------------


def kick(amp=1.0):
    n = int(0.3 * SR)
    t = tt(n)
    f = 46 + 300 * np.exp(-t / 0.016) + 70 * np.exp(-t / 0.07)
    body = np.sin(2 * np.pi * np.cumsum(f) / SR) * np.exp(-t / 0.15)
    click = filt(rng.standard_normal(n), "highpass", 3000) * np.exp(-t / 0.002) * 0.3
    return np.tanh((body + click) * 1.9) * amp * adsr(n, 0.0005, 0.02)


def heartbeat():
    """The sober kick: the same drum, heard through a wall."""
    return filt(kick(), "lowpass", 140, 4) * 1.6


def bass_note(m, dur):
    n = int(dur * SR)
    f = mtof(m)
    t = tt(n)
    x = 0.7 * saw(f, n) + 0.5 * np.sign(np.sin(2 * np.pi * f * t))
    x = filt(x, "lowpass", 620) + 0.5 * np.sin(2 * np.pi * f * t)
    return np.tanh(x * 1.5) * np.exp(-t / 0.11) * adsr(n, 0.003, 0.015)


def hat(open_=False):
    n = int((0.26 if open_ else 0.05) * SR)
    nz = filt(rng.standard_normal(n), "highpass", 8000, 4)
    return nz * np.exp(-tt(n) / (0.07 if open_ else 0.012)) * 0.5


def snare():
    n = int(0.22 * SR)
    t = tt(n)
    nz = filt(rng.standard_normal(n), "bandpass", [1200, 7000]) * np.exp(-t / 0.055)
    tone = np.sin(2 * np.pi * (190 + 80 * np.exp(-t / 0.02)) * t) * np.exp(-t / 0.05)
    return np.tanh(nz * 0.9 + tone * 0.7)


def sitar(m, dur, bend=0.0):
    """A plucked string that slides into its note and buzzes as it rings."""
    n = int(dur * SR)
    t = tt(n)
    f = mtof(m) * 2 ** ((bend * np.exp(-t / 0.045)) / 12) * (1 + 0.004 * np.sin(2 * np.pi * 5.5 * t) * np.minimum(1, t / 0.2))
    ph = np.cumsum(f) / SR
    x = np.zeros(n)
    for k in range(1, 15):
        # The buzz: upper harmonics ring on after the lower ones have gone.
        x += np.sin(2 * np.pi * k * ph + k) * (1 / k**0.7) * np.exp(-t * (1.2 + 3.2 / k))
    x += 0.2 * np.sin(2 * np.pi * 2 * ph) * np.exp(-t / 0.5)
    return np.tanh(x * 0.5) * adsr(n, 0.002, 0.05)


def drone(dur):
    """A tanpura of sorts: E and B, with a slow sweep through the overtones."""
    n = int(dur * SR)
    t = tt(n)
    out = np.zeros((2, n))
    for m, pan, rate in [(ROOT - 12, -0.3, 0.19), (ROOT - 5, 0.5, 0.23), (ROOT, -0.6, 0.29), (ROOT + 12, 0.3, 0.37)]:
        f = mtof(m)
        centre = 5 + 4 * np.sin(2 * np.pi * rate * t + m)
        v = np.zeros(n)
        for k in range(1, 20):
            v += np.sin(2 * np.pi * f * k * t + k * 1.7) * np.exp(-(((k - centre) / 2.2) ** 2)) / np.sqrt(k)
        v += 0.5 * np.sin(2 * np.pi * f * t)
        out[0] += v * np.cos((pan + 1) * np.pi / 4)
        out[1] += v * np.sin((pan + 1) * np.pi / 4)
    return out / 4


def pad(notes, dur):
    n = int(dur * SR)
    out = np.zeros((2, n))
    for m in notes:
        for k, cents in enumerate([-11, 0, 11]):
            v = saw(mtof(m) * 2 ** (cents / 1200), n, phase=rng.random())
            pan = [-0.8, 0, 0.8][k]
            out[0] += v * np.cos((pan + 1) * np.pi / 4)
            out[1] += v * np.sin((pan + 1) * np.pi / 4)
    out = filt(out / (len(notes) * 2), "lowpass", 2600)
    # A slow flanger: the signal against a copy of itself that drifts.
    idx = np.arange(n) - (0.003 + 0.0025 * np.sin(2 * np.pi * 0.3 * tt(n))) * SR
    for c in range(2):
        out[c] = 0.6 * out[c] + 0.6 * np.interp(idx + c * 40, np.arange(n), out[c])
    return out * adsr(n, 0.25, 0.8)


def bell(m, dur=1.0, idx=2.0):
    n = int(dur * SR)
    t = tt(n)
    f = mtof(m)
    mod = np.sin(2 * np.pi * f * 3.01 * t) * idx * np.exp(-t / 0.2)
    return np.sin(2 * np.pi * f * t + mod) * np.exp(-t / (dur / 4)) * adsr(n, 0.002, 0.05)


def blip(m, dur=0.09):
    n = int(dur * SR)
    t = tt(n)
    f = mtof(m)
    return (np.sin(2 * np.pi * f * t) + 0.25 * np.sin(4 * np.pi * f * t)) * np.exp(-t / (dur / 4))


def click(amp=1.0):
    n = int(0.03 * SR)
    t = tt(n)
    return (filt(rng.standard_normal(n), "bandpass", [1800, 6000]) * np.exp(-t / 0.004) + 0.3 * np.sin(2 * np.pi * 2300 * t) * np.exp(-t / 0.003)) * amp


def thunk():
    n = int(0.18 * SR)
    t = tt(n)
    return np.sin(2 * np.pi * (70 + 120 * np.exp(-t / 0.015)) * t) * np.exp(-t / 0.05)


def zap(f0, f1, dur=0.3):
    """The laser of every psytrance record: a sine that falls (or climbs) fast."""
    n = int(dur * SR)
    t = tt(n)
    f = f0 * (f1 / f0) ** (t / dur)
    return np.sin(2 * np.pi * np.cumsum(f) / SR) * adsr(n, 0.002, dur * 0.5) * 0.7


def noise_sweep(dur, f0, f1, power=2.0):
    n = int(dur * SR)
    x = rng.standard_normal((2, n))
    y = np.zeros_like(x)
    block = 512
    zi = None
    for s in range(0, n, block):
        fc = f0 * (f1 / f0) ** (s / n)
        sos = butter(2, [fc * 0.7, min(fc * 1.4, SR / 2 - 1000)], "bandpass", fs=SR, output="sos")
        if zi is None:
            zi = np.zeros((sos.shape[0], 2, 2))
        y[:, s : s + block], zi = sosfilt(sos, x[:, s : s + block], axis=-1, zi=zi)
    return y * (tt(n) / dur) ** power


def impact():
    n = int(2.2 * SR)
    t = tt(n)
    boom = np.sin(2 * np.pi * np.cumsum(34 + 50 * np.exp(-t / 0.07)) / SR) * np.exp(-t / 0.6)
    crash = filt(rng.standard_normal(n), "bandpass", [300, 9000]) * np.exp(-t / 0.4) * 0.3
    return np.tanh((boom * 1.2 + crash) * 1.3) * 0.8


# ---------------- the score ----------------

# Phrygian dominant, in semitones above the root: E F G# A B C D.
drums, bass, acid_bus, lead, pads, fx, ui = bus(), bus(), bus(), bus(), bus(), bus(), bus()

# The roots under each bar from the drop on. F is the flat second: the itch.
ROOTS = {3: 0, 4: 0, 5: 0, 6: 0, 7: 1, 8: 0, 9: -2, 10: 0, 11: 0}
KICK_OFF = B(10, 2)  # the kick steps out for the last two beats before the end card
kicks = []

# Sober: a heartbeat through the wall, and the room.
for i in range(8):
    add(drums, i * BEAT, heartbeat(), 0.24 if i % 2 == 0 else 0.14)

for bar in range(3, 12):
    for beat in range(4):
        when = B(bar, beat)
        if KICK_OFF <= when < END:
            continue
        kicks.append(when)
        add(drums, when, kick(), 0.82)
        # The rolling bass: three sixteenths in the gap after every kick.
        for s in (1, 2, 3):
            add(bass, when + s * S16, bass_note(ROOT - 12 + ROOTS[bar], S16 * 0.95), 0.62 if s != 2 else 0.5)
        add(drums, when + BEAT / 2, hat(open_=True), 0.3 if bar >= 4 else 0.16, pan=0.15)
        if bar >= 5:
            for s in (1, 3):
                add(drums, when + s * S16, hat(), 0.16, pan=-0.3 if s == 1 else 0.3)
            if beat in (1, 3) and bar < 11:
                add(drums, when, snare(), 0.34)

# Bar 10: a snare roll that doubles its speed into the end card.
roll_start, roll_end = B(10), END - S16
steps = [roll_start + i * S16 for i in range(8)] + [B(10, 2) + i * S16 / 2 for i in range(14)]
for i, when in enumerate(steps):
    if when < roll_end:
        add(drums, when, snare(), 0.14 + 0.3 * (i / len(steps)) ** 1.5)

# The acid line: one saw, one resonant filter, sixteen steps a bar.
PAT_A = [0, 12, 0, 1, 0, 4, 12, 0, 13, 12, 0, 5, 4, 1, 0, 10]
PAT_B = [12, 0, 13, 12, 16, 0, 12, 17, 16, 13, 12, 0, 19, 16, 13, 12]
ACCENT = {0, 3, 6, 10, 13}
SLIDE = {2, 8, 13}
a0, a1 = DROP, END
an = int((a1 - a0) * SR)
freq = np.zeros(an)
gate = np.zeros(an)
cut = np.zeros(an)
for bar in range(3, 11):
    pat = PAT_B if bar in (5, 6, 9, 10) else PAT_A
    for s in range(16):
        i0 = int((B(bar) + s * S16 - a0) * SR)
        i1 = min(an, i0 + int(S16 * SR))
        n = i1 - i0
        note = ROOT + pat[s] + (ROOTS[bar] if pat[s] in (0, 12) else 0)
        freq[i0:i1] = mtof(note)
        long = s in SLIDE
        g = np.ones(n) if long else adsr(n, 0.002, 0.012) * (tt(n) < S16 * 0.62)
        gate[i0:i1] = g * (1.0 if s in ACCENT else 0.72)
        # How open the filter is: it climbs with the trip.
        climb = (B(bar) + s * S16 - DROP) / (END - DROP)
        base = 260 + 2900 * climb**1.3 + 500 * np.sin(2 * np.pi * (B(bar) + s * S16) / (BAR * 2))
        cut[i0:i1] = base + (2600 if s in ACCENT else 1100) * np.exp(-tt(n) / (0.09 if s in ACCENT else 0.05))
# Slides: the pitch glides, it doesn't jump.
freq = filt(freq, "lowpass", 60, 1)
osc = saw(freq, an)
acid = np.tanh(svf(osc * gate, cut, 0.9) * 2.4)
acid *= np.minimum(1, tt(an) / 1.2) ** 0.5 * 0.55 + 0.45  # it comes up with the color
acid_st = np.vstack([acid, acid]) * adsr(an, 0.005, 0.02)
acid_st = delay(acid_st, 3 * S16, feedback=0.4, mix=0.3)
add(acid_bus, a0, acid_st, 0.36)

# The lead: a string that bends into each note. Two phrases, the second higher.
PHRASE_1 = [(0, 64, 1.0, -2), (1.0, 68, 0.5, -1), (1.5, 69, 0.5, -1), (2.0, 71, 1.0, -2), (3.0, 72, 0.5, -1), (3.5, 71, 0.5, 1),
            (4.0, 69, 0.75, 2), (4.75, 68, 0.75, 1), (5.5, 65, 0.5, 3), (6.0, 64, 1.6, 1)]
PHRASE_2 = [(0, 71, 0.75, -3), (0.75, 72, 0.75, -1), (1.5, 76, 0.5, -4), (2.0, 77, 0.5, -1), (2.5, 76, 0.5, 1), (3.0, 80, 1.0, -4),
            (4.0, 81, 0.5, -1), (4.5, 80, 0.5, 1), (5.0, 83, 0.5, -3), (5.5, 84, 0.5, -1), (6.0, 88, 1.8, -4)]
for start, phrase, gain in [(B(5), PHRASE_1, 0.44), (B(7), PHRASE_1, 0.32), (B(9), PHRASE_2, 0.46)]:
    for beat, m, length, bend in phrase:
        add(lead, start + beat * BEAT, sitar(m, max(0.5, length * BEAT * 1.6), bend), gain, pan=0.25 * np.sin(beat))

# The drone runs under everything, faint while sober.
dr = drone(DUR)
dr_env = np.interp(tt(N), [0, DROP - 0.4, DROP, END, DUR - 0.3, DUR], [0.25, 0.5, 1.0, 1.0, 0.7, 0.0])
pads += dr * dr_env * 0.42

# Pads: one chord for the come-up, a wide one for the peak, the major for the end.
add(pads, DROP, pad([52, 59, 64, 68], B(9) - DROP), 0.32)
add(pads, B(9), pad([52, 57, 62, 65, 69], END - B(9)), 0.4)
add(pads, END, pad([40, 52, 59, 64, 68, 71], DUR - END), 0.5)

# ---------------- sound for what's on screen ----------------

s = T["sober"]
for when, gap in [(at(s["type1"]), 0.14), (at(s["type2"]), 0.17)]:
    add(ui, when, click(0.8), 0.5, pan=0.2)
    add(ui, when + gap, click(0.7), 0.5, pan=0.3)
add(ui, at(s["enter1"]), thunk(), 0.5)
add(ui, at(s["enter1"]), click(), 0.5)

# The tab: it whistles down, lands, and rings.
land = at(s["tab"])
add(fx, land - 0.5, zap(2600, 520, 0.5), 0.28, pan=0.2)
add(fx, land, bell(76, 2.2, 3.0), 0.26, pan=0.2)
add(fx, land, bell(64, 1.6, 1.5), 0.16, pan=-0.2)
add(ui, land, thunk(), 0.6)

# Enter. Then the room pulls back before it lets go.
enter = at(s["enter2"])
add(ui, enter, thunk(), 0.8)
add(ui, enter, click(), 0.6)
rise = B(2)
add(fx, rise, noise_sweep(DROP - rise, 300, 9000, 2.4), 0.24)
rn = int((DROP - rise) * SR)
riser = saw(mtof(52) * 2 ** (tt(rn) / (DROP - rise) * 2), rn) * (tt(rn) / (DROP - rise)) ** 2
add(fx, rise, filt(riser, "lowpass", 3000), 0.14)

for bar in (3, 5, 9, 11):
    add(fx, B(bar), impact(), 0.55 if bar != 11 else 0.7)
for bar, pan in [(5, -0.5), (7, 0.5), (9, -0.4)]:
    add(fx, B(bar), delay(np.vstack([zap(5200, 180, 0.32)] * 2), 3 * S16, 0.5, 0.5), 0.2, pan=0.0)

# Every key press is a note, so the typing plays along.
KEYS = [76, 80, 81, 83, 88, 83, 81, 80]
TABS = [64, 68, 69, 71, 74, 76]
tabs = 0
for i, step in enumerate(T["script"]):
    when = at(step["at"])
    if step.get("tab"):
        add(ui, when, bell(TABS[tabs] + 12, 0.9, 2.2), 0.3, pan=-0.6 + tabs * 0.24)
        tabs += 1
    elif step.get("trash"):
        add(fx, when, zap(1800, 90, 0.34), 0.42)
    elif step.get("undo"):
        add(fx, when, zap(140, 2400, 0.3), 0.36)
        add(ui, when + 0.26, bell(88, 0.8, 1.5), 0.3)
    else:
        add(ui, when, blip(KEYS[i % len(KEYS)]), 0.5, pan=0.5 * np.sin(i * 1.7))

# The run-up to the end card, and the card itself: one word a beat.
add(fx, B(10), noise_sweep(END - B(10), 400, 11000, 2.0), 0.55)
zn = int((END - B(10)) * SR)
climb = saw(mtof(64) * 2 ** (tt(zn) / (END - B(10)) * 1.0), zn) * (tt(zn) / (END - B(10))) ** 1.5
add(fx, B(10), filt(climb, "lowpass", 5000), 0.13)
for i, pos in enumerate(T["headline"]):
    add(lead, at(pos), sitar([76, 80, 83, 88][i], 1.6, -2), 0.34, pan=-0.3 + i * 0.2)
    add(ui, at(pos), bell([64, 68, 71, 76][i], 1.4, 2.0), 0.22)

# The comedown: the kick is gone, the string walks home, and it ends on E.
o = T["outro"]
for pos, m in [(o["sub"], 71), (o["install"], 68), (o["free"], 64)]:
    add(lead, at(pos), sitar(m, 2.2, 2), 0.34)
    add(ui, at(pos), bell(m - 12, 1.8, 1.5), 0.2)
add(fx, at(o["sub"]), impact(), 0.32)

# ---------------- mix ----------------

# Everything but the drums ducks under each kick: the pump.
duck = np.ones(N)
for when in kicks:
    i = int(when * SR)
    n = min(int(0.2 * SR), N - i)
    duck[i : i + n] = np.minimum(duck[i : i + n], 1 - 0.75 * np.exp(-tt(n) / 0.06))

lead = reverb(delay(filt(lead, "lowpass", 6500), 3 * S16, 0.4, 0.35), 2.2, 0.3)
fx = reverb(fx, 2.0, 0.22)
ui = reverb(ui, 1.2, 0.18)
pads = reverb(pads, 2.5, 0.2)

parts = {"drums": drums, "bass": bass * duck, "acid": acid_bus * (0.4 + 0.6 * duck), "lead": lead * (0.6 + 0.4 * duck), "pads": pads * duck, "fx": fx, "ui": ui}
mix = sum(parts.values())
if os.environ.get("LEVELS"):
    # Each part's level in dB, bar by bar, to balance the mix by the numbers.
    print("bar   " + "".join(f"{k:>7}" for k in parts) + "    mix   peak")
    for bar in range(1, 13):
        i0, i1 = int(B(bar) * SR), int(B(bar + 1) * SR)
        db = lambda x: 20 * np.log10(np.sqrt(np.mean(x[:, i0:i1] ** 2)) + 1e-9)
        print(f"{bar:>3}   " + "".join(f"{db(v):7.1f}" for v in parts.values()) + f"{db(mix):7.1f}{np.max(np.abs(mix[:, i0:i1])):7.2f}")

# The breath before the drop, and before the end card: a sixteenth of nothing.
for when in (DROP, END):
    i0, i1 = int((when - S16) * SR), int(when * SR)
    ramp = int(0.01 * SR)
    mix[:, i0:i1] *= 0.05
    mix[:, i0 - ramp : i0] *= np.linspace(1, 0.05, ramp)

mix[:, -int(0.35 * SR) :] *= np.linspace(1, 0, int(0.35 * SR)) ** 1.5
mix[:, : int(0.01 * SR)] *= np.linspace(0, 1, int(0.01 * SR))
mix = filt(mix, "highpass", 28)
mix = np.tanh(mix * 0.6)
mix *= 0.89 / np.max(np.abs(mix))

with wave.open("public/music_raw.wav", "wb") as w:
    w.setnchannels(2)
    w.setsampwidth(2)
    w.setframerate(SR)
    w.writeframes((mix.T * 32767).astype("<i2").tobytes())
print(f"public/music_raw.wav  {DUR}s  peak {np.max(np.abs(mix)):.2f}")
