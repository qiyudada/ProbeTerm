const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function bootRecentEditor(entries) {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.sandbox.loadModalPorts = async () => {};
  probe.read(`state.recentSessions = ${JSON.stringify(entries)}`);
  probe.read(`
    for (const name of [
      'baudSelect', 'bytesizeSelect', 'paritySelect', 'stopbitsSelect', 'lineSelect',
      'sshHost', 'sshPort', 'sshUser', 'sshPassword', 'sshKeyFile', 'sshCommand',
      'telnetHost', 'telnetPort', 'telnetUser', 'telnetPassword', 'telnetCommand',
      'telnetPrompt', 'telnetLoginPrompt', 'telnetPasswordPrompt', 'telnetEncoding'
    ]) nsModal[name].value = '';
  `);
  return probe;
}

test('Recent context menu opens the parameter editor without reconnecting', async () => {
  const probe = await bootRecentEditor([]);
  try {
    const calls = [];
    probe.sandbox.openRecentSessionModal = (key) => calls.push(['edit', key]);
    probe.sandbox.reconnectFromRecent = (key) => calls.push(['reconnect', key]);
    const specs = probe.call('recentSessionMenuSpecs', 'ssh:host:22:root');
    specs.find((spec) => spec.label === 'Edit Parameters…').run();
    assert.deepEqual(calls, [['edit', 'ssh:host:22:root']]);
    specs.find((spec) => spec.label === 'Reconnect').run();
    assert.deepEqual(calls[1], ['reconnect', 'ssh:host:22:root']);
    assert.ok(specs.some((spec) => spec.label === 'Remove from History'));
  } finally {
    probe.cleanup();
  }
});

