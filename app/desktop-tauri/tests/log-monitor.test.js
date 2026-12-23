const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

test('hit list preserves complete escaped log lines for horizontal scrolling', (t) => {
  const hits = { innerHTML: '', querySelectorAll: () => [] };
  const probe = bootRenderer({ elements: { 'track-hits': () => hits } });
  t.after(() => probe.cleanup());
  const line = `ERROR ${'long log content '.repeat(30)}<tail>&`;
  probe.sandbox.testLogLine = line;
  probe.read(`
    state.logMonitor.matches = [{
      line: testLogLine,
      position: { marker: { line: 12344 } },
      matchedGroupIds: [],
    }];
  `);
  probe.call('renderTrackHits');
  assert.ok(hits.innerHTML.includes('L12345'));
  assert.ok(hits.innerHTML.includes(line.replace('<tail>&', '&lt;tail&gt;&amp;')));
  assert.ok(!hits.innerHTML.includes('<tail>'));
});

function setup(t, { highlight = false } = {}) {
  const probe = bootRenderer();
  t.after(() => probe.cleanup());
  probe.read(`
    state.sessionId = 'serial-monitor';
    state.logMonitor.enabled = true;
    state.logMonitor.keywords = [{ id: 'kw_test', text: 'ERROR', hits: 0 }];
    state.highlightRules = compileHighlightRules(${highlight ? "[{ text: 'ERROR', foreground: '#ff0000' }]" : '[]'});
  `);
  const writes = [];
  const applied = [];
  const timers = new Map();
  let timerId = 0;
  probe.sandbox.setTimeout = (callback) => {
    timers.set(++timerId, callback);
    return timerId;
  };
  probe.sandbox.clearTimeout = (id) => timers.delete(id);
  const rawWrite = (text, callback) => {
    writes.push(text);
    applied.push(callback);
  };
  const wrapped = probe.call('createHighlightWriteWrapper', rawWrite);
  probe.sandbox.monitorTestTerminal = { write: wrapped };
  probe.sandbox.logMonitorActiveTerminal = () => probe.sandbox.monitorTestTerminal;
  probe.read(`
    xterm = monitorTestTerminal;
    state.activeTerminalKey = 'serial-monitor';
    terminalMap.set('serial-monitor', { xterm, text: '' });
  `);
  return {
    probe, writes, wrapped,
    feed(text, sessionId = 'serial-monitor') {
      probe.call('enqueueTerminalData', sessionId, text);
      probe.call('flushTerminalDataQueue');
    },
    apply() {
      while (applied.length) { applied.shift()?.(); }
    },
    flushTimers() {
      const callbacks = [...timers.values()];
      timers.clear();
      callbacks.forEach((callback) => callback());
    },
  };
}

for (const highlight of [false, true]) {
  test(`serial data reaches Log Monitor through the highlight wrapper (highlight=${highlight})`, (t) => {
    const ctx = setup(t, { highlight });
    ctx.feed('before\r\nERROR serial failure\r\nafter\r\n');
    assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 0,
      'monitor must wait until the terminal applies the write');
    ctx.apply();
    assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
    assert.equal(ctx.probe.read('state.logMonitor.keywords[0].hits'), 1);
    assert.equal(ctx.probe.read('state.logMonitor.matches[0].line'), 'ERROR serial failure');
    assert.equal(ctx.probe.read('state.logMonitor.totalLines'), 3);
  });
}

test('timestamped display output still feeds raw serial lines to monitoring and auto reply', (t) => {
  const ctx = setup(t, { highlight: true });
  const autoReply = [];
  ctx.probe.sandbox.autoReplyFeedRaw = (text) => autoReply.push(text);
  ctx.probe.read(`
    state.terminalTimestamps = true;
    state.sessionsCache = [{ sessionId: 'serial-monitor', type: 'serial' }];
  `);
  ctx.feed('ERROR serial failure\r\n');
  ctx.apply();
  assert.match(ctx.writes.join(''), /\[\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}\] /);
  assert.equal(ctx.probe.read('state.logMonitor.matches[0].line'), 'ERROR serial failure');
  assert.deepEqual(autoReply, ['ERROR serial failure\r\n']);
});

