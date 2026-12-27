from v8_deps import deps
import subprocess
import sys


def run_git(args, cwd=None):
    subprocess.run(['git', *args], cwd=cwd, check=True)


def process(name, dep):
    url = dep if isinstance(dep, str) else dep['url']
    rev = url.rsplit('@', 1)[1]
    print(name, rev)

    run_git(['fetch', 'origin'], cwd=name)
    run_git(['checkout', '--detach', rev], cwd=name)

failed = []
names = []

with open('.gitmodules') as f:
    for line in f.readlines():
        if line.startswith('['):
            name = line.split(" ")[1][1:-3]
            if name in deps:
                try:
                    # machopo: `build` like the others: it is Chromium's own.
                    run_git([
                        'submodule',
                        'update',
                        '--init',
                        '--checkout',
                        '--',
                        name,
                    ])
                    process(name, deps[name])
                    names.append(name)
                except (
                    OSError,
                    RuntimeError,
                    subprocess.CalledProcessError,
                ) as error:
                    print(f'Failed to update {name}: {error}', file=sys.stderr)
                    failed.append(name)

if failed:
    print(f'Failed dependencies: {", ".join(failed)}', file=sys.stderr)
    sys.exit(1)

print(','.join(names))
