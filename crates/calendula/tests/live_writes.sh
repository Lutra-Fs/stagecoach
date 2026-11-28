#!/usr/bin/env bash
# Operator-only live acceptance. Cargo tests inject a local fake executable.
set -euo pipefail
exec python3 - "$@" <<'PY'
import json, os, re, subprocess, sys, uuid

if len(sys.argv) != 2 or not sys.argv[1].strip():
    sys.exit('Usage: live_writes.sh <calendar-id>')
calendar = sys.argv[1]
binary = os.environ.get('STAGECOACH_CALENDULA_TEST_BINARY', '/opt/stagecoach/tools/bin/calendula')
account = os.environ.get('STAGECOACH_CALENDULA_ACCOUNT', 'example')
base = [binary, '--json', '--log-level=off', '--backend=caldav', f'--account={account}']

def request(*args):
    return subprocess.run(base + list(args), capture_output=True, timeout=45)

def call(*args):
    p = request(*args)
    if p.returncode:
        raise RuntimeError('Calendula failed; outcome may be uncertain. Stop and inspect the test calendar; do not retry blindly.')
    return json.loads(p.stdout)

def receipt(value):
    if not isinstance(value.get('queued', False), bool):
        raise RuntimeError('Invalid queued receipt; stop and inspect the test calendar.')
    if value.get('queued') is True:
        raise RuntimeError('Write queued, not confirmed or undoable. Stop and inspect the test calendar after sync.')
    if not isinstance(value.get('id'), str) or not value['id']:
        raise RuntimeError('Missing write receipt id; inspect test calendar before proceeding.')
    return value['id']

rows = call('calendar', 'list')['calendars']
selected = [r for r in rows if r['id'] == calendar]
if len(selected) != 1 or not selected[0]['name'].startswith('stagecoach-test'):
    sys.exit('Refusing writes: the exact calendar id must have a name starting with stagecoach-test.')

uid = 'stagecoach-test-' + str(uuid.uuid4())
source = '\r\n'.join(['BEGIN:VCALENDAR', 'VERSION:2.0', 'PRODID:-//stagecoach//acceptance//EN',
    'BEGIN:VEVENT', 'UID:' + uid, 'DTSTAMP:20261115T000000Z', 'DTSTART:20300101T010000Z',
    'DTEND:20300101T020000Z', 'SUMMARY:Stagecoach acceptance', 'END:VEVENT', 'END:VCALENDAR', ''])

# Every mutation is scoped explicitly, including restoration and cleanup.
def write(action, *args):
    return receipt(call('item' if action == 'update' else 'event', action, '--calendar=' + calendar, *args))

def equivalent(left, right):
    def unfold(raw):
        return raw.replace('\r\n', '\n').replace('\n ', '').replace('\n\t', '').rstrip('\n')
    return unfold(left) == unfold(right)

def read(object_id, expected_source, expected_title):
    result = call('event', 'read', '--calendar=' + calendar, '--', object_id)
    events = result['events']
    if len(events) != 1:
        raise RuntimeError('Unexpected series; no further writes attempted.')
    event = events[0]
    if (event['id'] != object_id or event['uid'] != uid or event['attendees'] or
        event['recurring'] or event['recurrenceId'] is not None or
        not isinstance(event['etag'], str) or not re.fullmatch(r'"?[^"\r\n]+"?', event['etag'])
        or event['etag'].startswith('W/')):
        raise RuntimeError('Unexpected identity, attendees, recurrence or revision; no further writes attempted.')
    if event['summary'] != expected_title or not equivalent(result['contents'], expected_source):
        raise RuntimeError('Read-back differs from requested source or fields; stop without adopting this revision or deleting the object.')
    return event['etag'], result['contents']

def absent(object_id):
    p = request('event', 'read', '--calendar=' + calendar, '--', object_id)
    if p.returncode:
        try:
            value = json.loads(p.stdout)
            messages = [value.get('error')] + value.get('sources', [])
            if any(isinstance(m, str) and (m == 'WebDAV server returned HTTP 404' or
                    m.startswith('WebDAV server returned HTTP 404:')) for m in messages):
                return
        except (ValueError, TypeError, AttributeError):
            pass
    raise RuntimeError('Deletion absence is unconfirmed; stop without restore or further cleanup.')

try:
    object_id = write('create', '--', source)
    etag, original = read(object_id, source, 'Stagecoach acceptance')
    updated = source.replace('SUMMARY:Stagecoach acceptance\r\n', 'SUMMARY:Stagecoach acceptance updated\r\n')
    if updated == source:
        raise RuntimeError('Cannot construct the complete replacement source; stop.')
    updated_id = write('update', '--if-match=' + etag, '--', object_id, updated)
    if updated_id != object_id:
        raise RuntimeError('Update changed identity; inspect test calendar.')
    etag, saved = read(object_id, updated, 'Stagecoach acceptance updated')
    if write('delete', '--if-match=' + etag, '--', object_id) != object_id:
        raise RuntimeError('Delete receipt changed identity; inspect test calendar.')
    absent(object_id)
    restored_id = write('create', '--', saved)
    etag, restored = read(restored_id, saved, 'Stagecoach acceptance updated')
    print('Undo-delete re-created a new server object with the same UID.')
    if write('delete', '--if-match=' + etag, '--', restored_id) != restored_id:
        raise RuntimeError('Cleanup receipt changed identity; inspect test calendar.')
    absent(restored_id)
    print('Create, update, delete, undo-delete and conditional cleanup completed.')
except Exception as error:
    # Cleanup on an uncertain result could destroy a concurrent edit.
    print(str(error), file=sys.stderr)
    print('Test UID for manual inspection: ' + uid, file=sys.stderr)
    sys.exit(1)
PY