test('monitor matches device text rather than generated timestamps, including split lines', (t) => {
  const ctx = setup(t);
  const now = new Date(2026, 11, 7, 19, 24, 51, 123).getTime();
  const stamp = '[2026-12-07 19:24:51.123] ';
  ctx.probe.sandbox.Date = class extends Date { static now() { return now; } };
  ctx.probe.sandbox.logMonitorVisibleLine = (_position, line) =>
    line.startsWith('ER') ? stamp + line : line;
  ctx.probe.read(`
    state.terminalTimestamps = true;
    state.sessionsCache = [{ sessionId: 'serial-monitor', type: 'serial' }];
    state.logMonitor.keywords = ProbexTracker.normalizeGroups([
      { id: 'errors', text: '^ERROR', isRegex: true },
      { id: 'device-time', text: '^\\\\[2026', isRegex: true }
    ]).map(group => ({ ...group, hits: 0 }));
  `);
  ctx.feed('ERROR first\r\nER');
  ctx.apply();
  ctx.feed('ROR second\r\n');
  ctx.apply();
  ctx.probe.read('state.terminalTimestamps = false');
  ctx.feed(`${stamp}device time\r\n`);
  ctx.apply();
  ctx.probe.read('state.terminalTimestamps = true');
  ctx.probe.call('enqueueTerminalData', 'serial-monitor', 'ERROR third\r\n');
  ctx.probe.read('state.terminalTimestamps = false');
  ctx.probe.call('enqueueTerminalData', 'serial-monitor', `${stamp}device time again\r\n`);
  ctx.probe.call('flushTerminalDataQueue');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.keywords[0].hits'), 3);
  assert.equal(ctx.probe.read('state.logMonitor.keywords[1].hits'), 2,
    'a device timestamp still matches, but generated timestamps do not');
});

test('buffered split keywords reach the monitor once, in write order', (t) => {
  const ctx = setup(t, { highlight: true });
  ctx.feed('ERR');
  ctx.apply();
  assert.equal(ctx.writes.join(''), '', 'the unterminated tail stays buffered for highlighting');
  // The callback is not held for the buffered tail, so the monitor assembles it.
  assert.equal(ctx.probe.read('state.logMonitor.pendingLine'), 'ERR');
  ctx.feed('OR failure\r\n');
  ctx.flushTimers();
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.matches[0].line'), 'ERROR failure');
  assert.equal(ctx.probe.read('state.logMonitor.keywords[0].hits'), 1);
});

test('callbacks fire once their emitted output is applied, without waiting for buffered tails', (t) => {
  // The device feed waits for each callback before sending more data, so a
  // callback held for the tail would stall the very data that completes it.
  const ctx = setup(t, { highlight: true });
  const calls = [];
  ctx.wrapped('first\r\nERR', () => calls.push('first'));
  assert.deepEqual(calls, [], 'callbacks still wait for xterm');
  ctx.apply();
  assert.deepEqual(calls, ['first']);
  ctx.wrapped('OR\r\nnext', () => calls.push('second'));
  ctx.apply();
  assert.deepEqual(calls, ['first', 'second']);
  assert.ok(ctx.writes.join('').includes('\x1b[38;2;255;0;0mERROR\x1b[0m'), 'split keyword is still highlighted');
  ctx.flushTimers();
  ctx.apply();
  assert.deepEqual(calls, ['first', 'second']);
});

test('disabling highlights flushes buffered callbacks before the passthrough callback', (t) => {
  const ctx = setup(t, { highlight: true });
  const calls = [];
  ctx.wrapped('ERR', () => calls.push('buffered'));
  ctx.probe.read('state.highlightRules = []');
  ctx.wrapped('OR\r\n', () => calls.push('passthrough'));
  assert.deepEqual(calls, []);
  ctx.apply();
  assert.deepEqual(calls, ['buffered', 'passthrough']);
  ctx.flushTimers();
  ctx.apply();
  assert.deepEqual(calls, ['buffered', 'passthrough']);
});

