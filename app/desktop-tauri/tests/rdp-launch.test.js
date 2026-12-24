const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function bootRdpModal() {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.read(`
    nsModal.rdpHost.value = '10.0.0.5';
    nsModal.rdpPort.value = '3390';
    nsModal.rdpUser.value = 'admin';
    nsModal.rdpPassword.value = 's3cret';
    nsModal.rdpExternal.checked = false;
  `);
  return probe;
}

test('Connect RDP opens an embedded session and keeps the password out of notices', async () => {
  const probe = await bootRdpModal();
  try {
    const requests = [];
    const notices = [];
    const toasts = [];
    const adopted = [];
    let closed = 0;
    probe.sandbox.requestJson = async (url, options) => {
      requests.push({ url, method: options.method, body: options.body });
      return {
        sessionId: 'rdp_1', type: 'rdp', state: 'connecting',
        host: '10.0.0.5', port: '10.0.0.5:3390', sshPort: 3390, username: 'admin',
      };
    };
    probe.sandbox.closeNewSessionModal = () => { closed += 1; };
    probe.sandbox.adoptOpenedSession = (result) => adopted.push(result.sessionId);
    probe.sandbox.refreshSessions = async () => {};
    probe.sandbox.appendTerminal = (message) => notices.push(String(message));
    probe.sandbox.showEditorToast = (message, tone) => toasts.push({ message, tone });

    await probe.call('launchRdpFromModal');

    assert.equal(requests.length, 1);
    assert.equal(requests[0].url, '/api/rdp/connect');
    assert.equal(requests[0].method, 'POST');
    const body = structuredClone(requests[0].body);
    assert.equal(body.host, '10.0.0.5');
    assert.equal(body.port, 3390);
    assert.equal(body.username, 'admin');
    assert.equal(body.password, 's3cret');
    assert.ok(body.width >= 640 && body.width % 2 === 0);
    assert.ok(body.height >= 480 && body.height % 2 === 0);
    assert.deepEqual(adopted, ['rdp_1']);
    assert.equal(closed, 1);
    assert.match(notices.at(-1), /RDP connecting to 10\.0\.0\.5:3390/);
    assert.doesNotMatch(notices.join('\n'), /s3cret/);
    assert.deepEqual(toasts, [], 'success is reported only after the RDP session connects');
    assert.equal(probe.read('nsModal.rdpPassword.value'), '');

    probe.sandbox.requestJson = async () => { throw new Error('RDP logon failed'); };
    probe.read("nsModal.rdpHost.value = '10.0.0.6'; nsModal.rdpPassword.value = 's3cret'");
    await probe.call('launchRdpFromModal');
    assert.equal(closed, 1, 'a refused connection keeps the form open for correction');
    assert.match(notices.at(-1), /RDP connect failed: RDP logon failed/);
    assert.deepEqual(toasts.at(-1), {
      message: 'RDP connect failed: RDP logon failed',
      tone: 'error',
    });
  } finally {
    probe.cleanup();
  }
});

test('the external-client option preserves the native RDP launcher', async () => {
  const probe = await bootRdpModal();
  try {
    const requests = [];
    probe.sandbox.requestJson = async (url, options) => {
      requests.push({ url, body: structuredClone(options.body) });
      return { pid: 4321 };
    };
    probe.sandbox.closeNewSessionModal = () => {};
    probe.sandbox.appendTerminal = () => {};
    probe.sandbox.showEditorToast = () => {};
    probe.read('nsModal.rdpExternal.checked = true');
    await probe.call('launchRdpFromModal');
    assert.equal(requests[0].url, '/api/rdp/launch');
    assert.deepEqual(requests[0].body, {
      host: '10.0.0.5',
      port: 3390,
      username: 'admin',
      password: 's3cret',
      fullscreen: false,
    });
  } finally {
    probe.cleanup();
  }
});

