#!/usr/bin/env python3
"""How often frames were really drawn, over time.

Reads a PenguDroid frame capture (`PENGUDROID_FRAME_CAPTURE`, timing-only or
with pixels) and, with `--log`, the launch log of the same run
(`PENGUDROID_TRACE_INPUT_TIMING=1`):

* the time of every `eglSwapBuffers` — from the log's
  `[gleshim:capture] frame N at T ms` lines when present, else `frames.txt`;
* the touch events, to tell an idle period from a drag and the fling after it.

    tools/frame-rate-chart.py DIR [--log LAUNCHLOG] [--html OUT]

prints a table per period (frames, frames per second, median and worst gap
between frames, frames that came more than one and more than two refreshes
late) and writes an HTML page with the frame intervals and the rolling frame
rate over time.
"""
import argparse
import os
import re
import statistics
import sys

REFRESH_MS = 16.98  # the compositor's vsync interval on the Dialog-S
FLING_MS = 1500.0  # counted after the finger lifts


def frames_from_log(path):
    pattern = re.compile(r"\[gleshim:capture\] frame (\d+) at (\d+) ms")
    frames = []
    with open(path, errors="replace") as stream:
        for line in stream:
            match = pattern.search(line)
            if match:
                frames.append((int(match.group(1)), int(match.group(2))))
    return frames


def frames_from_index(path):
    frames = []
    try:
        stream = open(path)
    except OSError:
        return frames
    with stream:
        for line in stream:
            fields = line.split()
            if line.startswith("#") or len(fields) < 3:
                continue
            frames.append((int(fields[0]), int(fields[2])))
    return frames


def touches_from_log(path):
    pattern = re.compile(
        r"input: ts=(\d+) touch (Down|Move|Up) \{ id: \d+, x: ([\d.]+), y: ([\d.]+) \}"
    )
    events = []
    if not path:
        return events
    with open(path, errors="replace") as stream:
        for line in stream:
            match = pattern.search(line)
            if match:
                events.append((int(match.group(1)), match.group(2), float(match.group(4))))
    return events


def periods(frames, touches, fling_ms=FLING_MS):
    """Name the stretches of the capture: idle until a Down, drag to its Up,
    fling for `fling_ms` after the Up, then idle again."""
    marks = []
    down = None
    for ts, kind, _ in touches:
        if kind == "Down":
            down = ts
        elif kind == "Up" and down is not None:
            marks.append((down, "drag"))
            marks.append((ts, "fling"))
            marks.append((ts + fling_ms, "idle"))
            down = None
    # (from this time on, the period is called so); before the first mark it is idle.
    marks.sort()
    return marks


def name_at(marks, ts):
    name = "idle"
    for since, kind in marks:
        if ts >= since:
            name = kind
    return name


def summarise(frames, marks):
    rows = {}
    for position in range(1, len(frames)):
        gap = frames[position][1] - frames[position - 1][1]
        name = name_at(marks, frames[position][1])
        rows.setdefault(name, []).append(gap)
    order = []
    for name in ("idle", "drag", "fling"):
        gaps = rows.get(name)
        if not gaps:
            continue
        total = sum(gaps)
        order.append(
            {
                "period": name,
                "frames": len(gaps),
                "seconds": total / 1000.0,
                "fps": len(gaps) / (total / 1000.0) if total else 0.0,
                "median": statistics.median(gaps),
                "p95": sorted(gaps)[int(len(gaps) * 0.95) - 1 if len(gaps) > 1 else 0],
                "max": max(gaps),
                "late1": sum(1 for g in gaps if g > 1.5 * REFRESH_MS),
                "late2": sum(1 for g in gaps if g > 2.5 * REFRESH_MS),
            }
        )
    return order


