"""ART inputs for Aurora runtime filtering and the Packager compiler."""
from pathlib import Path
import subprocess


def boot_jars(host, runtime):
    # The data-only image has no boot.art. Require the complete resolved class
    # path instead of relying on the overall sysroot verdict.
    result = subprocess.run([host, 'sysroot', runtime], capture_output=True, text=True)
    lines = [line.strip() for line in result.stdout.splitlines()
             if line.strip().startswith('BOOTCLASSPATH=')]
    if len(lines) != 1:
        raise ValueError('could not determine boot class path')
    paths = [Path(p).resolve() for p in lines[0].split('=', 1)[1].split(':')]
    if len(paths) != 52 or len(set(paths)) != 52 or not all(p.is_file() and runtime in p.parents for p in paths):
        raise ValueError('expected 52 packaged Android 17 boot class path jars')
    return paths
