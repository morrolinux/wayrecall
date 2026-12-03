#!/usr/bin/env python3
"""Compares the JPEGs of the archive with video codecs, on real captures.

1. Capture, during normal use (an hour or more; ~1.3 MB a screen every 5 s):
     wayrecall run --debug-plain DIR --debug-bench --no-audio
   It writes every picture as lossless PNG, the JPEG the archive would store,
   and in DIR/bench.csv what deduplication would have kept.
2. Compare:  python3 -I dev/bench/video.py DIR [--quick] [--ocr DUMP]
   Needs only ffmpeg/ffprobe (x264, SVT-AV1, rav1e, libjxl; VAAPI if present).
   Encoders run on one thread: CPU per picture is what the recorder would pay.
   --ocr DUMP: the OCR example binary (cargo build --release -p wayrecall-ocr
   --example dump); compares the words read on decoded pictures with those read
   on the original. Results go to DIR/bench/results.{md,json}.
"""
import argparse
import csv
import json
import os
import re
import resource
import shutil
import statistics
import subprocess
import sys
import time

GOP = 60  # one keyframe every 5 minutes at one picture every 5 s

# name, encoder arguments, needs VAAPI
VIDEO = [
    ("x264 veryfast crf23 420", "-c:v libx264 -preset veryfast -crf 23 -pix_fmt yuv420p -threads 1", False),
    ("x264 veryfast crf23 444", "-c:v libx264 -preset veryfast -crf 23 -pix_fmt yuv444p -threads 1", False),
    ("x264 medium crf23 444", "-c:v libx264 -preset medium -crf 23 -pix_fmt yuv444p -threads 1", False),
    ("x264 veryfast crf28 444", "-c:v libx264 -preset veryfast -crf 28 -pix_fmt yuv444p -threads 1", False),
    ("svt-av1 p10 crf35 scm", "-c:v libsvtav1 -preset 10 -crf 35 -pix_fmt yuv420p -svtav1-params scm=1:lp=1", False),
    ("svt-av1 p8 crf35 scm", "-c:v libsvtav1 -preset 8 -crf 35 -pix_fmt yuv420p -svtav1-params scm=1:lp=1", False),
    ("rav1e s10 qp100 444", "-c:v librav1e -speed 10 -qp 100 -pix_fmt yuv444p -threads 1", False),
    ("vaapi h264 qp26", "-vf format=nv12,hwupload -c:v h264_vaapi -qp 26", True),
]
QUICK = {"x264 veryfast crf23 444", "svt-av1 p10 crf35 scm", "rav1e s10 qp100 444"}
STILL = [("jxl d1 e3", "-c:v libjxl -distance 1 -effort 3 -threads 1", ".jxl")]


