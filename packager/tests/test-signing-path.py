#!/usr/bin/env python3
"""Check signer invocation with a Cyrillic RPM directory, without signing keys.

Usage: python3 packager/tests/test-signing-path.py PACKAGER_COMMAND [ARGS...]
"""

import json
from pathlib import Path
import subprocess
import sys
import tempfile


SIGNER = r'''#!/bin/sh
set -eu
[ "${PWD##*/}" = 'Проверка подписи' ]
case "$1" in
    sign)
        [ "$2" = --force ] && [ "$3" = --key ] && [ "$5" = --cert ] || exit 1
        case "$4:$6" in /*:/*) ;; *) exit 1 ;; esac
        [ -f "$4" ] && [ -f "$6" ] || exit 1
        rpm=$7
        ;;
    dump) rpm=$2 ;;
    *) exit 1 ;;
esac
[ "$rpm" = ./fixture.rpm ] && [ -f "$rpm" ]
printf 'mock %s\n' "$1"
'''


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        template = root / 'template'
        signer = template / 'bin/rpmsign-external'
        signer.parent.mkdir(parents=True)
        signer.write_text(SIGNER, encoding='utf-8')
        signer.chmod(0o755)
        keys = template / 'keys'
        keys.mkdir()
        for name in ('regular_key.pem', 'regular_cert.pem'):
            (keys / name).touch()
        rpm = root / 'Проверка подписи/fixture.rpm'
        rpm.parent.mkdir()
        rpm.touch()
        command = sys.argv[1:] + ['--tool', 'sign', '--template', 'template',
                                  '--rpm', str(rpm.relative_to(root))]
        result = json.loads(subprocess.check_output(command, cwd=root))
        assert result == {'event': 'signed', 'output': 'mock sign', 'signature': 'mock dump'}, result
    print('Signing and dump use a relative RPM filename in the Cyrillic directory.')


if __name__ == '__main__':
    main()