def rolling(frames, window_ms=1000.0, step_ms=250.0):
    """Frames per second over a moving window."""
    times = [t for _, t in frames]
    out = []
    start = times[0]
    end = times[-1]
    at = start
    lo = 0
    hi = 0
    while at + window_ms <= end + step_ms:
        while lo < len(times) and times[lo] < at:
            lo += 1
        while hi < len(times) and times[hi] < at + window_ms:
            hi += 1
        span = min(window_ms, end - at)
        out.append((at + window_ms / 2, 1000.0 * (hi - lo) / span if span > 0 else 0.0))
        at += step_ms
    return out


def esc(text):
    return str(text).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def chart_intervals(frames, marks, touches, height=260):
    width = 1000
    t0, t1 = frames[0][1], frames[-1][1]
    span = max(1, t1 - t0)
    top = 80.0  # ms; anything longer is clipped and drawn in the stall colour

    def x(ts):
        return 2 + (ts - t0) / span * (width - 4)

    def y(ms):
        return height - 18 - min(ms, top) / top * (height - 28)

    parts = [
        f'<svg viewBox="0 0 {width} {height}" width="100%" height="{height}" preserveAspectRatio="none" '
        'style="display:block;font-family:var(--font-mono);font-size:10px">',
    ]
    for since, kind in marks:
        parts.append(
            f'<rect x="{x(since):.1f}" y="10" width="{max(0.0, x(t1) - x(since)):.1f}" height="{height - 28}" '
            f'fill="var(--chart-2)" opacity="0.10"><title>{esc(kind)}</title></rect>'
        )
    for ts, kind, _ in touches:
        if kind == "Down":
            parts.append(f'<line x1="{x(ts):.1f}" x2="{x(ts):.1f}" y1="10" y2="{height - 18}" stroke="var(--foreground)" stroke-opacity="0.6" stroke-dasharray="3 3"/>')
    for ms, label in ((REFRESH_MS, "1 refresh"), (2 * REFRESH_MS, "2"), (50, "50 ms"), (top, "")):
        parts.append(f'<line x1="0" x2="{width}" y1="{y(ms):.1f}" y2="{y(ms):.1f}" stroke="var(--border)" stroke-dasharray="2 4"/>')
        if label:
            parts.append(f'<text x="4" y="{y(ms) - 2:.1f}" fill="var(--muted-foreground)">{label}</text>')
    for position in range(1, len(frames)):
        gap = frames[position][1] - frames[position - 1][1]
        colour = "var(--chart-1)" if gap <= 1.5 * REFRESH_MS else "var(--warning)" if gap <= 50 else "var(--destructive)"
        yy = y(gap)
        parts.append(f'<rect x="{x(frames[position][1]) - 0.6:.1f}" y="{yy:.1f}" width="1.2" height="{height - 18 - yy:.1f}" fill="{colour}"/>')
    second = 0
    while t0 + second * 1000 <= t1:
        parts.append(f'<text x="{x(t0 + second * 1000):.1f}" y="{height - 4}" fill="var(--muted-foreground)">{second}s</text>')
        second += 1
    parts.append("</svg>")
    return "".join(parts)


