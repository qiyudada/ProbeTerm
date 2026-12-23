const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function boot() {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  return probe;
}

function addPromptTerminal(probe, sessionId = 'serial-edit', type = 'normal') {
  probe.read(`
    globalThis.__editorRows = ['root@OpenWrt:/# '];
    globalThis.__editorTerm = {
      rows: 1,
      buffer: {
        active: {
          type: ${JSON.stringify(type)},
          length: 1,
          baseY: 0,
          viewportY: 0,
          getLine(row) {
            return row === 0 ? { translateToString() { return __editorRows[0]; } } : null;
          },
        },
      },
    };
    terminalMap.set(${JSON.stringify(sessionId)}, {
      xterm: __editorTerm,
      text: '',
      port: '/dev/ttyUSB0',
    });
    state.sessionsCache = [{
      sessionId: ${JSON.stringify(sessionId)},
      type: 'serial',
      state: 'connected',
      port: '/dev/ttyUSB0',
      baudrate: 115200,
    }];
    state.sessionId = ${JSON.stringify(sessionId)};
    state.activeTerminalKey = ${JSON.stringify(sessionId)};
    els.editorSerialSession.value = ${JSON.stringify(sessionId)};
    els.editorSerialPath.value = '/etc/config/wireless';
  `);
}

test('a serial file opens from the shell prompt and records the device hash', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  addPromptTerminal(probe);
  const requests = [];
  probe.sandbox.requestJsonWithTimeout = async (url, options) => {
    requests.push({ url, options });
    return {
      content: "config wifi-device 'radio0'\r\n\toption disabled '1'\r\n",
      hash: 'a'.repeat(64),
      size: 48,
    };
  };

  await probe.call('openSerialFileInEditor');

  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, '/api/serial/serial-edit/file/read');
  assert.equal(requests[0].options.body.path, '/etc/config/wireless');
  assert.equal(probe.read('state.editor.backend'), 'serial');
  assert.equal(probe.read('state.editor.serialHash'), 'a'.repeat(64));
  assert.equal(probe.read('state.editor.serialSize'), 48);
  assert.match(probe.read('els.editorTextarea.value'), /config wifi-device/);
  assert.equal(probe.read('state.serialFileTransfer.active'), false);
  assert.ok(probe.read('state.serialFileTransfer.until') > Date.now());
});

test('serial editing refuses to send commands while vi owns the alternate screen', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  addPromptTerminal(probe, 'serial-vi', 'alternate');
  let requests = 0;
  probe.sandbox.requestJsonWithTimeout = async () => { requests += 1; return {}; };

  await probe.call('openSerialFileInEditor');

  assert.equal(requests, 0);
  assert.equal(probe.read('state.editor.open'), false);
  assert.match(probe.read('els.editorStatus.textContent'), /Exit vi/);
});

test('serial save carries the original hash and size for conflict detection', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  addPromptTerminal(probe);
  const requests = [];
  probe.sandbox.requestJsonWithTimeout = async (url, options) => {
    requests.push({ url, options });
    return { hash: 'b'.repeat(64), size: options.body.content.length };
  };
  probe.read(`
    state.editor.open = true;
    state.editor.backend = 'serial';
    state.editor.path = '/etc/config/wireless';
    state.editor.serialSessionId = 'serial-edit';
    state.editor.serialHash = 'a'.repeat(64);
    state.editor.serialSize = 42;
    state.editor.savedContent = 'old';
    state.editor.content = 'new';
    els.editorTextarea.value = "config wifi-device 'radio0'\\r\\n\\toption disabled '0'\\r\\n";
  `);

  await probe.call('saveEditorFile');

  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, '/api/serial/serial-edit/file/write');
  assert.equal(requests[0].options.body.path, '/etc/config/wireless');
  assert.equal(requests[0].options.body.hash, 'a'.repeat(64));
  assert.equal(requests[0].options.body.size, 42);
  assert.match(requests[0].options.body.content, /disabled '0'/);
  assert.equal(probe.read('state.editor.serialHash'), 'b'.repeat(64));
  assert.equal(probe.read('state.editor.dirty'), false);
});

test('serial command echoes are suppressed from every terminal display path', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.read(`
    state.sessionsCache = [{ sessionId: 'serial-edit', type: 'serial', state: 'connected' }];
    state.sessionId = 'serial-edit';
    state.activeTerminalKey = 'serial-edit';
    state.serialFileTransfer = { sessionId: 'serial-edit', active: true, until: 0 };
  `);
  let writes = 0;
  probe.sandbox.enqueueTerminalData = () => { writes += 1; };

  await probe.call('handleSocketMessage', {
    type: 'serial.data', sessionId: 'serial-edit', data: Buffer.from("P=__PROBEX_sx_test\r\n").toString('base64'),
  });
  assert.equal(writes, 0);

  probe.call('endSerialFileTransfer', 'serial-edit');
  await probe.call('handleSocketMessage', {
    type: 'serial.data', sessionId: 'serial-edit', data: Buffer.from('tail\r\n').toString('base64'),
  });
  assert.equal(writes, 0, 'late websocket frames remain suppressed briefly');

  probe.read('state.serialFileTransfer.until = 0');
  await probe.call('handleSocketMessage', {
    type: 'serial.data', sessionId: 'serial-edit', bytes: Buffer.from('OK\r\n'),
  });
  assert.equal(writes, 1);
});
