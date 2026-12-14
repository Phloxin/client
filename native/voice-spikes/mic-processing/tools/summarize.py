"""Condenses out/aec.csv and out/ns.csv into the summary tables used in the report.

python3 tools/summarize.py [out dir]  ->  out/summary.md
"""
import csv
import statistics
import sys
from collections import defaultdict
from pathlib import Path

out = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent / "out")


def rows(name):
    with open(out / name) as f:
        return list(csv.DictReader(f))


def num(x):
    try:
        return float(x)
    except (TypeError, ValueError):
        return None


def mean(xs):
    xs = [x for x in xs if x is not None]
    return statistics.fmean(xs) if xs else None


def fmt(x, nd=1):
    return "-" if x is None else f"{x:.{nd}f}"


md = []
aec = rows("aec.csv")
AEC = ["passthrough", "sonora.aec", "sonora.aec-nohint", "sonora.aec-32k", "aec3rs.aec", "pylon.aec"]
FULL = ["sonora.full", "aec3rs.full", "pylon.aec+ns", "pylon.full"]


def case_parts(case):
    p = case.split("_")
    return p[0], p[1], p[2], p[3:]


def grid(cfg, pred):
    return [r for r in aec if r["config"] == cfg and pred(*case_parts(r["case"]))]


md.append("## AEC: linear echo path, all 4 delays (20/60/120/250 ms), echo 0 and -10 dB re near speech\n")
md.append("| config | ERLE RT60 0.2 | ERLE 0.4 | ERLE 0.8 | to 20 dB, median s (never/n) | residual dBFS (mean) | DT near atten dB | DT LSD dB | near-only after far stops, atten dB |")
md.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
for cfg in AEC + FULL:
    def g(rt):
        return mean(num(r["erle_mean_5_25"]) for r in grid(cfg, lambda d, t, e, rest: t == rt and e in ("e0", "e-10") and not rest))
    sel = grid(cfg, lambda d, t, e, rest: e in ("e0", "e-10") and not rest)
    if not sel:
        continue
    conv = [num(r["conv20_s"]) for r in sel]
    never = sum(1 for c in conv if c is None)
    conv_ok = [c for c in conv if c is not None]
    md.append(
        f"| {cfg} | {fmt(g('rt2'))} | {fmt(g('rt4'))} | {fmt(g('rt8'))} | {fmt(statistics.median(conv_ok) if conv_ok else None, 2)} ({never}/{len(conv)}) | "
        f"{fmt(mean(num(r['residual_dbfs']) for r in sel))} | {fmt(mean(num(r['dt_near_atten_db']) for r in sel))} | "
        f"{fmt(mean(num(r['dt_lsd_db']) for r in sel))} | {fmt(mean(num(r['nearsingle_atten_db']) for r in sel))} |"
    )

md.append("\n## AEC: headset-leak level (echo -30 dB re near speech), all delays and RT60s\n")
md.append("| config | ERLE mean | residual dBFS | DT near atten dB | DT LSD dB |")
md.append("|---|---:|---:|---:|---:|")
for cfg in AEC + FULL:
    sel = grid(cfg, lambda d, t, e, rest: e == "e-30" and not rest)
    if sel:
        md.append(f"| {cfg} | {fmt(mean(num(r['erle_mean_5_25']) for r in sel))} | {fmt(mean(num(r['residual_dbfs']) for r in sel))} | "
                  f"{fmt(mean(num(r['dt_near_atten_db']) for r in sel))} | {fmt(mean(num(r['dt_lsd_db']) for r in sel))} |")

