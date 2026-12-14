#!/usr/bin/env python3
"""Verify a freshly built bundle and cancel at the first-run RPC prompt."""
import os
import plistlib
import pty
import select
import signal
import subprocess as sp
import sys
import tarfile
import tempfile
import time
from pathlib import Path
from package import APP, ARCHIVE, digest


def prompt(launcher, env):
    pid, tty = pty.fork()
    if pid == 0:
        os.chdir(env['HOME'])
        os.execve(launcher, [str(launcher)], env)
    deadline = time.monotonic() + 12
    data = b''
    sent = False
    try:
        while time.monotonic() < deadline:
            if not select.select([tty], [], [], 0.3)[0]:
                continue
            block = os.read(tty, 4096)
            if not block:
                break
            data += block
            if not sent and b'Private RPC URL (hidden)' in data:
                os.write(tty, b'\r')
                sent = True
        else:
            raise TimeoutError('First-run prompt or cancellation timed out')
    finally:
        if os.waitpid(pid, os.WNOHANG)[0] == 0:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(tty)
    if not sent or b'RPC setup canceled' not in data:
        raise RuntimeError('Expected blank input to cancel at the first-run RPC prompt')
    print('First-run RPC prompt and blank-line cancellation verified')


def smoke(release, bundle):
    with tempfile.TemporaryDirectory(prefix="NPN test ' $ ") as temp:
        base = Path(temp)
        app = base / APP
        sp.run(['ditto', '-x', '-k', bundle, base], check=True)
        sp.run(['codesign', '--verify', '--deep', '--strict', '--verbose=2', app], check=True)
        mac = app / 'Contents' / 'MacOS'
        with tarfile.open(release / ARCHIVE) as archive, (mac / 'npn').open('rb') as binary:
            actual = digest(binary)
            if actual != digest(archive.extractfile('npn')):
                raise RuntimeError('Embedded npn differs from release')
            print('Operator SHA256', actual, flush=True)
        with (app / 'Contents' / 'Info.plist').open('rb') as f:
            info = plistlib.load(f)
        home = base / 'clean'
        home.mkdir()
        env = dict(PATH='/usr/bin:/bin', HOME=str(home), TMPDIR=str(home), TERM='xterm-256color',
                   NPN_OPERATOR_DATA_DIR=str(home / 'data'), NPN_OPERATOR_CONFIG_DIR=str(home / 'config'))
        version = sp.check_output([mac / 'npn', '--version'], env=env, cwd=home, text=True)
        if version.strip() != 'npn ' + info['CFBundleVersion']:
            raise RuntimeError('Mismatched operator and app versions')
        print(version.strip())
        prompt(mac / info['CFBundleExecutable'], env)
        files = {str(f.relative_to(home)) for f in home.rglob('*') if f.is_file()}
        if files - {'config/kora.toml', 'data/operator.lock'}:
            raise RuntimeError(f'Unexpected startup files: {files}')
        print('Temporary profile files:', sorted(files))


if __name__ == '__main__':
    smoke(Path(sys.argv[1]), Path(sys.argv[2]))
