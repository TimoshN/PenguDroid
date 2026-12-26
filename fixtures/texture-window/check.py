#!/usr/bin/env python3
"""Check one launch of the synthetic TextureView EGL producer fixture."""
import argparse
import re
from pathlib import Path


def check(log):
    for sink in ('small', 'full'):
        sizes = re.findall(rf'texture-probe {sink} size=(\d+x\d+) expected=(\d+x\d+)', log)
        frames = re.findall(rf'texture-probe {sink} swaps=(\d+) updates=(\d+) red=(\d+) green=(\d+)', log)
        if len(sizes) != 1 or sizes[0][0] != sizes[0][1] or len(frames) != 1:
            raise ValueError(f'{sink}: missing, duplicate or incorrectly sized EGL window')
        swaps, updates, red, green = map(int, frames[0])
        # TextureView can coalesce swaps, but both colors must reach the consumer.
        if swaps != 12 or updates < 2 or not red or not green:
            raise ValueError(f'{sink}: {swaps} swaps, {updates} updates, red={red} green={green}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('log', type=Path)
    check(parser.parse_args().log.read_text(errors='replace'))
    print('TextureView: both sizes passed')
