#!/usr/bin/env python3
"""Report first-frame timings from one launch per input (UI + Android logs).

Pass just the new lines since launch, not entire append-only logs. Inputs may
be prefiltered to 'startup qt:', 'pengudroid launch stage:' and 'pengudroid
startup detail:'. Never echo arbitrary log lines or user-supplied stage names.
"""
import argparse
import re
from pathlib import Path
from statistics import median


STAGE = re.compile(r'pengudroid launch stage: (\d+)/25 [A-Z0-9 ._/-]+ \(at (\d+) ms\)')
ATTACH = re.compile(r'pengudroid startup detail: activity.make_visible_and_attach took \d+ ms '
                    r'\(at (\d+) ms, mono_ms=(\d+)\)')
NAMES = ('locate', 'broker', 'window', 'ART helper', 'libart', 'JNI', 'VM options',
         'create VM', 'runtime natives', 'HWUI natives', 'audio JNI', 'looper',
         'activity thread', 'handler', 'manifest', 'app data', 'native libs',
         'providers', 'services', 'app info', 'class loader', 'bind', 'activity class',
         'create activity', 'start/resume to attach')


def timings(log):
    def one(pattern):
        matches = re.findall(pattern, log)
        if len(matches) != 1:
            raise ValueError('expected one complete launch per file')
        return matches[0]

    stages = [(int(n), int(t)) for n, t in STAGE.findall(log)]
    if [n for n, _ in stages] != list(range(1, 26)):
        raise ValueError('missing, duplicate or out-of-order Android launch stages')
    attached, mono = map(int, one(ATTACH))
    origin = mono - attached
    swap = int(one(r'startup qt: first guest root swap mono_us=(\d+)')) / 1000
    marks = [t for _, t in stages] + [attached]
    if marks != sorted(marks) or swap < mono:
        raise ValueError('inconsistent Android and Qt timestamps')
    result = {}
    if 'startup qt: main mono_ms=' in log:
        main = int(one(r'startup qt: main mono_ms=(\d+)'))
        spawn = int(one(r'startup qt: spawn guest mono_ms=(\d+)'))
        if not main <= spawn <= origin:
            raise ValueError('inconsistent host and guest timestamps')
        result['Qt main -> spawn'] = spawn - main
        result['spawn -> Android timer'] = origin - spawn
        result['Qt main -> swap (total)'] = swap - main
        if 'startup qt: window ready at ' in log:
            qml = main + int(one(r'startup qt: QML loaded at (\d+) ms'))
            ready = main + int(one(r'startup qt: window ready at (\d+) ms'))
            duration, end = map(int, one(r'pengudroid startup detail: art\.create_java_vm '
                                         r'took (\d+) ms \(at \d+ ms, mono_ms=(\d+)\)'))
            start = end - duration
            if not (spawn <= qml <= ready <= swap and origin <= start <= end <= mono):
                raise ValueError('inconsistent early VM and window timestamps')
            # Measure only the portion of JNI_CreateJavaVM before each
            # milestone. Stage 8 also contains the wait for the UI.
            result['  VM before QML ready'] = max(0, min(qml, end) - start)
            result['  VM before window ready'] = max(0, min(ready, end) - start)
    result['Android timer -> swap (total)'] = swap - origin
    for i, name in enumerate(NAMES):
        result[f'{i+1:02} {name}'] = marks[i+1] - marks[i]
    result['attach -> swap'] = swap - mono
    # Substages can overlap. Don't add these to the launch time.
    if 'startup qt: daemon requested at ' in log:
        requested = int(one(r'startup qt: daemon requested at (\d+) ms'))
        loaded = int(one(r'startup qt: QML loaded at (\d+) ms'))
        connected = int(one(r'startup qt: daemon connected at (\d+) ms'))
        if not requested <= loaded <= connected:
            raise ValueError('inconsistent daemon and QML timestamps')
        result['  daemon request -> QML ready'] = loaded - requested
        result['  QML ready -> daemon link'] = connected - loaded
    if 'startup qt: camera inventory took ' in log:
        work, wait = one(r'startup qt: camera inventory took (\d+) ms, waited (\d+) ms')
        result['  camera inventory (parallel)'] = int(work)
        result['  camera wait'] = int(wait)
    for key in ('art.prepare_system_assets', 'art.wait_system_assets', 'art.resolve_dex_and_aot',
                'art.create_java_vm', 'qt.await_window', 'apk.analyze', 'apk.wait_analysis',
                'android.verify_app_signature', 'android.wait_app_signature', 'android.install_class_loader',
                'android.handle_bind_application', 'activity.on_resume'):
        pattern = r'pengudroid startup detail: ' + re.escape(key) + r' took (\d+) ms'
        if match := re.search(pattern, log):
            result['  ' + key] = int(match[1])
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('logs', type=Path, nargs='+')
    args = parser.parse_args()
    runs = []
    for i, path in enumerate(args.logs, 1):
        try:
            runs.append(timings(path.read_text(errors='replace')))
        except ValueError as exc:
            parser.error(f'run {i}: {exc}')
    print(f'{"Time (ms)":34} {"median":>9} {"min":>9} {"max":>9}')
    for key in runs[0]:
        if all(key in run for run in runs):
            values = [run[key] for run in runs]
            print(f'{key:34} {median(values):9.1f} {min(values):9.1f} {max(values):9.1f}')


if __name__ == '__main__':
    main()