def chart_rate(points, height=160, series=None):
    width = 1000
    if not points:
        return ""
    t0, t1 = points[0][0], points[-1][0]
    span = max(1, t1 - t0)
    top = 70.0

    def x(ts):
        return 2 + (ts - t0) / span * (width - 4)

    def y(fps):
        return height - 18 - min(fps, top) / top * (height - 28)

    parts = [
        f'<svg viewBox="0 0 {width} {height}" width="100%" height="{height}" preserveAspectRatio="none" '
        'style="display:block;font-family:var(--font-mono);font-size:10px">'
    ]
    for fps in (30, 60):
        parts.append(f'<line x1="0" x2="{width}" y1="{y(fps):.1f}" y2="{y(fps):.1f}" stroke="var(--border)" stroke-dasharray="2 4"/>')
        parts.append(f'<text x="4" y="{y(fps) - 2:.1f}" fill="var(--muted-foreground)">{fps}/с</text>')
    for index, (name, values, colour) in enumerate(series or []):
        path = " ".join(
            f'{"M" if n == 0 else "L"}{x(ts):.1f},{y(fps):.1f}' for n, (ts, fps) in enumerate(values)
        )
        parts.append(f'<path d="{path}" fill="none" stroke="{colour}" stroke-width="1.6"><title>{esc(name)}</title></path>')
    second = 0
    while t0 + second * 1000 <= t1:
        parts.append(f'<text x="{x(t0 + second * 1000):.1f}" y="{height - 4}" fill="var(--muted-foreground)">{second}s</text>')
        second += 1
    parts.append("</svg>")
    return "".join(parts)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory")
    parser.add_argument("--log", help="launch log of the same run")
    parser.add_argument("--html", help="write the charts to this file (default DIR/rate.html)")
    parser.add_argument("--fling-ms", type=float, default=FLING_MS)
    args = parser.parse_args()

    root = os.path.abspath(args.directory)
    frames = frames_from_log(args.log) if args.log else []
    if not frames:
        frames = frames_from_index(os.path.join(root, "frames.txt"))
    if len(frames) < 2:
        sys.exit("no frames: capture with PENGUDROID_FRAME_CAPTURE (SCALE=0 for timing only)")
    touches = touches_from_log(args.log)
    marks = periods(frames, touches, args.fling_ms)
    rows = summarise(frames, marks)
    rate = rolling(frames)

    total = (frames[-1][1] - frames[0][1]) / 1000.0
    print(f"{len(frames)} frames over {total:.1f} s: {(len(frames) - 1) / total:.1f} per second")
    print(f"{'period':6} {'frames':>6} {'seconds':>7} {'fps':>6} {'median':>7} {'p95':>6} {'max':>6} {'>1.5r':>5} {'>2.5r':>5}")
    for row in rows:
        print(
            f"{row['period']:6} {row['frames']:6d} {row['seconds']:7.2f} {row['fps']:6.1f} "
            f"{row['median']:7.1f} {row['p95']:6.1f} {row['max']:6.0f} {row['late1']:5d} {row['late2']:5d}"
        )
    gaps = [frames[i][1] - frames[i - 1][1] for i in range(1, len(frames))]
    print("gaps over 1.5 refreshes: frames that arrived more than one refresh late; "
          "over 2.5: more than two refreshes late (a visible hitch)")

    html = args.html or os.path.join(root, "rate.html")
    rows_html = "".join(
        f"<tr><td>{r['period']}</td><td>{r['frames']}</td><td>{r['seconds']:.2f}</td><td>{r['fps']:.1f}</td>"
        f"<td>{r['median']:.1f}</td><td>{r['p95']:.1f}</td><td>{r['max']:.0f}</td>"
        f"<td>{r['late1']}</td><td>{r['late2']}</td></tr>"
        for r in rows
    )
    page = f"""<div>
<p>{len(frames)} кадров за {total:.1f} с — {(len(frames) - 1) / total:.1f} в секунду. Каждый столбец — интервал до предыдущего кадра (обрезан сверху на 80 мс): синий — в пределах полутора обновлений экрана, жёлтый — опоздал на одно-два обновления, красный — дольше 50 мс. Пунктир — касание экрана; серые полосы — перетаскивание пальцем и следующая за ним инерция.</p>
{chart_intervals(frames, marks, touches)}
<p>Частота в скользящем окне 1 с.</p>
{chart_rate(rate, series=[("все кадры", rate, "var(--chart-1)")])}
<table style="border-collapse:collapse;margin-top:8px">
<tr><th style="text-align:left;padding:0 12px 0 0">период</th><th>кадры</th><th>с</th><th>кадров/с</th><th>медиана, мс</th><th>p95, мс</th><th>макс, мс</th><th>&gt;1.5 обн.</th><th>&gt;2.5 обн.</th></tr>
{rows_html}</table>
</div>"""
    with open(html, "w") as out:
        out.write(page)
    print(html)


if __name__ == "__main__":
    main()