def ffmpeg(args, quiet=True):
    """Runs ffmpeg; returns (CPU seconds of the child, wall seconds, stderr)."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.monotonic()
    p = subprocess.run(["ffmpeg", "-hide_banner", "-nostdin", "-y", *args],
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    wall = time.monotonic() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    if p.returncode != 0:
        raise RuntimeError(p.stderr.strip().splitlines()[-1] if p.stderr.strip() else "ffmpeg failed")
    return cpu, wall, p.stderr


def packets(path):
    """Sizes of the coded pictures and whether each is a keyframe."""
    out = subprocess.run(["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                          "packet=size,flags", "-of", "csv=p=0", path],
                         capture_output=True, text=True, check=True).stdout
    sizes = []
    for line in out.split():
        size, flags = line.split(",", 1)
        sizes.append((int(size), "K" in flags))
    return sizes


def quality(distorted_args, reference_args):
    """SSIM (All) and PSNR (average) of a sequence against the original."""
    _, _, err = ffmpeg([*distorted_args, *reference_args, "-lavfi",
                        "[0:v]format=yuv444p[a];[1:v]format=yuv444p[b];[a][b]ssim;"
                        "[0:v]format=yuv444p[c];[1:v]format=yuv444p[d];[c][d]psnr",
                        "-f", "null", "-"])
    ssim = re.findall(r"SSIM .*All:([\d.]+)", err)
    psnr = re.findall(r"PSNR .*average:([\d.inf]+)", err)
    return (float(ssim[-1]) if ssim else None, float(psnr[-1]) if psnr else None)


def seq(folder):
    return ["-framerate", "0.2", "-i", os.path.join(folder, "%06d.png")]


def link(folder, files, ext):
    shutil.rmtree(folder, ignore_errors=True)
    os.makedirs(folder)
    for i, f in enumerate(files):
        os.symlink(os.path.abspath(f), os.path.join(folder, f"{i:06d}{ext}"))


def words(dump, paths):
    """Words of 3+ letters read by the OCR on each picture."""
    out = []
    for p in paths:
        text = subprocess.run([dump, p], capture_output=True, text=True).stdout
        out.append(set(re.findall(r"\w{3,}", text.lower())))
    return out


def recall(found, truth):
    total = sum(len(t) for t in truth)
    if total == 0:
        return None
    return sum(len(f & t) for f, t in zip(found, truth)) / total


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("dir")
    ap.add_argument("--quick", action="store_true", help="only x264 444, SVT-AV1 p10 and rav1e")
    ap.add_argument("--ocr", metavar="DUMP", help="OCR example binary, to compare words read")
    ap.add_argument("--ocr-samples", type=int, default=12)
    ap.add_argument("--wayrecall", metavar="BIN",
                    help="time the archive's JPEG on this machine (bench-jpeg) instead of the capturing one")
    ap.add_argument("--only", action="append", help="screens to compare, by name; all by default")
    ap.add_argument("--vaapi", default="/dev/dri/renderD128")
    a = ap.parse_args()

    rows = list(csv.DictReader(open(os.path.join(a.dir, "bench.csv"))))
    work = os.path.join(a.dir, "bench")
    os.makedirs(work, exist_ok=True)
    screens = {}
    for r in rows:
        screens.setdefault(r["output"], []).append(r)

    report, results = [], {"cpu": cpu_name(), "screens": {}}
    report.append(f"# Video vs JPEG\n\nCPU: {results['cpu']}. GOP {GOP} pictures, encoders on 1 thread.\n")
    for output, frames in sorted(screens.items()):
        if a.only and output not in a.only:
            continue
        frames.sort(key=lambda r: int(r["unix_ms"]))
        # One size per stream: the most common one.
        size = statistics.mode((r["width"], r["height"]) for r in frames)
        frames = [r for r in frames if (r["width"], r["height"]) == size]
        n = len(frames)
        if n < 2:
            continue
        gaps = [int(b["unix_ms"]) - int(a_["unix_ms"]) for a_, b in zip(frames, frames[1:])]
        interval = statistics.median(gaps) / 1000
        hours = n * interval / 3600
        print(f"\n== {output}: {n} pictures {size[0]}x{size[1]}, every {interval:g} s, {hours * 60:.0f} min", file=sys.stderr)

        src = os.path.join(work, f"src-{output}")
        link(src, [os.path.join(a.dir, r["png"]) for r in frames], ".png")
        kept = [r for r in frames if r["full_kept"] == "1"]
        jpg = os.path.join(work, f"jpg-{output}")
        link(jpg, [os.path.join(a.dir, r["jpeg"]) for r in frames], ".jpg")

        # What reading the PNGs costs, to take it off the encoders.
        png_cpu, _, _ = ffmpeg(["-threads", "1", *seq(src), "-f", "null", "-"])
        per_png = png_cpu / n

        table = []
        all_bytes = sum(int(r["jpeg_bytes"]) for r in frames)
        kept_bytes = sum(int(r["jpeg_bytes"]) for r in kept)
        thin_bytes = sum(int(r["thin_bytes"]) for r in frames)
        jpeg_ms = statistics.mean(float(r["jpeg_ms"]) for r in frames)
        if a.wayrecall:
            sample = frames[:: max(1, n // 30)]
            out = subprocess.run([a.wayrecall, "bench-jpeg", *(os.path.join(a.dir, r["png"]) for r in sample)],
                                 capture_output=True, text=True, check=True).stdout
            jpeg_ms = statistics.mean(float(line.split()[2]) for line in out.splitlines())
        ssim, psnr = quality(["-framerate", "0.2", "-i", os.path.join(jpg, "%06d.jpg")], seq(src))
        base = kept_bytes
        table.append(dict(name="JPEG q85, all (today without dedup)", bytes=all_bytes, ssim=ssim, psnr=psnr,
                          enc_ms=jpeg_ms, dec_ms=None, key_kib=None, delta_kib=None))
        table.append(dict(name="JPEG q85 + dedup (today)", bytes=kept_bytes, ssim=ssim, psnr=psnr,
                          enc_ms=jpeg_ms, dec_ms=None, key_kib=None, delta_kib=None, note=f"{len(kept)}/{n} kept"))
        print(f"  JPEG: {kept_bytes / 2**20:.1f} MiB kept, thin {thin_bytes / 2**20:.1f} MiB", file=sys.stderr)

        for name, args, vaapi in VIDEO:
            if a.quick and name not in QUICK:
                continue
            out = os.path.join(work, f"{output}-{re.sub(r'[^a-z0-9]+', '-', name)}.mkv")
            pre = ["-vaapi_device", a.vaapi] if vaapi else []
            try:
                cpu, wall, _ = ffmpeg([*pre, *seq(src), *args.split(), "-g", str(GOP), "-bf", "0", out])
            except RuntimeError as e:
                print(f"  {name}: skipped ({e})", file=sys.stderr)
                continue
            p = packets(out)
            size_ = sum(s for s, _ in p)
            dcpu, _, _ = ffmpeg(["-threads", "1", "-i", out, "-f", "null", "-"])
            ssim, psnr = quality(["-i", out], seq(src))
            keys = [s for s, k in p if k]
            deltas = [s for s, k in p if not k]
            table.append(dict(name=name, bytes=size_, ssim=ssim, psnr=psnr,
                              enc_ms=max(0.0, cpu / n - per_png) * 1000, dec_ms=dcpu / len(p) * 1000,
                              key_kib=statistics.mean(keys) / 1024 if keys else None,
                              delta_kib=statistics.median(deltas) / 1024 if deltas else None, file=out))
            print(f"  {name}: {size_ / 2**20:.1f} MiB, {table[-1]['enc_ms']:.0f} ms/picture", file=sys.stderr)

        for name, args, ext in STILL:
            if a.quick:
                continue
            ks = os.path.join(work, f"kept-{output}")
            link(ks, [os.path.join(a.dir, r["png"]) for r in kept], ".png")
            out = os.path.join(work, f"{output}-{re.sub(r'[^a-z0-9]+', '-', name)}")
            shutil.rmtree(out, ignore_errors=True)
            os.makedirs(out)
            try:
                cpu, _, _ = ffmpeg(["-framerate", "0.2", "-i", os.path.join(ks, "%06d.png"), *args.split(),
                                    "-f", "image2", os.path.join(out, "%06d" + ext)])
            except RuntimeError as e:
                print(f"  {name}: skipped ({e})", file=sys.stderr)
                continue
            size_ = sum(os.path.getsize(os.path.join(out, f)) for f in os.listdir(out))
            ssim, psnr = quality(["-framerate", "0.2", "-i", os.path.join(out, "%06d" + ext)],
                                 ["-framerate", "0.2", "-i", os.path.join(ks, "%06d.png")])
            table.append(dict(name=name + " + dedup", bytes=size_, ssim=ssim, psnr=psnr,
                              enc_ms=max(0.0, cpu / len(kept) - per_png) * 1000, dec_ms=None,
                              key_kib=None, delta_kib=None))

        if a.ocr:
            ocr_compare(a, work, output, src, n, table)

        for t in table:
            t["mib_hour"] = t["bytes"] / 2**20 / hours
            t["vs_today"] = base / t["bytes"] if t["bytes"] else None
        results["screens"][output] = dict(pictures=n, size=size, interval=interval, minutes=hours * 60,
                                          thin_mib_hour=thin_bytes / 2**20 / hours, rows=table)
        report.append(f"\n## {output}: {size[0]}x{size[1]}, {n} pictures, {hours * 60:.0f} min\n")
        report.append(f"`thin` (stays JPEG in any case): {thin_bytes / 2**20 / hours:.1f} MiB/h.\n")
        ocr = a.ocr is not None
        report.append("| | MiB/h | x smaller than today | SSIM | PSNR | encode ms/pic | decode ms/pic | worst seek ms | key KiB | delta KiB (median) |"
                      + (" OCR words |" if ocr else ""))
        report.append("|---|---|---|---|---|---|---|---|---|---|" + ("---|" if ocr else ""))
        for t in table:
            f = lambda v, fmt: "" if v is None else format(v, fmt)
            seek = t["dec_ms"] * GOP if t.get("dec_ms") is not None else None
            report.append(f"| {t['name']}{' (' + t['note'] + ')' if t.get('note') else ''} | {t['mib_hour']:.1f} | "
                          f"{f(t['vs_today'], '.1f')} | {f(t['ssim'], '.4f')} | {f(t['psnr'], '.1f')} | "
                          f"{f(t['enc_ms'], '.0f')} | {f(t['dec_ms'], '.1f')} | {f(seek, '.0f')} | "
                          f"{f(t['key_kib'], '.0f')} | {f(t['delta_kib'], '.1f')} |"
                          + (f" {f(t.get('ocr'), '.1%')} |" if ocr else ""))

    report.append("\nSSIM/PSNR: against the lossless capture, every picture; for JPEG + dedup the one stored is "
                  "compared, not what the viewer would show in its place. Encode time excludes reading the PNG. "
                  "Worst seek: decoding a whole GOP. OCR words: share of the words (3+ letters) read on the "
                  "original that are also read on the decoded picture.")
    text = "\n".join(report)
    open(os.path.join(work, "results.md"), "w").write(text + "\n")
    json.dump(results, open(os.path.join(work, "results.json"), "w"), indent=1)
    print(text)


def ocr_compare(a, work, output, src, n, table):
    """OCR on a few pictures, original against each decoded version."""
    step = max(1, n // a.ocr_samples)
    picks = list(range(0, n, step))[: a.ocr_samples]
    truth = words(a.ocr, [os.path.join(src, f"{i:06d}.png") for i in picks])
    # The OCR example reads PNG only.
    jpg = os.path.join(work, f"ocr-jpg-{output}")
    shutil.rmtree(jpg, ignore_errors=True)
    os.makedirs(jpg)
    for i in picks:
        ffmpeg(["-i", os.path.join(work, f"jpg-{output}", f"{i:06d}.jpg"), os.path.join(jpg, f"{i:06d}.png")])
    jpeg_recall = recall(words(a.ocr, [os.path.join(jpg, f"{i:06d}.png") for i in picks]), truth)
    for t in table:
        if t["name"].startswith("JPEG"):
            t["ocr"] = jpeg_recall
        elif t.get("file"):
            out = os.path.join(work, "ocr-" + os.path.basename(t["file"]))
            shutil.rmtree(out, ignore_errors=True)
            os.makedirs(out)
            sel = "+".join(f"eq(n\\,{i})" for i in picks)
            ffmpeg(["-i", t["file"], "-vf", f"select='{sel}'", "-fps_mode", "passthrough",
                    os.path.join(out, "%06d.png")])
            got = sorted(os.listdir(out))
            t["ocr"] = recall(words(a.ocr, [os.path.join(out, g) for g in got]), truth)


def cpu_name():
    try:
        for line in open("/proc/cpuinfo"):
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return "?"


if __name__ == "__main__":
    main()
