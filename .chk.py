import subprocess
import sys

UP = 'E:/GitPro/terax-ai'
OURS = 'D:/VsPro/Verta'


def git(repo, *args):
    r = subprocess.run(['git', '-C', repo, *args], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else ''


for sha in sys.argv[1:]:
    subject = git(UP, 'log', '-1', '--format=%s', sha).strip()
    files = git(UP, 'show', '--name-only', '--format=', sha).split()
    print(f'== {sha} {subject}')
    for path in files:
        ours = git(OURS, 'rev-parse', f'HEAD:{path}').strip()
        if not ours:
            continue
        parent = git(UP, 'rev-parse', f'{sha}^:{path}').strip()
        print(f'   {"SAME" if parent == ours else "DIFF"}  {path}')
