"""Exercise both saved projections on local Git data only."""
import json
from pathlib import Path
import subprocess as sp
import tempfile

SCRIPT = Path(__file__).resolve().parents[1] / 'crates/hub-app/src/supervisor/writes/capture.py'


def check(case):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        cwd = root / 'app' if case == 'nested' else root
        cwd.mkdir(exist_ok=True)

        def git(*args):
            return sp.check_output(['git', *args], cwd=root)

        def capture(mode, before=None):
            return json.loads(sp.check_output(['python3', '-I', SCRIPT, mode], cwd=cwd,
                                              input=json.dumps(before).encode()))

        f = cwd / 'quote.py'
        f.write_text('fee=3\n')
        if case == 'delete':
            f.chmod(0o755)
            (cwd / 'empty').touch()
        git('init', '-qb', 'main')
        git('add', '.')
        git('-c', 'user.name=Test', '-c', 'user.email=test@localhost', 'commit', '-qm', 'base')
        if case == 'nested':
            (root / 'foreign').write_text('private')
        before = capture('before')
        if case == 'rename':
            git('mv', 'quote.py', 'new.py')
            expected = ['rename from quote.py', 'rename to new.py']
        elif case == 'mode':
            f.chmod(0o755)
            expected = ['old mode 100644', 'new mode 100755']
        elif case == 'delete':
            git('rm', 'quote.py', 'empty')
            expected = ['deleted file mode 100755', '-fee=3', 'deleted file mode 100644']
        elif case == 'add':
            new = cwd / 'do.sh'
            new.write_text('echo hi\n')
            new.chmod(0o755)
            git('add', 'do.sh')
            (cwd / 'empty').touch()
            expected = ['new file mode 100755', '+echo hi', 'new file mode 100644']
        else:
            f.write_text('fee=4\n')
            expected = ['-fee=3', '+fee=4']
        result = capture('finish', before)
        for key in ['run_delta', 'all_changes']:
            patch = result[key]
            assert patch['state'] == 'complete' and 'foreign' not in patch['text'], patch
            assert all(line in patch['text'].splitlines() for line in expected), patch
        if case == 'nested':
            assert (root / 'foreign').read_text() == 'private'
        if case == 'mode':
            f.write_text('fee=4\n')
            stamp = capture('stamp')
            f.chmod(0o644)
            assert stamp != capture('stamp')
        print('PASS', case)


for scenario in ['add', 'delete', 'rename', 'nested', 'mode']:
    check(scenario)
