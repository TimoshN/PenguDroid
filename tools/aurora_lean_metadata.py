#!/usr/bin/env python3
"""Consolidate metadata in a private copy of the Packager runtime."""
import json
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


def compat_config(system):
    # Match the partitions read by pengudroid-cli/src/compat.rs. Preserve all
    # rules, including disabled-by-default changes and target SDK thresholds.
    output = system / 'etc/compatconfig/pengudroid.xml'
    partitions = [system, system / 'product', system / 'system_ext']
    partitions.extend((system / 'apex').glob('*'))
    sources = sorted(p for part in partitions for p in part.glob('etc/compatconfig/*.xml')
                     if p != output)
    merged = ET.Element('config')
    for source in sources:
        doc = ET.parse(source).getroot()
        if doc.tag != 'config':
            raise ValueError(f'unexpected compat config: {source}')
        merged.extend(doc)
    return output, sources, ET.tostring(merged, encoding='utf-8', xml_declaration=True)


def stage(runtime):
    manifest = runtime / 'pengudroid-runtime.json'
    data = json.loads(manifest.read_text())
    if data.get('data_only') is not True:
        raise ValueError('expected data-only runtime')
    system = runtime / 'system'
    output, sources, xml = compat_config(system)
    if system / 'etc/compatconfig/framework-platform-compat-config.xml' not in sources:
        raise ValueError('missing Android framework compatibility rules')
    with output.open('xb') as stream:
        stream.write(xml)

    # Retain the original notices verbatim, but pay for a single RPM member.
    hyphen = system / 'usr/hyphen-data'
    licenses = sorted(hyphen.glob('hyph-*.lic.txt'))
    if licenses:
        with (hyphen / 'NOTICE.txt').open('xb') as notice:
            for path in licenses:
                notice.write(path.name.encode() + b'\n' + path.read_bytes() + b'\n\n')
    data['aurora_system_assets'] = True
    manifest.write_text(json.dumps(data, indent=2, sort_keys=True) + '\n')


if __name__ == '__main__':
    stage(Path(sys.argv[1]))