test('the safety flush preserves completion callbacks', (t) => {
  const ctx = setup(t, { highlight: true });
  let calls = 0;
  ctx.wrapped('x'.repeat(8193), () => { calls += 1; });
  assert.equal(ctx.writes.length, 1);
  assert.equal(calls, 0);
  ctx.apply();
  ctx.flushTimers();
  ctx.apply();
  assert.equal(calls, 1);
});

test('inactive serial sessions are not fed to the active monitor', (t) => {
  const ctx = setup(t);
  ctx.feed('ERROR other port\r\n', 'other-session');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 0);
  assert.equal(ctx.probe.read('state.logMonitor.totalLines'), 0);
});

test('unfinished matches update once across split writes and multiple groups', (t) => {
  const ctx = setup(t);
  ctx.probe.read(`state.logMonitor.keywords = ProbexTracker.normalizeGroups([
    { id: 'errors', name: 'Errors', patterns: ['ERROR', 'panic'], color: '#ff4d4f' },
    { id: 'network', name: 'Network', patterns: ['CONNECT', 'timeout'], color: '#40a9ff' }
  ]).map(group => ({ ...group, hits: 0 }));`);
  ctx.feed('ER');
  ctx.apply();
  ctx.feed('ROR panic');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.keywords[0].hits'), 1);
  ctx.feed(' CONNECT');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.matches[0].matchedGroupIds.join(",")'), 'errors,network');
  assert.equal(ctx.probe.read('state.logMonitor.keywords[1].hits'), 1);
  ctx.feed('\r\n');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.totalLines'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.keywords[0].hits'), 1);
});

test('monitor matches visible ANSI-colored text and split CRLF counts only one boundary', (t) => {
  const ctx = setup(t);
  ctx.feed('\x1b[31mER\x1b[0mROR\r');
  ctx.apply();
  ctx.feed('\nERROR\r\n');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 2);
  assert.equal(ctx.probe.read('state.logMonitor.totalLines'), 2);
});

test('removing the only matched group from a live line does not lose later matches in that line', (t) => {
  const ctx = setup(t);
  ctx.probe.read(`state.logMonitor.keywords = ProbexTracker.normalizeGroups([
    { id: 'errors', name: 'Errors', patterns: ['ERROR'] },
    { id: 'network', name: 'Network', patterns: ['CONNECT'] }
  ]).map(group => ({ ...group, hits: 0 }));`);
  ctx.feed('ERROR');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  ctx.probe.call('logMonitorRemoveKeyword', 'errors');
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 0);
  ctx.feed(' CONNECT\r\n');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.matches[0].matchedGroupIds.join(",")'), 'network');
});

test('writes still awaiting the terminal when monitoring stops are not replayed after restarting', (t) => {
  const ctx = setup(t);
  ctx.feed('ERROR before pause\r\n');
  ctx.probe.call('logMonitorStop', { silent: true });
  ctx.probe.call('logMonitorStart');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 0);
  ctx.feed('ERROR after restart\r\n');
  ctx.apply();
  assert.equal(ctx.probe.read('state.logMonitor.matches.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.matches[0].line'), 'ERROR after restart');
});

test('each Add creates exactly one string with an automatic distinct color, including literal commas', (t) => {
  const ctx = setup(t);
  ctx.probe.read(`state.logMonitor.keywords = [];
    els.logMonitorKeywordInput.value = 'ERROR';
    els.logMonitorIsRegex.checked = false;
    els.logMonitorCaseSensitive.checked = false;`);
  ctx.probe.call('logMonitorAddKeyword');
  ctx.probe.read("els.logMonitorKeywordInput.value = 'panic, failed'");
  ctx.probe.call('logMonitorAddKeyword');
  assert.equal(ctx.probe.read('state.logMonitor.keywords.length'), 2);
  assert.equal(ctx.probe.read('state.logMonitor.keywords[1].patterns.length'), 1);
  assert.equal(ctx.probe.read('state.logMonitor.keywords[1].text'), 'panic, failed');
  assert.equal(ctx.probe.read('state.logMonitor.keywords[0].color !== state.logMonitor.keywords[1].color'), true);
  ctx.probe.read("els.logMonitorKeywordInput.value = 'ERROR'");
  ctx.probe.call('logMonitorAddKeyword');
  assert.equal(ctx.probe.read('state.logMonitor.keywords.length'), 2);
});
