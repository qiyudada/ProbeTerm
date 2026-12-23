const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function settle(probe) {
  return new Promise((resolve) => setTimeout(resolve, 60));
}

test('ADB devices fill the New Session picker and connect as an interactive shell', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    const requests = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url, body: options.body });
      if (url === '/api/adb/devices') {
        return {
          available: true,
          devices: [{ serial: 'R58M123456', state: 'device', model: 'Pixel 8' }],
        };
      }
      if (url === '/api/adb/connect') {
        return { sessionId: 'adb_1', type: 'adb', state: 'connected', host: 'R58M123456', adbSerial: 'R58M123456' };
      }
      return {};
    };
    probe.sandbox.closeNewSessionModal = () => {};
    probe.sandbox.adoptOpenedSession = () => {};
    probe.sandbox.appendTerminal = () => {};
    probe.sandbox.refreshSessions = async () => {};

    await probe.call('loadAdbDevices');
    assert.match(probe.read('nsModal.adbSerial.innerHTML'), /Pixel 8 · R58M123456/);
    probe.read("nsModal.adbSerial.value = 'R58M123456'");
    probe.read("nsModal.adbCommand.value = 'getprop ro.product.model'");
    probe.read('nsModal.adbPty.checked = true');

    await probe.call('connectAdbFromModal');
    const connect = requests.find((request) => request.url === '/api/adb/connect');
    assert.equal(connect.body.serial, 'R58M123456');
    assert.equal(connect.body.command, 'getprop ro.product.model');
    assert.equal(connect.body.allocatePty, true);
  } finally {
    probe.cleanup();
  }
});

test('ADB terminal input and disconnect use the ADB session routes', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    const requests = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url, body: options.body });
      return { ok: true };
    };
    probe.sandbox.appendTerminal = () => {};
    probe.sandbox.appendTerminalForSession = () => {};
    probe.sandbox.destroySessionTerminal = () => '';
    probe.sandbox.refreshSessions = async () => {};
    probe.read(`
      state.sessionId = 'adb_1';
      state.sessionsCache = [{ sessionId: 'adb_1', type: 'adb', state: 'connected', host: 'R58M123456' }];
    `);

    await probe.call('sendRawData', 'id\r');
    await probe.call('disconnectSession', 'adb_1');

    assert.deepEqual(requests.map((request) => request.url), [
      '/api/adb/adb_1/send-text',
      '/api/adb/adb_1/disconnect',
    ]);
    assert.equal(requests[0].body.text, 'id\r');
  } finally {
    probe.cleanup();
  }
});

test('the first key is immediate while the rest of a burst stays ordered', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    const requests = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url, body: options.body });
      return { ok: true };
    };
    probe.read(`
      state.sessionId = 'adb_1';
      state.sessionsCache = [{ sessionId: 'adb_1', type: 'adb', state: 'connected', host: 'device' }];
    `);

    await probe.call('queueTerminalInput', 'l', 'adb_1');
    await probe.call('queueTerminalInput', 's', 'adb_1');
    await probe.call('flushQueuedTerminalInput', 'adb_1');
    await probe.call('queueTerminalInput', '\r', 'adb_1');

    assert.equal(requests.length, 3);
    assert.equal(requests[0].body.text, 'l');
    assert.equal(requests[1].body.text, 's');
    assert.equal(requests[2].body.text, '\r');
  } finally {
    probe.cleanup();
  }
});

test('terminal input uses the persistent event socket when it is available', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    const sent = [];
    const requests = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url, body: options.body });
      return { ok: true };
    };
    probe.sandbox.__recordSocketInput = (data) => sent.push(JSON.parse(data));
    probe.read(`
      eventSocket = { readyState: 1, send: (data) => __recordSocketInput(data) };
      state.sessionId = 'adb_1';
      state.sessionsCache = [{ sessionId: 'adb_1', type: 'adb', state: 'connected' }];
    `);

    await probe.call('queueTerminalInput', 'l', 'adb_1');
    await probe.call('queueTerminalInput', 's', 'adb_1');
    await probe.call('queueTerminalInput', '\r', 'adb_1');
    assert.equal(requests.length, 0);
    assert.equal(sent.length, 3);
    assert.equal(sent.map((item) => Buffer.from(item.data, 'base64').toString()).join(''), 'ls\r');
    assert.ok(sent.every((item) => item.type === 'session.input' && item.sessionId === 'adb_1'));
    assert.ok(sent.every((item) => item.encoding === 'base64'));
  } finally {
    probe.cleanup();
  }
});

