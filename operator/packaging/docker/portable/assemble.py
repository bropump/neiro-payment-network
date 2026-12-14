#!/usr/bin/env python3
"""Build a deterministic operator ZIP. Never build or redistribute a Docker image."""
import argparse
import hashlib
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parent
VERSION = '0.11.0'
NOTICES = ('DOCKER-NOTICES.txt', 'third-party/RUST-NOTICES.txt',
           'third-party/RUST-STANDARD-LIBRARY.txt', 'third-party/option-ext-0.2.0.crate')


def read(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f'Expected a regular file: {path.name}')
    return path.read_bytes()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def check_elf(data, arch):
    if (data[:6] != b'\x7fELF\x02\x01' or len(data)<64 or
            struct.unpack_from('<H', data, 16)[0] not in (2, 3) or
            struct.unpack_from('<H', data, 18)[0] != {'arm64':183,'amd64':62}[arch]):
        raise ValueError(f'Expected a Linux {arch} ELF executable')
    off=struct.unpack_from('<Q',data,40)[0]
    size,n,idx=struct.unpack_from('<HHH',data,58)
    if not off or size!=64 or not 0<idx<n or off+n*size>len(data):
        raise ValueError('Missing or invalid ELF section table')
    names=struct.unpack_from('<Q',data,off+idx*size+24)[0]
    for i in range(n):
        pos,kind=struct.unpack_from('<II',data,off+i*size)
        if kind==2 or data.startswith((b'.debug_', b'.zdebug_'), names+pos):
            return False
    return True


def stripped(source, arch):
    binary=read(source)
    if not check_elf(binary,arch):
        strip=shutil.which('llvm-strip') or '/opt/homebrew/opt/llvm/bin/llvm-strip'
        with tempfile.TemporaryDirectory() as work:
            tmp=Path(work)/'npn'
            tmp.write_bytes(binary)
            subprocess.run([strip,'--strip-all',tmp],check=True)
            binary=tmp.read_bytes()
        if not check_elf(binary,arch):
            raise ValueError('Debug sections remain after stripping')
    return binary


def assemble(arch, binary, output):
    bundle=f'NPN-Kora-Docker-{VERSION}-linux-{arch}'
    runtime={name:read(ROOT/name) for name in ('Dockerfile','entrypoint.sh','kora-redis.conf')}
    runtime['npn']=stripped(binary,arch)
    stages='\n'.join(f'stage {name} {sha(data)}' for name,data in runtime.items())
    script=read(ROOT/'Start.command.in').decode().replace('@VERSION@',VERSION).replace('@ARCH@',arch).replace('@STAGE@',stages)
    subprocess.run(['sh','-n'],input=script.encode(),check=True)
    files={'Start.command':script.encode(),'README.txt':read(ROOT/'README.txt')}
    files.update({name:read(ROOT.parent/name) for name in NOTICES})
    files.update({'runtime/'+name:data for name,data in runtime.items()})
    output.mkdir(exist_ok=True,parents=True)
    dest=output/(bundle+'.zip')
    if dest.exists():
        raise FileExistsError(f'Choose a new folder. Already exists: {dest}')
    with tempfile.TemporaryDirectory(dir=output) as temp:
        path=Path(temp)/dest.name
        with zipfile.ZipFile(path,'x',compression=zipfile.ZIP_DEFLATED) as z:
            for name,data in files.items():
                entry=zipfile.ZipInfo(bundle+'/'+name, (2026,12,13,0,0,0))
                entry.create_system=3
                mode=0o755 if name=='Start.command' else 0o644
                entry.external_attr=(stat.S_IFREG|mode)<<16
                z.writestr(entry,data,compress_type=zipfile.ZIP_DEFLATED,compresslevel=6)
        with zipfile.ZipFile(path) as z:
            assert len(z.infolist())==len(files)
            for name,data in files.items():
                if z.read(bundle+'/'+name)!=data:raise ValueError(name)
        path.rename(dest)
    print(f'{sha(runtime["npn"])}  runtime/npn')
    print(f'{sha(dest.read_bytes())}  {dest}')


if __name__=='__main__':
    args=argparse.ArgumentParser(description=__doc__)
    args.add_argument('arch',choices=('arm64','amd64'))
    args.add_argument('binary',type=Path)
    args.add_argument('output',type=Path)
    opts=args.parse_args()
    assemble(opts.arch,opts.binary,opts.output)
