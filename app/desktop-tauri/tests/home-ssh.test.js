const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function bootHomeSsh() {
  const handlers = {};
  const probe = bootRenderer({
    elements: {
      'home-new-session': () => ({
        addEventListener: (event, handler) => { handlers[event] = handler; },
      }),
    },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.sandbox.Uint8Array = Uint8Array;
  probe.read(`
    state.activeTab = 'home';
    state.sessionsCache = [];
    state.sessionId = '';
    nsModal.sshHost.value = '192.0.2.10';
    nsModal.sshPort.value = '2222';
    nsModal.sshUser.value = '';
    nsModal.sshCommand.value = '';
    nsModal.sshAuthMethod.value = 'prompt';
    nsModal.sshGetPty.checked = true;
  `);
  probe.sandbox.refreshActiveSessionItemClass = () => {};
  probe.sandbox.updateFooterStatus = () => {};
  probe.sandbox.autoReplyFeedRaw = () => {};
  probe.sandbox.scheduleFindRefresh = () => {};
  probe.sandbox.appendTerminal = () => {};
  probe.sandbox.refreshExplorerForSshSession = async () => {};
  return { probe, handlers };
}

test('Home opens New Session and SSH activates before a slow list refresh, preserving early login output', async () => {
  const { probe, handlers } = await bootHomeSsh();
  try {
    let opened = false;
    probe.sandbox.openNewSessionModal = async () => { opened = true; };
    handlers.click();
    assert.equal(opened, true);

    const output = [];
    const sent = [];
    probe.sandbox.writeMonitoredTerminal = (term, text) => output.push(text);
    probe.sandbox.createSessionTerminal = (id) => {
      probe.read(`terminalMap.set(${JSON.stringify(id)}, { xterm: {}, text: '' })`);
    };
    probe.sandbox.activateSessionTerminal = (id) => {
      probe.read(`state.activeTerminalKey = ${JSON.stringify(id)}`);
    };
    let finishRefresh;
    probe.sandbox.refreshSessions = () => new Promise((resolve) => { finishRefresh = resolve; });
    probe.sandbox.requestJson = async (url, options) => {
      sent.push({ url, body: options.body });
      if (url !== '/api/ssh/connect') return {};
      await probe.call('handleSocketMessage', {
        type: 'serial.data', sessionId: 'home-ssh',
        data: Buffer.from('login as: ').toString('base64'),
      });
      probe.call('flushTerminalDataQueue');
      assert.equal(output.length, 0, 'early prompt must not be written to the startup terminal');
      return {
        sessionId: 'home-ssh', type: 'ssh', state: 'connected', host: '192.0.2.10',
        sshPort: 2222, port: '192.0.2.10:2222', fileTransferReady: false,
      };
    };
    const connecting = probe.call('connectSshFromModal');
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(typeof finishRefresh, 'function');
    assert.equal(probe.read('state.activeTab'), 'terminal', 'Home must switch before the list refresh resolves');
    assert.equal(probe.read('state.sessionId'), 'home-ssh');
    assert.equal(probe.read('state.sessionsCache[0].type'), 'ssh');
    assert.equal(sent[0].body.host, '192.0.2.10');
    assert.equal(sent[0].body.port, 2222);
    assert.equal(sent[0].body.promptLogin, true);
    probe.call('flushTerminalDataQueue');
    assert.deepEqual(output, ['login as: ']);
    probe.call('flushTerminalDataQueue');
    assert.deepEqual(output, ['login as: '], 'prompt is shown exactly once');
    await probe.call('sendRawData', 'tester\r');
    assert.equal(sent[1].url, '/api/ssh/home-ssh/send-text');
    assert.equal(sent[1].body.text, 'tester\r');
    finishRefresh();
    await connecting;
  } finally {
    probe.cleanup();
  }
});

test('invalid SSH input keeps the form available for correction and reports the API error', async () => {
  const { probe } = await bootHomeSsh();
  try {
    let closed = false;
    const messages = [];
    probe.sandbox.closeNewSessionModal = () => { closed = true; };
    probe.sandbox.appendTerminal = (message) => messages.push(message);
    probe.sandbox.requestJson = async () => { throw new Error('Invalid SSH host. Use an IPv4 address such as 192.0.2.10'); };
    probe.read("nsModal.sshHost.value = '10:0:2:10'");
    await probe.call('connectSshFromModal');
    assert.equal(closed, false);
    assert.equal(probe.read('state.activeTab'), 'home');
    assert.equal(probe.read('nsModal.sshHost.value'), '10:0:2:10');
    assert.equal(probe.read('nsModal.sshPort.value'), '2222');
    assert.match(messages.join('\n'), /SSH connect failed: Invalid SSH host/);
  } finally {
    probe.cleanup();
  }
});

test('early output for a background SSH session does not land in another terminal', async () => {
  const { probe } = await bootHomeSsh();
  try {
    probe.read("state.sessionId = 'other'; state.activeTerminalKey = 'other'; terminalMap.set('other', { xterm: {}, text: '' })");
    const written = [];
    probe.sandbox.writeMonitoredTerminal = (term, text) => written.push(text);
    probe.call('enqueueTerminalData', 'new', 'password: ');
    probe.call('flushTerminalDataQueue');
    assert.equal(written.length, 0);
    probe.sandbox.__backgroundWrite = (text) => written.push(text);
    probe.read("terminalMap.set('new', { xterm: { write: __backgroundWrite }, text: '' })");
    probe.call('flushTerminalDataQueue');
    assert.deepEqual(written, ['password: ']);
    assert.equal(probe.read('terminalMap.get("new").text'), 'password: ');
    assert.equal(probe.read('state.sessionId'), 'other');
  } finally {
    probe.cleanup();
  }
});