test('ADB does not consume Enter through the serial Auto Reply hint', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'serial_1', type: 'serial' },
      ];
    `);
    assert.equal(probe.call('autoReplyAppliesToSession', 'adb_without_cache_entry'), false);
    assert.equal(probe.call('autoReplyAppliesToSession', 'serial_1'), true);
  } finally {
    probe.cleanup();
  }
});

test('an IME composition followed by Enter supplies one terminal CR for ADB', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    const listeners = new Map();
    const textarea = {
      value: '',
      addEventListener(type, handler) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(handler);
      },
    };
    const fire = (type, event = {}) => {
      for (const handler of listeners.get(type) || []) handler(event);
    };
    probe.sandbox.setTimeout = (fn) => { fn(); return 1; };
    const sent = [];
    const helper = probe.call('installAdbCompositionEnter', {
      addEventListener(type, handler) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(handler);
      },
      querySelector: () => textarea,
    }, (chunk) => sent.push(chunk), 'adb_test');

    // Committing "cd" with Enter -> one CR.
    fire('compositionstart');
    textarea.value = 'cd';
    fire('compositionupdate', { data: 'cd' });
    fire('keydown', { key: 'Enter', keyCode: 13 });
    fire('compositionend', { data: 'cd' });
    assert.deepEqual([...sent], ['\r']);

    // An empty/unreliable compositionend payload must not matter.
    sent.length = 0;
    textarea.value = '';
    fire('compositionstart');
    textarea.value = 'ls';
    fire('keydown', { key: 'Enter', keyCode: 13 });
    fire('compositionend', {});
    assert.deepEqual([...sent], ['\r']);

    // Enter also submits a Chinese composition in a terminal.
    sent.length = 0;
    textarea.value = '';
    fire('compositionstart');
    textarea.value = '串口';
    fire('keydown', { key: 'Enter', keyCode: 13 });
    fire('compositionend', { data: '串口' });
    assert.deepEqual([...sent], ['\r']);

    // A newline that already went out (commit Enter delivered as a real
    // keydown) suppresses the synthetic CR.
    sent.length = 0;
    textarea.value = '';
    helper.noteInput('ls\r');
    fire('compositionstart');
    textarea.value = 'ls';
    fire('keydown', { key: 'Enter', keyCode: 13 });
    fire('compositionend', { data: 'ls' });
    assert.equal(sent.length, 0);

    // Committing with Space/selection must not execute the command.
    sent.length = 0;
    textarea.value = '';
    fire('compositionstart');
    textarea.value = 'ls';
    fire('compositionend', { data: 'ls' });
    assert.equal(sent.length, 0);

    await new Promise((resolve) => setTimeout(resolve, 60));

    // Real Fcitx observed in the diagnostic log: the first Enter is consumed
    // by the IME, so there is no Enter keydown. xterm later emits the ASCII
    // command "ls", which must now be followed by the missing CR.
    sent.length = 0;
    fire('compositionstart');
    fire('compositionupdate', { data: 'ls' });
    fire('compositionend', { data: 'ls' });
    helper.noteInput('ls');
    assert.deepEqual([...sent], ['\r']);
  } finally {
    probe.cleanup();
  }
});

test('the composition helper is only installed for ADB terminals', async () => {
  const probe = bootRenderer();
  try {
    await settle(probe);
    probe.read(`
      window.__installed = 0;
      const orig = installAdbCompositionEnter;
      installAdbCompositionEnter = (...args) => { window.__installed += 1; return orig(...args); };
    `);
    const host = {
      appendChild() {},
    };
    probe.sandbox.document.createElement = () => ({
      className: '', style: {}, setAttribute() {},
      querySelector: () => null,
    });
    probe.call('createTerminalInstance', { host, compositionEnter: false });
    assert.equal(probe.read('window.__installed'), 0);
    probe.call('createTerminalInstance', { host, compositionEnter: true });
    assert.equal(probe.read('window.__installed'), 1);
  } finally {
    probe.cleanup();
  }
});