test('serial editor loads saved settings after initialization and submits changed values', async () => {
  const entry = {
    type: 'serial', port: '/dev/ttyUSB9', baudrate: 57600, bytesize: 7,
    parity: 'E', stopbits: 2, lineEnding: 'cr', flowControl: { rtscts: true, xonxoff: true },
  };
  const probe = await bootRecentEditor([entry]);
  try {
    const original = probe.read('JSON.stringify(state.recentSessions)');
    const config = probe.read('JSON.stringify(state.serialConfig)');
    const connections = [];
    const saves = [];
    probe.sandbox.connectPort = async (options) => connections.push(options);
    probe.sandbox.requestJson = async (url, options) => {
      saves.push({ url, body: options.body });
      return { entry: { ...options.body, lastConnectedAt: '2026-01-01T00:00:00.000Z' } };
    };
    // Port scanning completes asynchronously; it must not overwrite the entry.
    probe.sandbox.loadModalPorts = async () => {
      await Promise.resolve();
      probe.read("nsModal.baudSelect.value = '115200'");
    };
    await probe.call('openRecentSessionModal', 'serial:/dev/ttyUSB9:57600');
    assert.equal(probe.read('nsModal.sessionType'), 'serial');
    assert.equal(probe.read('nsModal.selectedPort'), '/dev/ttyUSB9');
    assert.equal(probe.read('nsModal.baudSelect.value'), '57600');
    assert.equal(probe.read('nsModal.bytesizeSelect.value'), '7');
    assert.equal(probe.read('nsModal.paritySelect.value'), 'E');
    assert.equal(probe.read('nsModal.stopbitsSelect.value'), '2');
    assert.equal(probe.read('nsModal.lineSelect.value'), 'cr');
    assert.equal(probe.read('nsModal.rtsctsToggle.checked'), true);
    assert.equal(probe.read('nsModal.xonxoffToggle.checked'), true);
    assert.equal(probe.read('nsModal.connectBtn.disabled'), false);
    probe.call('closeNewSessionModal');
    assert.equal(connections.length, 0);
    assert.equal(probe.read('JSON.stringify(state.recentSessions)'), original);
    assert.equal(probe.read('JSON.stringify(state.serialConfig)'), config);

    await probe.call('openRecentSessionModal', 'serial:/dev/ttyUSB9:57600');
    assert.equal(probe.read('nsModal.title.textContent'), 'Edit Session');
    assert.equal(probe.read('nsModal.saveBtn.disabled'), false);
    probe.read("nsModal.baudSelect.value = '38400'; nsModal.lineSelect.value = 'lf'");
    await probe.call('connectFromModal');
    assert.equal(saves.length, 1);
    assert.match(saves[0].url, /^\/api\/recent-sessions\//);
    assert.equal(saves[0].body.baudrate, 38400);
    assert.equal(saves[0].body.lineEnding, 'lf');
    assert.equal(connections.length, 1);
    assert.equal(connections[0].portOverride, entry.port);
    assert.equal(connections[0].baudrate, 38400);
    assert.equal(connections[0].bytesize, 7);
    assert.equal(connections[0].parity, 'E');
    assert.equal(connections[0].stopbits, 2);
    assert.equal(connections[0].rtscts, true);
    assert.equal(connections[0].xonxoff, true);
    assert.equal(connections[0].lineEnding, 'lf');
  } finally {
    probe.cleanup();
  }
});

test('Save persists edited recent parameters without reconnecting', async () => {
  const entry = {
    type: 'serial', port: '/dev/ttyUSB9', baudrate: 57600, bytesize: 8,
    parity: 'N', stopbits: 1, lineEnding: 'cr', flowControl: { rtscts: false, xonxoff: false },
    connectionCount: 4,
  };
  const probe = await bootRecentEditor([entry]);
  try {
    const requests = [];
    let connections = 0;
    probe.sandbox.connectPort = async () => { connections += 1; };
    probe.sandbox.requestJson = async (url, options) => {
      requests.push({ url, method: options.method, body: options.body });
      return {
        entry: { ...entry, ...options.body, connectionCount: 4 },
      };
    };

    await probe.call('openRecentSessionModal', 'serial:/dev/ttyUSB9:57600');
    probe.read("nsModal.baudSelect.value = '38400'; nsModal.lineSelect.value = 'lf'");
    const saved = await probe.call('saveEditedRecentSession');

    assert.equal(saved, true);
    assert.equal(connections, 0);
    assert.equal(requests.length, 1);
    assert.equal(requests[0].method, 'PUT');
    assert.equal(requests[0].body.baudrate, 38400);
    assert.equal(requests[0].body.lineEnding, 'lf');
    assert.equal(requests[0].body.connectionCount, undefined, 'editing must not reset connection metadata');
    assert.equal(probe.read('state.recentSessions[0].baudrate'), 38400);
    assert.equal(probe.read('state.recentSessions[0].lineEnding'), 'lf');
    assert.equal(probe.read('nsModal.editingRecentKey'), '');
  } finally {
    probe.cleanup();
  }
});

test('SSH editor restores target and username, clears credentials, and connects edited parameters', async () => {
  const probe = await bootRecentEditor([{
    type: 'ssh', host: 'server', sshPort: 2222, username: 'root',
    command: 'exec "${SHELL:-/bin/sh}" -l',
  }]);
  try {
    probe.read("nsModal.sshPassword.value = 'old password'; nsModal.sshKeyFile.value = '/old/key'");
    const requests = [];
    probe.sandbox.requestJson = async (url, options) => {
      requests.push({ url, body: options.body });
      if (url.startsWith('/api/recent-sessions/')) {
        return { entry: { ...options.body, lastConnectedAt: '2026-01-01T00:00:00.000Z' } };
      }
      return { sessionId: 'new-ssh' };
    };
    for (const name of [
      'hydrateFileTransferFromSession', 'activateSessionById',
      'setBlockExpanded', 'hydrateExplorerFromActiveSsh',
    ]) probe.sandbox[name] = () => {};
    probe.sandbox.refreshSessions = async () => {};
    await probe.call('openRecentSessionModal', 'ssh:server:2222:root');
    assert.equal(probe.read('nsModal.sessionType'), 'ssh');
    assert.equal(probe.read('nsModal.sshHost.value'), 'server');
    assert.equal(probe.read('nsModal.sshPort.value'), '2222');
    assert.equal(probe.read('nsModal.sshUser.value'), 'root');
    assert.equal(probe.read('nsModal.sshAuthMethod.value'), 'password');
    assert.equal(probe.read('nsModal.sshPassword.value'), '');
    assert.equal(probe.read('nsModal.sshKeyFile.value'), '');
    assert.equal(probe.read('nsModal.sshCommand.value'), '');
    assert.equal(requests.length, 0);
    probe.read("nsModal.sshHost.value = 'edited'; nsModal.sshPassword.value = 'new password'");
    await probe.call('connectFromModal');
    assert.equal(requests.length, 2);
    assert.equal(requests[0].url, '/api/recent-sessions/ssh%3Aserver%3A2222%3Aroot');
    assert.equal(requests[0].body.host, 'edited');
    assert.equal(requests[1].url, '/api/ssh/connect');
    assert.equal(requests[1].body.host, 'edited');
    assert.equal(requests[1].body.port, 2222);
    assert.equal(requests[1].body.username, 'root');
    assert.equal(requests[1].body.password, 'new password');
    assert.equal(requests[1].body.command, 'exec "${SHELL:-/bin/sh}" -l');
  } finally {
    probe.cleanup();
  }
});

test('SSH entries without a username retain interactive login', async () => {
  const probe = await bootRecentEditor([{ type: 'ssh', host: 'server', command: 'htop' }]);
  try {
    await probe.call('openRecentSessionModal', 'ssh:server:22:');
    assert.equal(probe.read('nsModal.sshAuthMethod.value'), 'prompt');
    assert.equal(probe.read('nsModal.sshCommand.value'), 'htop');
  } finally {
    probe.cleanup();
  }
});

test('Telnet editor restores saved fields and clears stale values for another entry', async () => {
  const probe = await bootRecentEditor([
    { type: 'telnet', host: 'one', telnetPort: 2323, username: 'admin', command: 'sh',
      prompt: '> ', loginPrompt: 'User: ', passwordPrompt: 'Pass: ', encoding: 'latin-1' },
    { type: 'telnet', host: 'two', sshPort: 2023 },
  ]);
  try {
    probe.read("nsModal.telnetPassword.value = 'old password'");
    await probe.call('openRecentSessionModal', 'telnet:one:2323');
    assert.equal(probe.read('nsModal.sessionType'), 'telnet');
    assert.equal(probe.read('nsModal.telnetHost.value'), 'one');
    assert.equal(probe.read('nsModal.telnetPort.value'), '2323');
    assert.equal(probe.read('nsModal.telnetUser.value'), 'admin');
    assert.equal(probe.read('nsModal.telnetCommand.value'), 'sh');
    assert.equal(probe.read('nsModal.telnetPassword.value'), '');
    assert.equal(probe.read('nsModal.telnetPrompt.value'), '> ');
    assert.equal(probe.read('nsModal.telnetLoginPrompt.value'), 'User: ');
    assert.equal(probe.read('nsModal.telnetPasswordPrompt.value'), 'Pass: ');
    assert.equal(probe.read('nsModal.telnetEncoding.value'), 'latin-1');
    probe.call('closeNewSessionModal');
    await probe.call('openRecentSessionModal', 'telnet:two:23');
    assert.equal(probe.read('nsModal.telnetPort.value'), '2023');
    assert.equal(probe.read('nsModal.telnetUser.value'), '');
    assert.equal(probe.read('nsModal.telnetCommand.value'), '');
    assert.equal(probe.read('nsModal.telnetPrompt.value'), '# ');
    assert.equal(probe.read('nsModal.telnetEncoding.value'), 'utf-8');
    assert.equal(probe.read('nsModal.connectBtn.disabled'), true);
  } finally {
    probe.cleanup();
  }
});

test('an entry removed before editing does not open the modal', async () => {
  const probe = await bootRecentEditor([]);
  try {
    let opened = false;
    probe.sandbox.openNewSessionModal = async () => { opened = true; };
    await probe.call('openRecentSessionModal', 'ssh:missing:22:');
    assert.equal(opened, false);
  } finally {
    probe.cleanup();
  }
});
