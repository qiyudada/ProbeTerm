const assert = require('assert/strict');
const fs = require('fs');
const path = require('path');
const test = require('node:test');

const { bootRenderer, appRoot } = require('./helpers/boot-renderer.js');

// Session Controls' Capture records to a .bin in the backend from Start to
// Stop, so the card has to show the running numbers and a Stop for it -- and
// keep offering Stop when the port has dropped mid-recording, because the
// recording outlives that session while it waits for the device to return.

function bootCards() {
  const cards = { innerHTML: '', addEventListener() {}, querySelectorAll: () => [] };
  const probe = bootRenderer({ elements: { 'session-ctrl-cards': () => cards } });
  return { probe, cards };
}

const serial = {
  sessionId: 'sess_1', type: 'serial', port: 'COM299', state: 'connected',
  baudrate: 921600, bytesize: 8, parity: 'N', stopbits: 1,
};

function recording(overrides = {}) {
  return {
    recordingId: 'rec_1', type: 'serial', port: 'COM299', sessionId: 'sess_1',
    state: 'recording',
    directory: '/out/captures/recordings/COM299-20261208-193000',
    path: '/out/captures/recordings/COM299-20261208-193000/raw.bin',
    logPath: '/out/captures/recordings/COM299-20261208-193000/recording.log',
    metadataPath: '/out/captures/recordings/COM299-20261208-193000/meta.json',
    bytes: 2.4 * 1024 * 1024, lines: 12800, durationMs: 512000, reconnects: 0, ...overrides,
  };
}

test('a running capture shows its counters and a Stop Capture button', async () => {
  const { probe, cards } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`state.sessionId = 'sess_1'; state.recordings = ${JSON.stringify([recording()])};`);
    probe.call('renderSessionControls', [serial]);
    const html = cards.innerHTML;
    assert.match(html, /921600 baud · 8N1/);
    assert.match(html, />Recording</);
    assert.match(html, /12\.8K/);
    assert.match(html, /2\.40 MB/);
    assert.match(html, /08:32/);
    assert.match(html, /action-record-stop[^>]*data-recording-id="rec_1"/);
    assert.doesNotMatch(html, /action-record-start/);
    assert.match(html, /COM299-20261208-193000\//);
  } finally {
    probe.cleanup();
  }
});

test('without a capture the card offers Start Capture', async () => {
  const { probe, cards } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`state.sessionId = 'sess_1'; state.recordings = [];`);
    probe.call('renderSessionControls', [serial]);
    assert.match(cards.innerHTML, /action-record-start/);
    assert.doesNotMatch(cards.innerHTML, /rec-panel/);
  } finally {
    probe.cleanup();
  }
});

test('every open session gets its own capture control', async () => {
  const { probe, cards } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const second = { ...serial, sessionId: 'sess_2', port: 'COM300' };
    probe.read(`state.sessionId = 'sess_1'; state.recordings = [];`);
    probe.call('renderSessionControls', [serial, second]);
    const html = cards.innerHTML;
    assert.match(html, /data-device-sid="sess_1"/);
    assert.match(html, /data-device-sid="sess_2"/);
    assert.match(html, /data-device-sid="sess_1"[^>]*>[\s\S]*?action-record-start/);
    assert.match(html, /data-device-sid="sess_2"[^>]*>[\s\S]*?action-record-start/);
    assert.match(html, /COM299/);
    assert.match(html, /COM300/);
  } finally {
    probe.cleanup();
  }
});

test('starting a capture sends the configured file-size ceiling', async () => {
  const { probe } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`state.profile.settings.recordingMaxMb = 128; state.recordings = [];`);
    const calls = [];
    probe.sandbox.requestJson = async (url, options) => {
      calls.push({ url, options: structuredClone(options || {}) });
      if (url === '/api/recordings' && options?.method === 'POST') {
        return recording({ maxBytes: 128 * 1024 * 1024 });
      }
      if (url === '/api/recordings') return { recordings: [] };
      return {};
    };
    await probe.call('startRecording', 'sess_1');
    const start = calls.find((call) => call.options.method === 'POST');
    assert.deepEqual(start.options.body, { sessionId: 'sess_1', maxBytes: 128 * 1024 * 1024 });
  } finally {
    probe.cleanup();
  }
});

test('the size ceiling is configurable and Global Actions is gone', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  assert.match(html, /id="setting-recording-max-mb"[^>]+min="16"[^>]+max="4096"/);
  assert.match(html, /Maximum capture file size/);
  assert.doesNotMatch(html, /Global Actions/);
  assert.doesNotMatch(html, /id="global-actions"/);
  assert.doesNotMatch(html, /id="close-session"/);
});

test('the recording-size setting clamps, persists, and round-trips through app settings', async () => {
  const handlers = {};
  const input = {
    value: '512',
    addEventListener(event, handler) { handlers[event] = handler; },
  };
  const probe = bootRenderer({ elements: { 'setting-recording-max-mb': () => input } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    let saves = 0;
    probe.sandbox.saveProfile = async () => { saves += 1; };
    probe.call('applyAppSettings', { recordingMaxMb: 128 });
    assert.equal(input.value, '128');
    assert.equal(probe.call('readAppSettings').recordingMaxMb, 128);
    assert.equal(saves, 0, 'loading the profile must not write it back');

    input.value = '99999';
    handlers.change();
    assert.equal(input.value, '4096');
    assert.equal(probe.read('state.profile.settings.recordingMaxMb'), 4096);
    assert.equal(probe.call('readAppSettings').recordingMaxMb, 4096);
    assert.equal(saves, 1);
  } finally {
    probe.cleanup();
  }
});

test('a capture waiting for its dropped port keeps a Stop button with no session selected', async () => {
  const { probe, cards } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const waiting = recording({ sessionId: null, state: 'waiting', reconnects: 2 });
    probe.read(`state.sessionId = ''; state.recordings = ${JSON.stringify([waiting])};`);
    probe.call('renderSessionControls', []);
    const html = cards.innerHTML;
    assert.match(html, /No active sessions/);
    assert.match(html, /Waiting for device/);
    assert.match(html, /2 reconnects/);
    assert.match(html, /action-record-stop[^>]*data-recording-id="rec_1"/);
  } finally {
    probe.cleanup();
  }
});

test('an automatic size-limit stop is shown as a saved result with Start available again', async () => {
  const { probe, cards } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const stopped = recording({
      state: 'stopped', sessionId: null, stoppedBy: 'size_limit',
      maxBytes: 128 * 1024 * 1024, bytes: 128 * 1024 * 1024,
    });
    probe.read(`state.sessionId = 'sess_1'; state.recordings = []; state.recordingResults = { COM299: ${JSON.stringify(stopped)} };`);
    probe.call('renderSessionControls', [serial]);
    assert.match(cards.innerHTML, /Size Limit Reached/);
    assert.match(cards.innerHTML, /limit 128\.0 MB/);
    assert.match(cards.innerHTML, /action-record-start/);
  } finally {
    probe.cleanup();
  }
});

test('Session Controls exposes the capture root folder directly', async () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  assert.match(html, /id="open-captures-dir"[^>]*title="Open the folder where session captures and recordings are saved"/);
  assert.match(html, /Open Captures Folder/);

  const { probe } = bootCards();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const calls = [];
    probe.sandbox.requestJson = async (url, options) => {
      calls.push({ url, options });
      return { path: '/out/captures' };
    };
    await probe.call('openAppPath', 'captures');
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, '/api/system/open-path');
    assert.equal(calls[0].options.method, 'POST');
    assert.equal(calls[0].options.body.kind, 'captures');
  } finally {
    probe.cleanup();
  }
});
