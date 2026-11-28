"""Offline checks for the operator script, using a local executable only."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

FAKE = r'''#!/usr/bin/env python3
import json, os, pathlib, sys
p = pathlib.Path(os.environ['FAKE_STATE'])
s = json.loads(p.read_text()) if p.exists() else {'calls': [], 'creates': 0, 'deletes': 0}
a = sys.argv[1:]
op = a[4:6]
s['calls'].append(a)
mode = os.environ['FAKE_MODE']
def finish(result, fail=False):
    p.write_text(json.dumps(s))
    print(json.dumps(result))
    sys.exit(1 if fail else 0)
if op == ['calendar', 'list']:
    finish({'calendars':[{'id':'target','name':'Personal' if mode == 'wrong-name' else 'stagecoach-test fixture'}]})
assert '--calendar=target' in a
if op == ['event', 'create']:
    s['creates'] += 1
    if s['creates'] == 2 and mode == 'restore-conflict': finish({}, True)
    source = a[-1]
    s['uid'] = next(x[4:] for x in source.splitlines() if x.startswith('UID:'))
    s['source'] = source
    s['exists'] = True
    s['revision'] = s.get('revision', 0) + 1
    if mode == 'create-rewritten' or (mode == 'restore-rewritten' and s['creates'] == 2):
        s['source'] = source.replace('END:VEVENT', 'X-SERVER:changed\r\nEND:VEVENT')
    s['id'] = 'object-' + str(s['creates'])
    finish({'id':s['id'], 'queued':mode == 'queued'})
if op == ['event', 'read']:
    if mode == 'read-failed': finish({}, True)
    if not s.get('exists'):
        if mode == 'absence-failed': finish({'error':'network failure'}, True)
        finish({'error':'read failed','sources':['WebDAV server returned HTTP 404']}, True)
    title = next(x[8:] for x in s['source'].splitlines() if x.startswith('SUMMARY:'))
    finish({'contents':s['source'], 'events':[{'id':s['id'], 'uid':s['uid'], 'summary':title, 'attendees':[], 'recurring':False, 'recurrenceId':None, 'etag':'"concurrent"' if mode == 'concurrent-edit' and s.get('updated') else '"revision-' + str(s['revision']) + '"'}]})
assert '--if-match="revision-' + str(s['revision']) + '"' in a
if op == ['item', 'update']:
    assert a[-2] == s['id'] and a[-3] == '--'
    assert a[-1].startswith('BEGIN:VCALENDAR')
    if mode == 'update-conflict': finish({}, True)
    if mode != 'noop-update': s['source'] = a[-1]
    s['updated'] = True
    s['revision'] += 1
    if mode in ('update-rewritten', 'concurrent-edit'):
        s['source'] = s['source'].replace('END:VEVENT', 'X-OTHER-WRITER:changed\r\nEND:VEVENT')
    finish({'id':s['id']})
if op == ['event', 'delete']:
    s['deletes'] += 1
    if mode == 'delete-conflict' or (mode == 'cleanup-conflict' and s['deletes'] == 2): finish({}, True)
    if mode != 'delete-present' and not (mode == 'cleanup-present' and s['deletes'] == 2): s['exists'] = False
    finish({'id':s['id'], 'queued':False})
raise AssertionError(op)
'''

class LiveScript(unittest.TestCase):
    def run_script(self, mode, args=('target',)):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'calendula'
            binary.write_text(FAKE)
            binary.chmod(0o700)
            state = root / 'state.json'
            env = dict(os.environ, STAGECOACH_CALENDULA_TEST_BINARY=str(binary), FAKE_STATE=str(state), FAKE_MODE=mode)
            result = subprocess.run(['bash', str(Path(__file__).with_name('live_writes.sh')), *args], env=env, capture_output=True, text=True)
            return result, json.loads(state.read_text())['calls'] if state.exists() else []

    def test_success_scopes_every_write_and_uses_etags(self):
        result, calls = self.run_script('success')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(calls), 11)
        self.assertIn('new server object with the same UID', result.stdout)
        self.assertEqual(calls[3][4:6], ['item', 'update'])
        self.assertIn('SUMMARY:Stagecoach acceptance updated', calls[3][-1])
        self.assertEqual(calls[7][-1], calls[3][-1])
        self.assertEqual(calls[6][4:6], ['event', 'read'])
        self.assertEqual(calls[10][4:6], ['event', 'read'])
        for call in calls[1:]:
            self.assertIn('--calendar=target', call)
        for call in calls:
            if call[5] in ('update', 'delete'):
                self.assertTrue(any(arg.startswith('--if-match=') for arg in call))
        for index, revision in [(3, 1), (5, 2), (9, 3)]:
            self.assertIn('--if-match="revision-' + str(revision) + '"', calls[index])

    def test_wrong_name_stops_before_any_write(self):
        result, calls = self.run_script('wrong-name')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 1)

    def test_unknown_id_stops_before_any_write(self):
        result, calls = self.run_script('success', ('other',))
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 1)

    def test_argument_validation_stops_before_process(self):
        result, calls = self.run_script('success', ())
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [])

    def test_queued_write_has_no_readback_or_undo(self):
        result, calls = self.run_script('queued')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(len(calls), 2)
        self.assertIn('not confirmed or undoable', result.stderr)

    def test_failures_never_retry_or_cleanup_uncertain_writes(self):
        for mode, count in [('read-failed',3), ('update-conflict',4), ('delete-conflict',6), ('restore-conflict',8), ('cleanup-conflict',10)]:
            with self.subTest(mode=mode):
                result, calls = self.run_script(mode)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(len(calls), count)

    def test_mismatched_readbacks_and_unconfirmed_deletions_stop_immediately(self):
        for mode, count in [('create-rewritten',3), ('noop-update',5),
                            ('update-rewritten',5), ('concurrent-edit',5),
                            ('delete-present',7), ('absence-failed',7),
                            ('restore-rewritten',9), ('cleanup-present',11)]:
            with self.subTest(mode=mode):
                result, calls = self.run_script(mode)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertEqual(len(calls), count)
                self.assertNotIn('conditional cleanup completed', result.stdout)

if __name__ == '__main__':
    unittest.main()
