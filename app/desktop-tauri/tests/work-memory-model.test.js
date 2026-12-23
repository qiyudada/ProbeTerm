const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const workMemory = require('../src/work-memory-model.js');

function event(seq, source, kind, text, extra = {}) {
  return {
    seq,
    eventId: `board:${seq}`,
    ts: `2026-12-21T08:25:${String(seq).padStart(2, '0')}Z`,
    sessionId: 's1',
    channel: 'serial',
    endpoint: 'COM299',
    source,
    kind,
    text,
    ...extra,
  };
}

test('the rendered app loads the Work Memory presentation model', () => {
  const html = fs.readFileSync(path.join(__dirname, '..', 'src', 'index.html'), 'utf8');
  assert.match(html, /<script src="\.\/work-memory-model\.js"><\/script>/);
});

test('adjacent per-key input becomes one readable command', () => {
  const timeline = [...'ifconfig'].map((key, index) => event(index + 1, 'human', 'input', key));
  timeline.push(event(9, 'human', 'input', '\n'));

  const grouped = workMemory.groupTimeline(timeline);
  assert.equal(grouped.length, 1);
  assert.equal(grouped[0].text, 'ifconfig');
  assert.equal(grouped[0].groupedKeys, 8);
});

test('repeated prompts collapse while commands still separate them', () => {
  const prompt = 'root@UniHALO:/#';
  const grouped = workMemory.groupTimeline([
    event(1, 'device', 'output', prompt),
    event(2, 'human', 'input', '\n'),
    event(3, 'device', 'output', prompt),
    event(4, 'human', 'input', 'i'),
    event(5, 'human', 'input', 'p'),
    event(6, 'device', 'output', prompt),
  ]);

  assert.deepEqual(grouped.map((item) => item.text), [prompt, 'ip', prompt]);
  assert.equal(grouped[0].groupCount, 2);
});

test('spaces remain part of a typed command and blank output is omitted', () => {
  const grouped = workMemory.groupTimeline([
    event(1, 'human', 'input', 'i'),
    event(2, 'human', 'input', 'p'),
    event(3, 'human', 'input', ' '),
    event(4, 'human', 'input', 'a'),
    event(5, 'device', 'output', '   '),
  ]);

  assert.equal(grouped.length, 1);
  assert.equal(grouped[0].text, 'ip a');
});

test('a short SSH reconnect storm is one readable memory row', () => {
  const start = Date.parse('2026-12-21T17:16:40+08:00');
  const connects = Array.from({ length: 7 }, (_, index) => event(index + 1, 'app', 'connect', 'session connected', {
    sessionId: `ssh_${index + 1}`,
    channel: 'ssh',
    endpoint: '10.77.90.118:4000',
    ts: new Date(start + index * 4500).toISOString(),
  }));
  const grouped = workMemory.groupTimeline(connects);
  assert.equal(grouped.length, 1);
  assert.equal(grouped[0].groupCount, 7);
  assert.equal(grouped[0].sessionId, 'ssh_1', 'the evidence keeps the first session id');

  const later = event(8, 'app', 'connect', 'session connected', {
    sessionId: 'ssh_later',
    channel: 'ssh',
    endpoint: '10.77.90.118:4000',
    ts: new Date(start + 2 * 60_000).toISOString(),
  });
  assert.equal(workMemory.groupTimeline([...connects, later]).length, 2, 'a quiet gap starts a new reconnect group');
});
