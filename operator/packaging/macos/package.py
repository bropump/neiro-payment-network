#!/usr/bin/env python3
"""Bundle an existing, checksummed NPN arm64 release for local use on macOS."""
import argparse
import hashlib
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess as sp
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ARCHIVE = 'npn-aarch64-apple-darwin.tar.gz'
APP = 'NPN Kora.app'


def digest(file):
    sha = hashlib.sha256()
    for chunk in iter(lambda: file.read(65536), b''):
        sha.update(chunk)
    return sha.hexdigest()


def extract(release, dest):
    sums = (release / 'SHA256SUMS.txt').read_text()
    expected = re.findall(r'^([0-9a-f]{64}) +\*?' + re.escape(ARCHIVE) + r'$', sums, re.M)
    with (release / ARCHIVE).open('rb') as f:
        if [digest(f)] != expected:
            raise SystemExit('Missing, duplicate or mismatched release checksum')
        f.seek(0)
        with tarfile.open(fileobj=f, mode='r:gz') as archive:
            items = archive.getmembers()
            if len(items) != 1 or items[0].name != 'npn' or not items[0].isfile():
                raise SystemExit('Expected one regular npn file')
            with dest.open('xb') as out:
                shutil.copyfileobj(archive.extractfile(items[0]), out)
    dest.chmod(0o755)
    sp.run(['codesign', '--verify', '--strict', dest], check=True)
    sp.run(['lipo', dest, '-verify_arch', 'arm64'], check=True)


def package(release, version, output):
    output = output.resolve()
    with tempfile.TemporaryDirectory(prefix='npn-build-', dir=output.parent) as stage:
        base = Path(stage)
        contents = base / APP / 'Contents'
        mac = contents / 'MacOS'
        mac.mkdir(parents=True)
        extract(release, mac / 'npn')
        resources = contents / 'Resources'
        resources.mkdir()
        icons = base / 'Npn.iconset'
        icons.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale, suffix in ((1, ''), (2, '@2x')):
                px = str(size * scale)
                dest = icons / f'icon_{size}x{size}{suffix}.png'
                sp.run(['sips', '-z', px, px, HERE / 'coin.png', '--out', dest],
                       check=True, stdout=sp.DEVNULL)
        sp.run(['iconutil', '-c', 'icns', icons, '-o', resources / 'Npn.icns'], check=True)
        with (contents / 'Info.plist').open('wb') as f:
            plistlib.dump(dict(CFBundleName='NPN Kora', CFBundleIdentifier='app.neiropay.npn-terminal',
                               CFBundleVersion=version, CFBundleShortVersionString=version,
                               CFBundlePackageType='APPL', CFBundleIconFile='Npn.icns',
                               CFBundleExecutable='launcher', LSUIElement=True,
                               LSMinimumSystemVersion='11.0'), f)
        sp.run(['clang', '-arch', 'arm64', '-mmacosx-version-min=11.0', '-Os', '-Wall',
                '-Wextra', '-Werror', HERE / 'launcher.c', '-o', mac / 'launcher'], check=True)
        sp.run(['codesign', '-f', '-s', '-', '--timestamp=none', base / APP], check=True)
        sp.run(['codesign', '--verify', '--strict', '--deep', base / APP], check=True)
        # ZIP in fixed path order, retaining executable bits. Exclude Finder metadata.
        files = sorted(p.relative_to(base) for p in (base / APP).rglob('*') if p.is_file())
        for path in files:
            os.utime(base / path, (946684800, 946684800))
        sp.run(['zip', '-q', '-X', 'bundle.zip', *files], cwd=base,
               env={'PATH': '/usr/bin:/bin', 'TZ': 'UTC'}, check=True)
        os.replace(base / 'bundle.zip', output)
    with output.open('rb') as f:
        print(digest(f), output)


if __name__ == '__main__':
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('release', type=Path, help='Directory containing the tar.gz and SHA256SUMS.txt')
    args.add_argument('version', help='Release version, e.g. 0.10.3')
    args.add_argument('output', type=Path, help='Destination .zip file')
    options = args.parse_args()
    if not re.fullmatch(r'\d+\.\d+\.\d+', options.version) or options.output.suffix != '.zip':
        args.error('Expected version X.Y.Z and an output path ending in .zip')
    package(options.release, options.version, options.output)