test('RDP key and pointer helpers map browser events to protocol values', async () => {
  const probe = await bootRdpModal();
  try {
    assert.deepEqual(structuredClone(probe.call('rdpKeyForCode', 'KeyA')), [0x1E, 0]);
    assert.deepEqual(structuredClone(probe.call('rdpKeyForCode', 'ControlRight')), [0x1D, 1]);
    assert.deepEqual(structuredClone(probe.call('rdpKeyForCode', 'ArrowUp')), [0x48, 1]);
    assert.equal(probe.call('rdpKeyForCode', 'NotAKey'), null);
    assert.equal(probe.call('rdpButtonMask', 0), 1);
    assert.equal(probe.call('rdpButtonMask', 1), 4);
    assert.equal(probe.call('rdpButtonMask', 2), 2);
    assert.deepEqual(
      structuredClone(probe.call('rdpPointerPoint', { left: 100, top: 50, width: 640, height: 400 }, 1280, 800, 420, 250)),
      { x: 640, y: 400 },
    );
  } finally {
    probe.cleanup();
  }
});

test('RDP state notifications confirm success and keep a failed session selected', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const notices = [];
    const toasts = [];
    probe.sandbox.appendTerminalForSession = (message) => notices.push(String(message));
    probe.sandbox.showEditorToast = (message, tone) => toasts.push({ message, tone });
    probe.sandbox.setRdpSurfaceStatus = () => {};
    probe.sandbox.syncExplorerWithActiveSession = () => {};
    probe.sandbox.refreshSessionsDebounced = () => {};
    probe.sandbox.updateFooterStatus = () => {};
    probe.sandbox.refreshWorkMemory = () => {};
    probe.sandbox.renderMcpAttachSession = () => {};
    probe.sandbox.loadMcpAttachments = () => {};
    probe.read(`
      state.aiPanelCollapsed = true;
      state.suppressReconnectUntil = 0;
      state.sessionId = 'rdp_1';
      state.sessionsCache = [{
        sessionId: 'rdp_1', type: 'rdp', state: 'connecting',
        host: '10.0.0.5', sshPort: 3389, port: '10.0.0.5:3389'
      }];
    `);

    await probe.call('handleSocketMessage', {
      type: 'session.state', sessionId: 'rdp_1', state: 'connected',
    });
    assert.deepEqual(toasts.at(-1), {
      message: 'RDP connected to 10.0.0.5:3389',
      tone: 'success',
    });

    await probe.call('handleSocketMessage', {
      type: 'session.state', sessionId: 'rdp_1', state: 'failed', message: 'RDP logon failed',
    });
    assert.equal(probe.read('state.sessionId'), 'rdp_1',
      'an RDP failure must stay visible for retry instead of triggering serial reconnect');
    assert.match(notices.at(-1), /RDP logon failed/);
    assert.deepEqual(toasts.at(-1), {
      message: 'RDP connection failed: RDP logon failed',
      tone: 'error',
    });
  } finally {
    probe.cleanup();
  }
});

test('RDP recent sessions keep their target key and reopen the credential form', async () => {
  const probe = await bootRdpModal();
  try {
    const entry = {
      type: 'rdp',
      host: '10.0.0.8',
      rdpPort: 3391,
      username: 'ops',
      lastSessionId: 'rdp_old',
    };
    probe.sandbox.__rdpRecent = entry;
    probe.read('state.recentSessions = [__rdpRecent];');
    assert.equal(probe.call('recentEntryDedupKey', entry), 'rdp:10.0.0.8:3391:ops');
    assert.equal(probe.call('sessionAliasKey', entry), 'rdp:10.0.0.8:3391:ops');
    assert.deepEqual(
      structuredClone(probe.call('recentEntryTargetLabels', entry)),
      { name: 'rdp://ops@10.0.0.8:3391', meta: '', icon: 'link' },
    );

    probe.read("nsModal.rdpPassword.value = 'stale-secret'; nsModal.rdpExternal.checked = true;");
    await probe.call('reconnectFromRecent', 'rdp:10.0.0.8:3391:ops');
    assert.equal(probe.read('nsModal.sessionType'), 'rdp');
    assert.equal(probe.read('nsModal.rdpHost.value'), '10.0.0.8');
    assert.equal(probe.read('nsModal.rdpPort.value'), '3391');
    assert.equal(probe.read('nsModal.rdpUser.value'), 'ops');
    assert.equal(probe.read('nsModal.rdpPassword.value'), '');
    assert.equal(probe.read('nsModal.rdpExternal.checked'), false);
  } finally {
    probe.cleanup();
  }
});
