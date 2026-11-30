#!/usr/bin/env python3
"""Production-line coverage for the h1 workspace.

usage:
  cov.py all            [--out FILE]   every test of the workspace (unit + integration + e2e)
  cov.py lib PACKAGE    [--out FILE]   only that package's unit tests (cargo test -p PACKAGE --lib)
  cov.py diff BASE.json NEW.json       per-file change in covered production lines

Only lines ABOVE each file's `#[cfg(test)]` block count, so deleting unit tests (which are
always-covered lines themselves) does not make the percentage drop by itself.
Builds into its own target dir (scratchpad/target-cov): the repo's target/ is untouched.
"""
import json, os, re, subprocess, sys, glob, shutil, tempfile
from pathlib import Path

REPO = Path('/home/shin/Projects/h1')
# Scratch space for profiles and the instrumented build; COV_SCRATCH overrides it.
S = Path(os.environ.get('COV_SCRATCH') or Path(tempfile.gettempdir()) / 'h1-cov')
S.mkdir(parents=True, exist_ok=True)
TARGET = S / 'target-cov'


def sh(cmd, env, **kw):
    return subprocess.run(cmd, cwd=REPO, env=env, text=True, **kw)


def measure(selector, tag):
    prof = S / f'prof-{tag}'
    shutil.rmtree(prof, ignore_errors=True)
    prof.mkdir(parents=True)
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET), RUSTFLAGS='-C instrument-coverage',
               LLVM_PROFILE_FILE=str(prof / '%p-%m.profraw'), H1_COV_RUN='1')
    # 1. build and learn the executables (test binaries and the real h1/bp/battleplan binaries)
    out = sh(['cargo', 'test', *selector, '--no-run', '--message-format=json'], env,
             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout
    exes = []
    for line in out.splitlines():
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get('reason') == 'compiler-artifact' and m.get('executable'):
            exes.append(m['executable'])
    # bins built for integration tests are listed under their own artifact lines
    exes = sorted(set(exes))
    # 2. run
    res = sh(['cargo', 'test', *selector, '--no-fail-fast'], env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    (S / f'cov-run-{tag}.log').write_text(res.stdout)
    passed = sum(int(x) for x in re.findall(r'test result: \w+\. (\d+) passed', res.stdout))
    failed = sum(int(x) for x in re.findall(r'; (\d+) failed', res.stdout))
    # 3. merge + export as lcov
    raws = glob.glob(str(prof / '*.profraw'))
    if not raws:
        sys.exit('no profile data produced')
    prd = prof / 'all.profdata'
    subprocess.run(['llvm-profdata', 'merge', '-sparse', *raws, '-o', str(prd)], check=True)
    objs = []
    for e in exes:
        objs += ['-object', e] if objs else [e]
    lcov = subprocess.run(['llvm-cov', 'export', '-format=lcov', f'-instr-profile={prd}',
                           '-ignore-filename-regex=(/\\.cargo/|/rustc/|/tests/)', *objs],
                          text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout
    # 4. aggregate production lines only
    files, cur, cutoff = {}, None, None
    for line in lcov.splitlines():
        if line.startswith('SF:'):
            path = line[3:]
            cur = None
            m = re.search(r'/crates/([^/]+)/src/(.+)$', path)
            if m and Path(path).exists():
                text = Path(path).read_text().splitlines()
                cutoff = next((i + 1 for i, l in enumerate(text) if l.startswith('#[cfg(test)]')), 10**9)
                cur = f'{m.group(1)}/src/{m.group(2)}'
                files.setdefault(cur, {})
        elif cur and line.startswith('DA:'):
            n, hits = line[3:].split(',')[:2]
            n = int(n)
            if n < cutoff:
                files[cur][n] = max(files[cur].get(n, 0), int(hits))
    summary = {f: {'lines': len(d), 'covered': sum(1 for h in d.values() if h > 0)} for f, d in files.items() if d}
    return {'tests_passed': passed, 'tests_failed': failed, 'files': summary}


def report(r):
    tot = sum(v['lines'] for v in r['files'].values())
    cov = sum(v['covered'] for v in r['files'].values())
    by_crate = {}
    for f, v in r['files'].items():
        c = f.split('/')[0]
        a = by_crate.setdefault(c, [0, 0]); a[0] += v['covered']; a[1] += v['lines']
    print(f"tests: {r['tests_passed']} passed, {r['tests_failed']} failed")
    for c, (a, b) in sorted(by_crate.items()):
        print(f'  {c:<12} {a:>5}/{b:<5} production lines covered  {100*a/b:5.1f}%')
    print(f'  {"TOTAL":<12} {cov:>5}/{tot:<5}                          {100*cov/tot:5.1f}%')


def diff(a, b):
    A, B = a['files'], b['files']
    rows = []
    for f in sorted(set(A) | set(B)):
        ca, cb = A.get(f, {}).get('covered', 0), B.get(f, {}).get('covered', 0)
        la, lb = A.get(f, {}).get('lines', 0), B.get(f, {}).get('lines', 0)
        if ca != cb or la != lb:
            rows.append((cb - ca, f, ca, la, cb, lb))
    print(f"tests: {a['tests_passed']} -> {b['tests_passed']}   failed: {a['tests_failed']} -> {b['tests_failed']}")
    if not rows:
        print('no per-file change in covered production lines')
    for d, f, ca, la, cb, lb in sorted(rows):
        print(f'  {d:+5d}  {f:<34} {ca}/{la} -> {cb}/{lb}')
    ta = sum(v['covered'] for v in A.values()); tb = sum(v['covered'] for v in B.values())
    print(f'  net covered production lines: {ta} -> {tb} ({tb-ta:+d})')


if __name__ == '__main__':
    args = sys.argv[1:]
    out = None
    if '--out' in args:
        i = args.index('--out'); out = args[i + 1]; del args[i:i + 2]
    if args[:1] == ['diff']:
        diff(json.load(open(args[1])), json.load(open(args[2])))
    elif args[:1] == ['all']:
        r = measure(['--workspace'], 'all'); report(r)
        if out: json.dump(r, open(out, 'w'), indent=1)
    elif args[:1] == ['lib'] and len(args) == 2:
        r = measure(['-p', args[1], '--lib'], 'lib-' + args[1]); report(r)
        if out: json.dump(r, open(out, 'w'), indent=1)
    else:
        sys.exit(__doc__)
