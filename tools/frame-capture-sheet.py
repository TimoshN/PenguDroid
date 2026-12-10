#!/usr/bin/env python3
"""Turn a PenguDroid frame capture into images and a video.

`PENGUDROID_FRAME_CAPTURE=<dir>` (crates/pengudroid-gleshim/src/capture.rs)
writes `<dir>/frames.rgba` — every frame RenderThread presented, RGBA and
bottom-up — and `<dir>/frames.txt` with each frame's number and its time since
the first captured frame.

    tools/frame-capture-sheet.py DIR [--columns N] [--tile W]

produces
    DIR/png/frame-NNN.png      every frame, the right way up
    DIR/sheet.png              contact sheet: frame number, time since the
                               previous frame, share of pixels that differ
                               from the previous frame
    DIR/frames.mp4             the frames at their real pacing (ffmpeg)
"""
import argparse
import os
import subprocess
import sys

from PIL import Image, ImageChops, ImageDraw


def read_index(path):
    width = height = None
    limit = None
    frames = []
    with open(path) as stream:
        for line in stream:
            line = line.strip()
            if line.startswith("# PenguDroid frame capture:"):
                size = line.split("capture:")[1].split("RGBA")[0].strip().split()[0]
                width, height = (int(value) for value in size.lower().split("x"))
                limit = int(line.split("frames at most")[0].split()[-1].rstrip(","))
            elif line and not line.startswith("#"):
                number, nanoseconds = line.split()[:2]
                frames.append((int(number), int(nanoseconds)))
    if width is None or not frames:
        sys.exit(f"{path}: no capture header or no frames")
    return width, height, limit, frames


def read_monotonic(path):
    """ The frames' `CLOCK_MONOTONIC` milliseconds, the input trace's clock."""
    values = []
    with open(path) as stream:
        for line in stream:
            if line.strip() and not line.startswith("#"):
                fields = line.split()
                values.append(int(fields[2]) if len(fields) > 2 else None)
    return values


def read_touches(path):
    """ `input: ts=<ms> touch <Down|Move|Up> { id: N, x: X, y: Y }` lines."""
    import re
    pattern = re.compile(r"input: ts=(\d+) touch (Down|Move|Up) \{ id: \d+, x: ([\d.]+), y: ([\d.]+) \}")
    events = []
    with open(path, errors="replace") as stream:
        for line in stream:
            match = pattern.search(line)
            if match:
                events.append((int(match.group(1)), match.group(2), float(match.group(4))))
    return events


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("directory")
    parser.add_argument("--columns", type=int, default=8)
    parser.add_argument("--tile", type=int, default=180, help="tile width in pixels")
    parser.add_argument("--log", help="the launch log with PENGUDROID_TRACE_INPUT_TIMING=1: "
                        "lists the touch events dispatched between consecutive frames")
    args = parser.parse_args()

    root = os.path.abspath(args.directory)
    width, height, limit, frames = read_index(os.path.join(root, "frames.txt"))
    monotonic = read_monotonic(os.path.join(root, "frames.txt"))
    touches = read_touches(args.log) if args.log else []
    size = width * height * 4
    png_dir = os.path.join(root, "png")
    os.makedirs(png_dir, exist_ok=True)

    images = []
    previous = None
    changes = []
    with open(os.path.join(root, "frames.rgba"), "rb") as raw:
        for number, nanoseconds in frames:
            raw.seek(number * size)
            data = raw.read(size)
            if len(data) < size:
                break
            image = Image.frombytes("RGBA", (width, height), data).transpose(
                Image.Transpose.FLIP_TOP_BOTTOM
            )
            image.save(os.path.join(png_dir, f"frame-{number:03d}.png"))
            if previous is None:
                changes.append(None)
            else:
                # A quarter of the pixels at a quarter of the resolution is
                # enough to tell a new frame from a resubmitted one.
                diff = ImageChops.difference(
                    image.convert("L").resize((width // 4, height // 4)),
                    previous.convert("L").resize((width // 4, height // 4)),
                )
                histogram = diff.histogram()
                changed = sum(histogram[9:])
                changes.append(100.0 * changed / ((width // 4) * (height // 4)))
            previous = image
            images.append((number, image))

    tile_height = round(args.tile * height / width)
    columns = max(1, args.columns)
    rows = (len(images) + columns - 1) // columns
    label_height = 34
    sheet = Image.new("RGB", (columns * (args.tile + 4), rows * (tile_height + label_height + 4)), (24, 24, 28))
    draw = ImageDraw.Draw(sheet)
    for position, (number, image) in enumerate(images):
        x = (position % columns) * (args.tile + 4)
        y = (position // columns) * (tile_height + label_height + 4)
        sheet.paste(image.convert("RGB").resize((args.tile, tile_height)), (x, y))
        gap = None if position == 0 else (frames[position][1] - frames[position - 1][1]) / 1e6
        changed = changes[position]
        text = f"#{number}"
        if gap is not None:
            text += f"  +{gap:.1f} ms"
        draw.text((x + 3, y + tile_height + 3), text, fill=(255, 255, 255))
        if changed is not None:
            colour = (120, 220, 120) if changed >= 0.5 else (255, 120, 120)
            draw.text((x + 3, y + tile_height + 18), f"changed {changed:.2f}% px", fill=colour)
    sheet_path = os.path.join(root, "sheet.png")
    sheet.save(sheet_path)

    # The frames at their real pacing: a concat list carries each duration.
    listing = os.path.join(root, "frames.txt.ffconcat")
    with open(listing, "w") as out:
        out.write("ffconcat version 1.0\n")
        for position, (number, _) in enumerate(frames[: len(images)]):
            duration = (
                (frames[position][1] - frames[position - 1][1]) / 1e9
                if position
                else (frames[1][1] - frames[0][1]) / 1e9
                if len(frames) > 1
                else 1.0 / 60
            )
            out.write(f"file 'png/frame-{number:03d}.png'\n")
            out.write(f"duration {duration:.6f}\n")
        out.write(f"file 'png/frame-{images[-1][0]:03d}.png'\n")
    video = os.path.join(root, "frames.mp4")
    subprocess.run(
        ["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", listing,
         "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-r", "60", "-c:v", "libx264",
         "-pix_fmt", "yuv420p", "-crf", "20", video],
        check=False,
    )
    if touches:
        print("frame  +ms   changed   touch events dispatched since the previous frame")
        for position in range(1, len(images)):
            if position >= len(monotonic):
                break
            between = [t for t in touches if monotonic[position - 1] < t[0] <= monotonic[position]]
            kinds = ", ".join(f"{kind} y={y:.0f}" for _, kind, y in between) or "-"
            print(f"#{position:<4} {(frames[position][1] - frames[position-1][1]) / 1e6:5.1f}  "
                  f"{changes[position]:6.2f}%   {kinds}")
    total = (frames[len(images) - 1][1] - frames[0][1]) / 1e9
    print(f"{len(images)} frames of {width}x{height} over {total:.2f} s "
          f"({(len(images) - 1) / total if total > 0 else 0:.1f} per second, limit {limit})")
    print(f"frames with < 0.5% changed pixels: "
          f"{sum(1 for c in changes[1:] if c is not None and c < 0.5)} of {len(images) - 1}")
    print(sheet_path)
    print(video if os.path.exists(video) else "(no video: ffmpeg missing or failed)")


if __name__ == "__main__":
    main()
