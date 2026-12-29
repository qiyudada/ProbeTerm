const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const workMemory = require('../src/work-memory-model.js');
const { bootRenderer } = require('./helpers/boot-renderer.js');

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
  assert.match(html, /class="wm-date-wrap is-empty"/);
  assert.match(html, /class="wm-date-hint"[^>]*>Any date</);
  const css = fs.readFileSync(path.join(__dirname, '..', 'src', 'styles.css'), 'utf8');
  assert.match(css, /\.memory-view \.aa-step-text\s*\{\s*resize:\s*none;/);
});

test('memory search hides paging and empty date inputs read as any date', async () => {
  const classList = () => {
    const values = new Set();
    return {
      add: (name) => values.add(name),
      remove: (name) => values.delete(name),
      toggle(name, force) {
        if (force === undefined ? !values.has(name) : force) values.add(name);
        else values.delete(name);
      },
      contains: (name) => values.has(name),
    };
  };
  const fromWrap = { classList: classList() };
  const toWrap = { classList: classList() };
  const from = { value: '', closest: () => fromWrap, addEventListener() {} };
  const to = { value: '', closest: () => toWrap, addEventListener() {} };
  const loadEarlier = { classList: classList(), disabled: false, textContent: '', addEventListener() {} };
  const displaySummary = { textContent: '', addEventListener() {} };
  const probe = bootRenderer({ elements: {
    'wm-from-date': () => from,
    'wm-to-date': () => to,
    'wm-load-earlier': () => loadEarlier,
    'wm-display-summary': () => displaySummary,
  } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(probe.failures, []);
    assert.equal(fromWrap.classList.contains('is-empty'), true);
    assert.equal(toWrap.classList.contains('is-empty'), true);

    probe.read('state.workMemory.matches = []; state.workMemory.exhausted = false;');
    probe.call('setWorkMemoryTimelineFooter', 0);
    assert.equal(loadEarlier.classList.contains('hidden'), true, 'search results never offer the timeline page button');

    probe.read('state.workMemory.matches = null;');
    probe.call('setWorkMemoryTimelineFooter', 0);
    assert.equal(loadEarlier.classList.contains('hidden'), false, 'timeline still offers older records');

    from.value = '2026-12-28';
    probe.call('syncWorkMemoryDateHints');
    assert.equal(fromWrap.classList.contains('is-empty'), false);
    assert.equal(toWrap.classList.contains('is-empty'), true);
    from.value = '';
    probe.call('syncWorkMemoryDateHints');
    assert.equal(fromWrap.classList.contains('is-empty'), true);

    const html = probe.call('workMemoryEventLine', { ts: '2026-12-28T08:00:00Z', source: 'device', kind: 'output', text: 'ctx' }, { context: true });
    assert.match(html, /wm-event-badge">context<\/span>/);
    assert.doesNotMatch(html, / · context/);
  } finally {
    probe.cleanup();
  }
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
