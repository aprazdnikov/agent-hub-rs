"""Linux executable replacement on a disposable working profile, without providers."""
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def run(original):
    with tempfile.TemporaryDirectory() as d:
        home = Path(d)
        env = dict(HOME=d, XDG_DATA_HOME=str(home/'data'), XDG_CONFIG_HOME=str(home/'config'),
                   XDG_CACHE_HOME=str(home/'cache'), XDG_RUNTIME_DIR=d, PATH='/usr/bin:/bin',
                   DBUS_SESSION_BUS_ADDRESS='disabled:', LANG='C.UTF-8')
        program = home/'agent-hub'
        shutil.copy2(original, program)
        def command(flag):
            r = subprocess.run([program,flag], cwd=home, env=env, timeout=16, capture_output=True, text=True)
            print(flag,r.returncode,r.stdout.strip(),r.stderr.strip(),flush=True)
            r.check_returncode()
            return r.stdout.strip()
        pid = int(command('--start-service'))
        try:
            shutil.copy2(original,home/'new')
            (home/'new').replace(program)
            assert not program.samefile(f'/proc/{pid}/exe')
            updated = int(command('--start-service'))
            assert updated != pid
            assert updated == int(command('--start-service'))
            command('--stop-idle-service')
            for _ in range(100):
                if not any(Path(f'/proc/{p}/exe').exists() for p in (pid,updated)):
                    print('PASS replacement')
                    return
                time.sleep(.02)
            raise AssertionError('owner still running')
        finally:
            for process in [pid,locals().get('updated')]:
                if process:
                    proc = Path(f'/proc/{process}')
                    if (proc/'exe').exists() and (proc/'cwd').resolve()==home:
                        os.kill(process,signal.SIGKILL)


run(Path(sys.argv[1]).resolve())