md.append("\n## AEC: ERLE by delay (RT60 0.4 s, echo -10 dB), and what breaks it\n")
md.append("| config | 20 ms | 60 ms | 120 ms | 250 ms | soft clip (RT 0.4, e0/-10, mean of 4 delays) | linear same cases | hint -30 ms | hint +30 ms | 100 ppm drift (60/120 ms) | -300 ppm drift (60/120 ms) | delay +20 ms jump: ERLE next 5 s | jump: s to 20 dB |")
md.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
for cfg in AEC:
    def one(case):
        r = [x for x in aec if x["config"] == cfg and x["case"] == case]
        return num(r[0]["erle_mean_5_25"]) if r else None
    def sel(suffix, field="erle_mean_5_25"):
        return mean(num(r[field]) for r in aec if r["config"] == cfg and r["case"].endswith(suffix))
    clip = mean(num(r["erle_mean_5_25"]) for r in aec if r["config"] == cfg and r["case"].endswith("_clip"))
    lin = mean(num(r["erle_mean_5_25"]) for r in grid(cfg, lambda d, t, e, rest: t == "rt4" and e in ("e0", "e-10") and not rest))
    jumps = [r for r in aec if r["config"] == cfg and r["case"].endswith("_jump20")]
    jc = [num(r["conv20_after_jump_s"]) for r in jumps]
    md.append(
        f"| {cfg} | {fmt(one('d20_rt4_e-10'))} | {fmt(one('d60_rt4_e-10'))} | {fmt(one('d120_rt4_e-10'))} | {fmt(one('d250_rt4_e-10'))} | {fmt(clip)} | {fmt(lin)} | "
        f"{fmt(sel('_hint-30'))} | {fmt(sel('_hint+30'))} | {fmt(sel('_drift100'))} | {fmt(sel('_drift-300'))} | {fmt(mean(num(r['erle_5s_after_jump']) for r in jumps))} | "
        f"{', '.join(fmt(c, 2) if c is not None else 'never' for c in jc)} |"
    )

md.append("\n## AEC with noise at the microphone (60 ms, RT60 0.4, echo -10 dB): output level during far-end single talk\n")
md.append("| config | fan 20 dB SNR (noise -46 dBFS) | babble 10 dB SNR (noise -36 dBFS) |")
md.append("|---|---:|---:|")
for cfg in AEC + FULL:
    a = [r for r in aec if r["config"] == cfg and r["case"] == "d60_rt4_e-10_fan20"]
    b = [r for r in aec if r["config"] == cfg and r["case"] == "d60_rt4_e-10_babble10"]
    if a and b:
        md.append(f"| {cfg} | {fmt(num(a[0]['residual_dbfs']))} | {fmt(num(b[0]['residual_dbfs']))} |")

ns = rows("ns.csv")
cfgs = sorted({r["config"] for r in ns if not r["config"].endswith((".aec", ".aec-nohint", ".aec-32k"))})
md.append("\n## Noise suppression, mean of the two voices: noise attenuation in pauses / speech attenuation / LSD (dB)\n")
heads = [(k, s) for k in ("fan", "keyboard", "babble") for s in ("20", "10", "0")]
md.append("| config | " + " | ".join(f"{k} {s}" for k, s in heads) + " | clean: speech atten / LSD |")
md.append("|---|" + "---:|" * (len(heads) + 1))
for cfg in cfgs:
    cells = []
    for k, s in heads:
        sel = [r for r in ns if r["config"] == cfg and r["scene"].endswith(f"_{k}{s}")]
        cells.append(f"{fmt(mean(num(r['pause_noise_atten_db']) for r in sel))} / {fmt(mean(num(r['speech_atten_tf_db']) for r in sel))} / {fmt(mean(num(r['lsd_db']) for r in sel))}")
    clean = [r for r in ns if r["config"] == cfg and r["scene"].endswith("_clean")]
    cells.append(f"{fmt(mean(num(r['speech_atten_tf_db']) for r in clean))} / {fmt(mean(num(r['lsd_db']) for r in clean))}")
    md.append(f"| {cfg} | " + " | ".join(cells) + " |")

md.append("\n## Noise suppression, mean over all 9 noisy conditions and both voices\n")
md.append("| config | noise atten in pauses | speech atten | ΔSNR (atten − speech atten) | LSD | LSD unprocessed |")
md.append("|---|---:|---:|---:|---:|---:|")
pt = [r for r in ns if r["config"] == "passthrough" and not r["scene"].endswith("_clean")]
for cfg in cfgs:
    sel = [r for r in ns if r["config"] == cfg and not r["scene"].endswith("_clean")]
    md.append(f"| {cfg} | {fmt(mean(num(r['pause_noise_atten_db']) for r in sel))} | {fmt(mean(num(r['speech_atten_tf_db']) for r in sel))} | "
              f"{fmt(mean(num(r['delta_snr_db']) for r in sel))} | {fmt(mean(num(r['lsd_db']) for r in sel))} | {fmt(mean(num(r['lsd_db']) for r in pt))} |")

(out / "summary.md").write_text("\n".join(md) + "\n")
print("\n".join(md))
