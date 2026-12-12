#!/usr/bin/env python3
"""One disposable target per case. Never accept a user window or executable."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import sys
import subprocess as sp
import tempfile
import time

BUILD = Path(__file__).resolve().parents[3] / '.build'
ROOT = BUILD / 'matrix'
GUARD = BUILD / 'StrictFixture.app/Contents/MacOS/CrossSpaceProbe'
BUNDLES = {'appkit': 'dev.arloor.strict-native', 'swiftui': 'dev.arloor.strict-native',
           'gpui': 'dev.arloor.strict-gp', 'electron': 'com.github.Electron'}


CLICKS = ('single', 'double', 'right')


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def stop(p):
    if p and p.poll() is None:
        p.terminate()
        try:
            p.wait(2)
        except sp.TimeoutExpired:
            p.kill()
            p.wait()


def verify(data, mode, route, guard, log):
    rows = data['rows']
    trace = data['trace']
    samples = trace['samples']
    count = 1 if route in CLICKS else 100 if mode == 'stress' else 4 if route == 'switch' else 3
    require(len(rows) == count and len(samples) > 1, 'incomplete observations')
    if mode == 'covered':
        x, y, w, h = samples[0]['frontBounds']
        a, b, c, e = samples[0]['targetBounds']
        require(x <= a and y <= b and x + w >= a + c and y + h >= b + e, 'partial cover')
    require(not trace['orderChangedAgainst'], 'relative order changed')
    require(data['guard'] == guard and not any(trace[k] for k in (
        'focusChanged', 'cursorMoved', 'spaceChanged', 'targetMissing', 'raisedOverCover',
        'frontInactiveSamples', 'unresolvedFocusSamples')), 'isolation failure')
    for s in samples:
        require(s['focused'] == s['axFocused'] == guard and s['frontActive'] and s['frontOn']
                and not s['targetActive'] and s['targetListed'] and s['targetOn'] == (mode != 'full')
                and s['spaceID'] >= 0 and s['targetBounds'] == samples[0]['targetBounds']
                and s['frontBounds'] == samples[0]['frontBounds']
                and (mode not in ('covered', 'windows') or s['coverAhead']), 'bad sample')
    if route in CLICKS:
        row = rows[0]
        require(row['action'] == route and row['before'] == [0]*4, 'unexpected baseline')
        require(row['after'][3] == 0, 'decoy clicked')
        expected = {'single': [1, 0, 0, 0], 'double': [0 if data['swiftUI'] else 2, 1, 0, 0],
                    'right': [0, 0, 1, 0]}
        return dict(counts=row['after'], passed=row['after'] == expected[route],
                    samples=len(samples), maxGapMs=round(trace['maxGapMs'], 2))
    require(all(r['otherBefore'] == r['otherAfter'] == 0 for r in rows), 'decoy moved')
    if route == 'switch':
        toggles = re.findall(r'^toggle (true|false)$', log, re.M)
        require(toggles == ['true', 'false', 'true'][:len(toggles)] and
                len(toggles) == sum(r['status'] != 'no switch ref' for r in rows[1:]), 'switch mismatch')
        return dict(toggles=len(toggles), scroll=rows[0]['status'], samples=len(samples))
    if mode == 'stress':
        require(all(r['before'] == i * 120 and r['after'] == (i + 1) * 120
                    for i, r in enumerate(rows)), 'unexpected GPUI displacement')
    rejected = sum(r['status'] == 'background_action_unsupported' for r in rows)
    moved = sum(r['after'] > r['before'] for r in rows)
    require(rows[0]['before'] == 0 and all((r['after'] == r['before'] if
            r['status'] == 'background_action_unsupported' else r['after'] > r['before']) for r in rows), 'effect mismatch')
    require(not rejected or route == 'AX', 'unexpected rejection')
    return dict(moved=moved, rejected=rejected, end=rows[-1]['after'], samples=len(samples),
                maxGapMs=round(trace['maxGapMs'], 2))


def run_case(folder, mode, kind, route, display, shared=None):
    folder.mkdir()
    profile = folder / 'profile'
    profile.mkdir()
    grants = BUNDLES[kind] + ':scroll'
    if route == 'switch':
        grants += ',' + BUNDLES[kind] + ':click'
    guard = shared
    with (folder / 'log').open('w') as stream:
        target = None
        try:
            if mode in ("windows", "panes", "physical", "stress"):
                guard = launch_guard(folder, mode)
            target = sp.Popen([ROOT / 'runner', '--confirmed-gui', kind, route, mode, str(display), folder],
                          stdout=stream, stderr=sp.STDOUT, start_new_session=True,
                          env={**os.environ, 'TUKA_MAC_AX_GRANTS': grants})
            deadline = time.monotonic() + 6
            while not (folder / 'ready').exists():
                require(target.poll() is None and time.monotonic() < deadline, 'fixture failed: ' + str(folder))
                time.sleep(.05)
            if not shared and guard is None:
                guard = launch_guard(folder, mode)
            state = folder.parent if shared else folder
            before = guard_state(state, mode)
            (folder / 'guard').write_text(str(guard.pid))
            code = target.wait(timeout=105 if mode == 'stress' else 12)
            after = guard_state(state, mode)
            require(guard.poll() is None and before == after, 'guard activity changed')
            require(code == 0, 'case stopped: ' + str(folder))
            data = json.loads((folder / 'result.json').read_text())
            data['swiftUI'] = kind == 'swiftui'
            return verify(data, mode, route, guard.pid, (folder / 'log').read_text())
        finally:
            if target:
                try:
                    os.killpg(target.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            stop(target)
            if not shared:
                stop(guard)
            shutil.rmtree(profile, ignore_errors=True)


def launch_guard(folder, mode):
    origin = ('590', '280') if mode == 'covered' else ('32', '60')
    guard = sp.Popen([GUARD, '--key-guard', folder, *origin],
                     env={**os.environ, 'STRICT_COVER': str(int(mode == 'covered')), 'STRICT_FIXTURE_FULLSCREEN': str(int(mode == 'full'))})
    try:
        time.sleep(2 if mode == 'full' else 1)
        guard_state(folder, mode)
        return guard
    except BaseException:
        stop(guard)
        raise


def guard_state(folder, mode):
    s = json.loads((folder / 'state.json').read_text())
    require(s['active'] and s['keyWindow'] and s['full'] == (mode == 'full') and s['keyCount'] == 0, 'guard unavailable')
    return [s[k] for k in ('pid', 'wid', 'activations', 'resignations', 'spaceChanges')]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--confirmed-gui', required=True, choices=['physical', 'virtual', 'covered', 'full', 'windows', 'panes', 'stress'])
    parser.add_argument('--confirmed-display', action='store_true')
    parser.add_argument('--kind', choices=BUNDLES)
    parser.add_argument('--route', choices=['PID', 'AX', 'switch', 'click', *CLICKS])
    args = parser.parse_args()
    mode = args.confirmed_gui
    require((mode == 'virtual') == args.confirmed_display, 'virtual requires separate --confirmed-display')
    kinds = ['appkit'] if mode in ('windows', 'panes') else ['gpui'] if mode == 'stress' or args.route == 'switch' else list(BUNDLES)
    if args.kind:
        require(args.kind in kinds, 'unsupported fixture for this case')
        kinds = [args.kind]
    routes = [args.route] if args.route else ['PID'] if mode == 'stress' else ['AX', 'PID']
    require(mode != 'stress' or routes == ['PID'], 'stress tests the GPUI PID path')
    require(args.route != 'switch' or kinds == ['gpui'], 'switch requires GPUI')
    require(args.route != 'click' or mode != 'panes', 'use windows for click decoy')
    if args.route == 'click':
        routes = CLICKS
    if any(route in CLICKS for route in routes):
        require(mode not in ('panes', 'stress'), 'invalid click mode')
        require(mode != 'virtual' or len(kinds)*len(routes) <= 4, 'split virtual by action')
    if 'electron' in kinds:
        require((ROOT / 'electron/Electron.app/Contents/MacOS/Electron').is_file(), 'prepare Electron first')
    out = Path(tempfile.mkdtemp(prefix='scroll-' + mode + '-')).resolve()
    print(out, flush=True)
    display = 0
    probe = guard = None
    summary = {}
    try:
        if mode == 'virtual':
            log = (out / 'display.log').open('w')
            probe = sp.Popen([BUILD / 'display-probe', '--confirmed-matrix-display'], stdout=sp.PIPE, stderr=log, text=True)
            line = probe.stdout.readline()
            log.write(line)
            match = re.match('ready id=([0-9]+)', line)
            require(match, 'display unavailable')
            display = int(match[1])
            deadline = time.monotonic() + 40
            guard = launch_guard(out, mode)
        for kind in kinds:
            for route in routes:
                if probe:
                    require(probe.poll() is None and time.monotonic() < deadline, 'display deadline')
                key = kind + '-' + route
                for attempt in range(3):
                    folder = out / (key if not attempt else key + '-setup' + str(attempt))
                    try:
                        summary[key] = run_case(folder, mode, kind, route, display, guard)
                        break
                    except RuntimeError as exc:
                        # Never retry any case which reached the monitor or dispatched input.
                        if (mode not in ('covered', 'windows') or route not in CLICKS or attempt == 2
                                or not str(exc).startswith('case stopped:') or (folder / 'result.json').exists()
                                or 'ERROR unable to verify cover/Space' not in (folder / 'log').read_text()):
                            raise
                        time.sleep(1)
                print(key, summary[key], flush=True)
                (out / 'summary.json').write_text(json.dumps(summary, indent=2))
                if mode == 'full':
                    time.sleep(1.5)
    finally:
        try:
            if probe:
                log.write(probe.stdout.read())
                log.close()
                require(probe.wait() == 0, 'display probe failed; check restore before any retry')
        finally:
            stop(guard)


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(130))
    main()
