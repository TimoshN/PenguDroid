"""Conservative native library closure shared by staging and runtime audits."""
from collections import defaultdict
import os
from pathlib import Path
import re
import subprocess
import zipfile


# Deliberately keep even the unobserved plugins. Also retain associated media,
# camera, graphics and image libraries, including dynamically selected backends.
PROTECTED = re.compile(
    r'webview|chrom|angle|httpengine|crashpad|codec|stagefright|media|audio|camera|sound|'
    r'omx|OpenMAX|player|record|stream|midi|drm|extractor|decoder|encoder|speex|openh|vpx|flac|'
    r'aac|mpeg|opus|amr|vorbis|libogg|hevc|dav1|avc|yuv|tinyalsa|OpenSLES|image|jpeg|'
    r'webp|png|jxl|dng|heif|avif|graphics|libEGL|libGLES|vulkan|pengudroid|'
    r'rtp_jni|avservices|headtracking|resourcemanager|webcam|exif|FFTEm|policy-subsystem|'
    r'font|pdf|netd|curl|crypto|bluetooth', re.I)


def literal_names(data):
    # Also look for dlopen names. Overestimating is preferable to missing a plugin.
    for match in re.finditer(rb'\.so\b', data):
        start = match.start()
        while start and data[start - 1] in b'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_@.-+':
            start -= 1
        yield data[start:match.end()].decode('ascii')


def dependencies(files, roots):
    """Transitive DT_NEEDED + literal .so hints. Keep duplicate basenames."""
    names = defaultdict(set)
    for name in files:
        names[Path(name).name].add(name)
    result = {}
    todo = sorted(roots)
    done = set(roots)
    while todo:
        path = todo.pop()
        binary = files[path]
        with binary.open('rb') as f:
            elf = f.read(4) == b'\x7fELF'
        linked, literals = set(), set()
        if elf:
            dynamic = subprocess.check_output(['readelf', '-dW', binary],
                                              env=dict(os.environ, LC_ALL='C'), text=True)
            linked.update(re.findall(r'\(NEEDED\).*?\[(.*?)\]', dynamic))
            literals.update(literal_names(binary.read_bytes()))
        elif binary.suffix in ('.apk', '.jar') and zipfile.is_zipfile(binary):
            with zipfile.ZipFile(binary) as archive:
                for entry in archive.namelist():
                    if re.fullmatch(r'classes\d*\.dex', entry):
                        literals.update(literal_names(archive.read(entry)))
        for lib in sorted(linked | literals):
            for dep in sorted(names.get(lib, set()) - done):
                result[dep] = ('DT_NEEDED:' if lib in linked else 'literal:') + path
                done.add(dep)
                todo.append(dep)
    return result
