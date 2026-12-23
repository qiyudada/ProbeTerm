const assert = require('node:assert/strict');
const test = require('node:test');
const { appEventFromNotice, redactEventText } = require('../src/analysis-model.js');
const { bootRenderer } = require('./helpers/boot-renderer.js');

test('application events carry source, time, session and level', () => {
  const event = appEventFromNotice('[app] connect failed: no device', 'serial-a', '2026-10-27T12:00:00Z');
  assert.deepEqual(event, {
    timestamp: '2026-10-27T12:00:00Z', source: 'app', level: 'ERROR',
    sessionId: 'serial-a', message: 'connect failed: no device',
  });
  assert.equal(appEventFromNotice('[monitor] Tracking stopped.', '').level, 'WARN');
  assert.equal(appEventFromNotice('[analysis] Ready', '').level, 'INFO');
  assert.equal(appEventFromNotice('device output', ''), null);
});

test('events redact credential fields and omit commands, process output and line snippets', () => {
  const secret = 'never-copy-this';
  for (const text of [
    `[tx] ${secret}`,
    `[ai] ${secret}`,
    `[stderr] ${secret}`,
    `[app] AI 命令写入失败：${secret}`,
    `[app] AI 命令被拒绝：${secret}`,
    `[app] marked line 12 — ${secret}. F2 jumps between marks.`,
    `[app] mark dropped — line 12 "${secret}" left the buffer.`,
    `[auto-reply] Matched "${secret}" — sent 4 byte(s).`,
    `[app] password="${secret}" token=${secret} api_key: ${secret}`,
    `[app] https://user:${secret}@localhost/path Authorization: Bearer ${secret}`,
  ]) {
    assert.ok(!JSON.stringify(appEventFromNotice(text, '')).includes(secret), text);
  }
  assert.equal(redactEventText('-----BEGIN PRIVATE KEY-----\nsecret\n-----END PRIVATE KEY-----'), '[redacted private key]');
  assert.equal(appEventFromNotice(`[app] ${'x'.repeat(2000)}`, '').message.length, 1000);
});

test('raw device output never enters Events even when it resembles an app notice', () => {
  const probe = bootRenderer();
  try {
    probe.read('state.events.items = []');
    probe.call('appendTerminal', '[app] simulated device error', false);
    assert.equal(probe.read('state.events.items.length'), 0);
    assert.match(probe.read('state.terminalText'), /simulated device error/);
    probe.call('appendTerminal', '[app] Real application notice');
    assert.equal(probe.read('state.events.items.length'), 1);
    assert.equal(probe.read('typeof state.deviceText'), 'undefined');
  } finally { probe.cleanup(); }
});

test('missing xterm retains a read-only device view in the main terminal, not Events', () => {
  const probe = bootRenderer();
  try {
    probe.sandbox.Terminal = null;
    probe.read('state.xtermReady = false');
    probe.call('initXterm');
    probe.call('appendTerminal', 'device fallback text', false);
    assert.match(probe.read('els.terminalFallback.textContent'), /device fallback text/);
    assert.ok(!probe.read("state.events.items.some(event => event.message.includes('device fallback text'))"));
  } finally { probe.cleanup(); }
});

test('Events filters combine and format the same subset used by copy and export', () => {
  const probe = bootRenderer();
  try {
    probe.read("state.events.items = []; state.sessionId = 'a'");
    probe.call('recordAppEvent', '[app] capture failed', 'a');
    probe.call('recordAppEvent', '[app] connected', 'a');
    probe.call('recordAppEvent', '[monitor] capture failed', 'b');
    probe.read("state.events.query = 'capture'; state.events.level = 'ERROR'; state.events.session = 'current'");
    const matches = probe.call('filteredAppEvents');
    assert.equal(matches.length, 1);
    const text = probe.call('formatAppEvents', matches);
    assert.match(text, /ERROR\s+\[app\] \[a\] capture failed/);
    assert.doesNotMatch(text, /\[b\]|connected/);
    probe.read("state.sessionId = 'b'");
    assert.match(probe.call('formatAppEvents', probe.call('filteredAppEvents')), /\[monitor\] \[b\]/);
  } finally { probe.cleanup(); }
});

test('event retention is bounded and discarded events are counted', () => {
  const probe = bootRenderer();
  try {
    probe.read('state.events.items = []; state.events.dropped = 0');
    for (let i = 0; i < 2010; i += 1) { probe.call('recordAppEvent', `[app] event ${i}`); }
    assert.equal(probe.read('state.events.items.length'), 2000);
    assert.equal(probe.read('state.events.items[0].message'), 'event 10');
    assert.equal(probe.read('state.events.dropped'), 10);
  } finally { probe.cleanup(); }
});

test('Events export does not use terminal selections or device text', async () => {
  let exported;
  const probe = bootRenderer({
    fetch: async (url, options) => {
      if (String(url).endsWith('/api/export/log')) {
        exported = JSON.parse(options.body);
        return { ok: true, json: async () => ({ outputPath: '/tmp/events.log' }) };
      }
      return { ok: true, json: async () => ({}) };
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read("state.events.items = []; state.activeConsoleTab = 'output'");
    probe.call('appendTerminal', 'DEVICE_PRIVATE', false);
    probe.call('recordAppEvent', '[app] reconnect complete');
    probe.call('recordAppEvent', '[app] ignored event');
    probe.read("state.events.query = 'reconnect'");
    await probe.call('exportVisibleConsole');
    assert.match(exported.content, /# Console: events/);
    assert.match(exported.content, /reconnect complete/);
    assert.doesNotMatch(exported.content, /DEVICE_PRIVATE|ignored event|Export Mode: range/);
    assert.match(exported.fileName, /^probeterm-events-/);
  } finally { probe.cleanup(); }
});

test('failed Events save downloads the same sanitized snapshot and reports failure', async () => {
  const probe = bootRenderer({
    fetch: async (url) => {
      if (String(url).endsWith('/api/export/log')) {
        return { ok: false, status: 500, json: async () => ({ error: 'disk unavailable' }) };
      }
      return { ok: true, json: async () => ({}) };
    },
  });
  let downloaded;
  probe.sandbox.downloadTextFile = (content, fileName) => { downloaded = { content, fileName }; };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read("state.events.items = []; state.activeConsoleTab = 'output'");
    probe.call('recordAppEvent', '[app] capture complete token=private-value');
    await probe.call('exportVisibleConsole');
    assert.match(downloaded.content, /capture complete token=\[redacted\]/);
    assert.doesNotMatch(downloaded.content, /private-value|export events log failed/);
    assert.match(downloaded.fileName, /^probeterm-events-/);
    assert.ok(probe.read("state.events.items.some(event => event.level === 'ERROR' && event.message.includes('export events log failed'))"));
  } finally { probe.cleanup(); }
});
