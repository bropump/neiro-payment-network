"""Run arm64 launcher in an explicit local Docker QA context. No operator credentials."""
import os, pty, select, subprocess as sp, sys, tempfile, time, uuid, zipfile
from pathlib import Path

here=Path(__file__).resolve().parent
ctx=sys.argv[1]
env=dict(os.environ, DOCKER_CONTEXT=ctx, NPN_FAKE_SECRET='private-placeholder',
         HTTP_PROXY='http://127.0.0.1:9', HTTPS_PROXY='http://127.0.0.1:9')
name='npn-portable-qa-'+uuid.uuid4().hex
volume=name+'-home'

def docker(*args, **kwargs):
    return sp.check_output(['docker','--context',ctx,*args],**kwargs).strip()

def launch():
    master,slave=pty.openpty()
    process=sp.Popen(['/bin/sh',str(script)],env=env,stdin=slave,stdout=slave,stderr=slave)
    os.close(slave)
    return process,master

def expect(proc,text,timeout=60):
    process,fd=proc
    end=time.monotonic()+timeout
    out=b''
    while text.encode() not in out:
        if not select.select([fd],[],[],max(0,end-time.monotonic()))[0]:break
        try:data=os.read(fd,4096)
        except OSError:break
        if not data:break
        out+=data
    assert text.encode() in out,out.decode(errors='replace')
    return out

def done(proc,expected=0):
    p,fd=proc
    try:
        code=p.wait(timeout=12)
        if code!=expected:
            try:extra=os.read(fd,4096)
            except OSError:extra=b''
            raise AssertionError((code,expected,extra))
    finally:
        if p.poll() is None:p.terminate()
        os.close(fd)

def reject(text):
    p=launch()
    expect(p,text)
    done(p,1)

assert docker('context','inspect',ctx,'--format','{{.Endpoints.docker.Host}}').startswith(b'unix:///')
assert docker('info','--format','{{.OSType}}/{{.Architecture}}') in [b'linux/arm64',b'linux/aarch64']
try:
    with tempfile.TemporaryDirectory(prefix='npn fixture ') as tmp:
        tmp=Path(tmp)
        # A tiny Linux program that only checks storage and environment.
        binary=tmp/'fixture'
        binary.write_bytes(docker('run','--rm','--pull=never','--network','none','--read-only',
             '--tmpfs','/tmp:rw,nosuid,nodev,size=16m','-i','rust:1.98-slim-bookworm','sh','-c',
             'cc -x c -o /tmp/npn - && cat /tmp/npn',input=(here/'fixture.c').read_bytes()))
        sp.run([sys.executable,here/'assemble.py','arm64',binary,tmp],check=True)
        bundle,=tmp.glob('*.zip')
        # Preserve unix modes from the actual archive.
        sp.run(['unzip','-q',bundle,'-d',tmp],check=True)
        script,=tmp.glob('*/Start.command')
        assert os.access(script,os.X_OK)
        script.write_text(script.read_text().replace('\nname=npn-operator\n','\nname='+name+'\n')
                          .replace('\nvolume=npn-operator-home\n','\nvolume='+volume+'\n'))
        env['HOME']=str(tmp)
        env.pop('DOCKER_CONTEXT', None)
        env['DOCKER_HOST']=docker('context','inspect',ctx,'--format','{{.Endpoints.docker.Host}}').decode()
        runtime=script.parent/'runtime'
        (runtime/'.env').write_text('NPN_FAKE_SECRET=should-never-be-sent\n')
        (runtime/'.dockerignore').write_text('*\n')
        for filename in ['Dockerfile','npn','kora-redis.conf','entrypoint.sh']:
            file=runtime/filename
            data=file.read_bytes()
            file.write_bytes(data+b'changed')
            reject(filename+' failed its integrity check')
            file.write_bytes(data)
        source=runtime/'npn'
        source.rename(tmp/'other')
        source.symlink_to(tmp/'other')
        reject('Missing or linked npn')
        source.unlink()
        (tmp/'other').rename(source)
        print('Rejected all four changed inputs and a symlink.')
        p=launch()
        log=expect(p,'Fixture ready')
        assert b'New profile' in log
        ident=docker('container','inspect','--format','{{.Image}}',name).decode()
        assert ident.startswith('sha256:') and len(ident)==71
        assert docker('exec',name,'redis-cli','PING').startswith(b'NOAUTH')
        for answer in [b'\n',b'reconnect\n']:
            print('second',answer);second=launch()
            expect(second,'Type reconnect')
            os.write(second[1],answer)
            if answer.startswith(b'r'):
                expect(second,'Reconnecting.')
                time.sleep(1)
                os.write(second[1],b'\x10\x11')
            done(second)
            assert docker('container','inspect','--format','{{.State.Status}}',name)==b'running'
        os.write(p[1],b'q\n')
        expect(p,'Clean exit')
        done(p)
        print('Real Docker build, strict environment, private context, Redis auth, reconnect and detach passed.')
        start=time.monotonic()
        p=launch()
        log=expect(p,'Fixture ready')
        assert b'Recovered profile' in log
        os.write(p[1],b'q\n')
        expect(p,'Clean exit')
        done(p)
        print(f'Restart with persistent volume passed in {time.monotonic()-start:.2f}s.')
        docker('run','-d','--pull=never','--name',name,'--network','none','--read-only',
               '--cap-drop=ALL','--entrypoint','/bin/sleep',ident,'30')
        reject("isn't this launcher's interactive operator")
        docker('stop','-t','1',name)
        reject('An inactive container')
        print('Foreign and inactive name collisions rejected.')
        docker('volume','rm',volume)
        reject('is missing')
        assert volume not in docker('volume','ls','-q').decode().splitlines()
        docker('volume','create',volume)
        reject('has changed')
        print('Missing and recreated wallet volumes rejected.')
finally:
    for args in [('rm','-f',name),('volume','rm',volume)]:
        sp.run(['docker','--context',ctx,*args],stdout=sp.DEVNULL,stderr=sp.DEVNULL)
