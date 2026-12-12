"""Offline regression tests for the recorded experiment. Never starts a GUI."""
import json
from pathlib import Path
import unittest

from matrix import BUNDLES, CLICKS, verify


class ClickMatrixTests(unittest.TestCase):
    def test_baseline(self):
        data = json.loads(Path(__file__).with_name('click-observations.json').read_text())
        for mode in ('physical', 'covered', 'full', 'virtual', 'windows'):
            kinds = ['appkit'] if mode == 'windows' else BUNDLES
            self.assertEqual(set(data[mode]), {f'{k}-{a}' for k in kinds for a in CLICKS})
            for name, case in data[mode].items():
                kind, action = name.split('-')
                self.assertGreater(case['samples'], 1)
                self.assertEqual(case['counts'][3], 0)
                self.assertEqual(case['passed'], kind == 'gpui' or action != 'single')
                if not case['passed']:
                    self.assertEqual(case['counts'], [0]*4)

    def test_duplicate_and_decoy(self):
        sample = dict(focused=1, axFocused=1, frontActive=True, frontOn=True,
                      targetActive=False, targetListed=True, targetOn=True, spaceID=1,
                      targetBounds=[0, 0, 400, 300], frontBounds=[500, 0, 400, 300])
        trace = dict(samples=[sample]*2, maxGapMs=10, orderChangedAgainst=[],
                     focusChanged=False, cursorMoved=False, spaceChanged=False,
                     targetMissing=False, raisedOverCover=False, frontInactiveSamples=0,
                     unresolvedFocusSamples=0)
        row = dict(action='single', before=[0]*4, after=[2, 0, 0, 0])
        data = dict(guard=1, swiftUI=False, trace=trace, rows=[row])
        self.assertFalse(verify(data, 'physical', 'single', 1, '')['passed'])
        row['after'] = [1, 0, 0, 1]
        with self.assertRaisesRegex(RuntimeError, 'decoy'):
            verify(data, 'physical', 'single', 1, '')
        trace['cursorMoved'] = True
        with self.assertRaisesRegex(RuntimeError, 'isolation'):
            verify(data, 'physical', 'single', 1, '')
