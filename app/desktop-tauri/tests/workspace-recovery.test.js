const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function storage() {
  const values = new Map();
  return {
    getItem: (key) => values.has(key) ? values.get(key) : null,
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
    values,
  };
}

test('workspace recovery records targets, split panes and a redacted log tail', async () => {
  const local = storage();
  const probe = bootRenderer({ localStorage: local });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionsCache = [
        {sessionId:'s1', type:'serial', port:'COM7', baudrate:115200, state:'connected', boardId:'bench_a'},
        {sessionId:'s2', type:'ssh', host:'bench.example', sshPort:22, username:'root', command:'exec sh -l', state:'connected'}
      ];
      state.sessionId = 's1';
      state.activeTab = 'terminal';
      state.terminalText = 'boot ok\\npassword=secret\\n';
      state.terminalSplit = {enabled:true, orientation:'row', panes:['s1','s2'], sizes:[0.5,0.5]};
    `);
    const snapshot = JSON.parse(probe.read('JSON.stringify(workspaceRecoverySnapshot())'));
    assert.equal(snapshot.version, 1);
    assert.equal(snapshot.sessions.length, 2);
    assert.equal(snapshot.activeKey, snapshot.sessions[0].key);
    assert.equal(snapshot.split.panes.length, 2);
    assert.match(snapshot.sessions[0].tail, /password=\*\*\*/);
    assert.doesNotMatch(snapshot.sessions[0].tail, /secret/);
  } finally {
    probe.cleanup();
  }
});

test('automatic restore reconnects a saved serial target and restores its layout', async () => {
  const local = storage();
  const probe = bootRenderer({ localStorage: local });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    local.setItem('probeterm.workspaceRecoveryPolicy', 'auto');
    local.setItem('probeterm.workspaceRecovery.v1', JSON.stringify({
      version: 1,
      savedAt: '2026-12-21T00:00:00.000Z',
      activeTab: 'terminal',
      activeKey: 'serial:COM7:115200:0',
      sessions: [
        {
          key: 'serial:COM7:115200:0', type: 'serial', port: 'COM7', baudrate: 115200,
          bytesize: 8, parity: 'N', stopbits: 1, lineEnding: 'crlf', tail: 'old boot',
        },
        {
          key: 'ssh:bench.example:22:root:1', type: 'ssh', host: 'bench.example', sshPort: 22,
          username: 'root', command: 'exec sh -l', tail: 'shell prompt',
        },
      ],
      split: { enabled: true, orientation: 'column', panes: ['serial:COM7:115200:0', 'ssh:bench.example:22:root:1'], sizes: [0.5, 0.5] },
    }));
    const calls = [];
    probe.sandbox.requestJson = async (url, options) => {
      calls.push({ url, body: options?.body });
      if (url === '/api/serial/connect') {
        return { sessionId: 'restored_serial', type: 'serial', port: 'COM7', baudrate: 115200, state: 'connected' };
      }
      if (url === '/api/ssh/connect') {
        return { sessionId: 'restored_ssh', type: 'ssh', host: 'bench.example', sshPort: 22, state: 'connecting' };
      }
      return {};
    };
    await probe.call('restoreWorkspaceIfNeeded');
    assert.deepEqual(calls.map((call) => call.url), ['/api/serial/connect', '/api/ssh/connect']);
    assert.equal(calls[1].body.promptLogin, true, 'remote auth is never fabricated');
    assert.equal(probe.read('state.sessionId'), 'restored_serial');
    assert.equal(probe.read('state.terminalSplit.enabled'), true);
    assert.equal(probe.read('state.terminalSplit.orientation'), 'column');
    assert.deepEqual(JSON.parse(probe.read('JSON.stringify(state.terminalSplit.panes)')), ['restored_serial', 'restored_ssh']);
    assert.match(probe.read(`terminalMap.get('restored_serial')?.text || ''`), /previous ProbeTerm window/);
  } finally {
    probe.cleanup();
  }
});

test('the first restored port keeps its own tail when its reconnect becomes selected early', async () => {
  const local = storage();
  const probe = bootRenderer({ localStorage: local });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    local.setItem('probeterm.workspaceRecoveryPolicy', 'auto');
    local.setItem('probeterm.workspaceRecovery.v1', JSON.stringify({
      version: 1,
      savedAt: '2026-12-22T00:00:00.000Z',
      activeTab: 'terminal',
      activeKey: 'ssh:bench.example:22:root:1',
      sessions: [
        {
          key: 'serial:COM7:115200:0', type: 'serial', port: 'COM7', baudrate: 115200,
          bytesize: 8, parity: 'N', stopbits: 1, lineEnding: 'crlf', tail: 'debug-before-close',
        },
        {
          key: 'ssh:bench.example:22:root:1', type: 'ssh', host: 'bench.example', sshPort: 22,
          username: 'root', command: 'exec sh -l', tail: 'ssh-before-close',
        },
      ],
      split: { enabled: false, orientation: 'row', panes: [], sizes: [] },
    }));
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') {
        // A live serial.data or session.state event can select the first
        // reconnected session before its POST response returns.
        probe.read("state.sessionId = 'restored_serial'");
        return { sessionId: 'restored_serial', type: 'serial', port: 'COM7', state: 'connected' };
      }
      if (url === '/api/ssh/connect') {
        return { sessionId: 'restored_ssh', type: 'ssh', host: 'bench.example', sshPort: 22, state: 'connecting' };
      }
      return {};
    };
    await probe.call('restoreWorkspaceIfNeeded');
    assert.match(probe.read(`terminalMap.get('restored_serial')?.text || ''`), /debug-before-close/);
    assert.match(probe.read(`terminalMap.get('restored_ssh')?.text || ''`), /ssh-before-close/);
    assert.equal(probe.read('state.sessionId'), 'restored_ssh');
    assert.doesNotMatch(probe.read('state.terminalText'), /debug-before-close/);
  } finally {
    probe.cleanup();
  }
});

test('a unique stable USB identity may move from the saved port to a new COM name', async () => {
  const local = storage();
  const probe = bootRenderer({ localStorage: local });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    local.setItem('probeterm.workspaceRecoveryPolicy', 'auto');
    local.setItem('probeterm.workspaceRecovery.v1', JSON.stringify({
      version: 1,
      savedAt: '2026-12-21T00:00:00.000Z',
      activeTab: 'terminal',
      activeKey: 'serial:COM7:115200:0',
      sessions: [{
        key: 'serial:COM7:115200:0', type: 'serial', port: 'COM7', baudrate: 115200,
        bytesize: 8, parity: 'N', stopbits: 1, lineEnding: 'crlf', tail: 'old boot',
        identity: [{ vid: '2c7c', pid: '6005', serial: 'device-serial' }],
      }],
      split: { enabled: false, orientation: 'row', panes: [], sizes: [] },
    }));
    const attempts = [];
    probe.sandbox.requestJson = async (url, options) => {
      if (url === '/api/serial/connect') {
        attempts.push(options.body.port);
        if (options.body.port === 'COM7') throw new Error('COM7 is gone');
        return { sessionId: 'moved_board', type: 'serial', port: options.body.port, state: 'connected' };
      }
      if (url.startsWith('/api/serial/ports')) {
        return { ports: [{ device: 'COM7' }, { device: 'COM9', vid: '2C7C', pid: '6005', serialNumber: 'device-serial' }] };
      }
      return {};
    };
    await probe.call('restoreWorkspaceIfNeeded');
    assert.deepEqual(attempts, ['COM7', 'COM9']);
    assert.equal(probe.read('state.sessionId'), 'moved_board');
  } finally {
    probe.cleanup();
  }
});


test('the startup recovery policy is available in Settings and stays in sync', async () => {
  const local = storage();
  const settingsPolicy = { value: 'ask', addEventListener() {} };
  const memoryPolicy = { value: 'ask', addEventListener() {} };
  const probe = bootRenderer({
    localStorage: local,
    elements: {
      'setting-workspace-recovery-policy': () => settingsPolicy,
      'wm-restore-policy': () => memoryPolicy,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('setWorkspaceRecoveryPolicy', 'auto');
    assert.equal(settingsPolicy.value, 'auto');
    assert.equal(memoryPolicy.value, 'auto');
    assert.equal(local.getItem('probeterm.workspaceRecoveryPolicy'), 'auto');

    local.setItem('probeterm.workspaceRecovery.v1', '{"version":1}');
    probe.call('setWorkspaceRecoveryPolicy', 'off');
    assert.equal(settingsPolicy.value, 'off');
    assert.equal(memoryPolicy.value, 'off');
    assert.equal(local.getItem('probeterm.workspaceRecovery.v1'), null);
  } finally {
    probe.cleanup();
  }
});

test('serial output schedules a recovery save that keeps the recent debug log', async () => {
  const local = storage();
  const probe = bootRenderer({ localStorage: local });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    local.setItem('probeterm.workspaceRecoveryPolicy', 'auto');
    const timers = [];
    probe.sandbox.setTimeout = (fn, delay) => {
      timers.push({ fn, delay });
      return timers.length;
    };
    probe.sandbox.clearTimeout = () => {};
    probe.read(`
      workspaceRecoveryTimer = null;
      state.sessionsCache = [{sessionId:'debug', type:'serial', port:'COM7', baudrate:115200, state:'connected'}];
      state.sessionId = 'debug';
      state.activeTerminalKey = 'debug';
      createSessionTerminal('debug', 'COM7');
      state.terminalText = '';
      enqueueTerminalData('debug', 'U-Boot 2024.01\\r\\nDRAM: 2 GiB\\r\\n');
    `);
    probe.call('flushTerminalDataQueue');
    const recoveryTimer = timers.find((timer) => timer.delay === 1500);
    assert.ok(recoveryTimer, 'streaming output must schedule a delayed snapshot save');
    recoveryTimer.fn();
    const snapshot = JSON.parse(local.getItem('probeterm.workspaceRecovery.v1'));
    assert.match(snapshot.sessions[0].tail, /U-Boot 2024\.01/);
    assert.match(snapshot.sessions[0].tail, /DRAM: 2 GiB/);
  } finally {
    probe.cleanup();
  }
});
