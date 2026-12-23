const assert = require('assert/strict');
const fs = require('fs');
const path = require('path');
const test = require('node:test');

const { bootRenderer, appRoot } = require('./helpers/boot-renderer.js');

function mockElement(extra = {}) {
  return () => ({
    style: {},
    classList: { add() {}, remove() {}, toggle() {} },
    addEventListener() {},
    ...extra,
  });
}

test('local/agent session labels are rendered from their PTY metadata', async () => {
  const probe = bootRenderer({
    elements: {
      'terminal-session-tabs': mockElement({ innerHTML: '', addEventListener() {}, contains() { return true; } }),
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    probe.read(`
      state.sessionId = 'loc_1';
      state.sessionsCache = [
        { sessionId: 'loc_1', type: 'local', label: 'Local · bash', shell: '/bin/bash', state: 'connected' },
        { sessionId: 'agt_1', type: 'agent', label: 'Claude Code · COM5', shell: 'claude', state: 'running' },
      ];
    `);
    assert.equal(probe.call('liveSessionTargetName', { type: 'local', label: 'Local · bash' }), 'Local · bash');
    assert.equal(probe.call('liveSessionTargetName', { type: 'agent', label: 'Claude Code · COM5' }), 'Claude Code · COM5');
    const local = probe.call('terminalSessionDisplay', probe.read('state.sessionsCache[0]'), probe.read('state.sessionsCache'));
    const agent = probe.call('terminalSessionDisplay', probe.read('state.sessionsCache[1]'), probe.read('state.sessionsCache'));
    assert.match(local.displayText, /Local · bash/);
    assert.match(agent.displayText, /Claude Code · COM5/);
    assert.doesNotMatch(local.displayText, /@/);
  } finally {
    probe.cleanup();
  }
});

test('a local shell tab sends raw input to the local PTY endpoint', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    const calls = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      calls.push({ url, options });
      return { ok: true };
    };
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'loc_2', type: 'local', shell: '/bin/bash', state: 'connected' },
      ];
    `);
    await probe.call('sendRawDataNow', 'echo hi\\n', 'loc_2');
    assert.equal(calls.length, 1);
    assert.match(calls[0].url, /\/api\/local\/loc_2\/send-raw$/);
    assert.ok(calls[0].options.body.base64, 'raw PTY input must be base64 encoded');
  } finally {
    probe.cleanup();
  }
});

test('the Agent modal launches a board-scoped write agent with the selected approval policy', async () => {
  const fields = {
    'ns-agent-cli': mockElement({ value: 'claude' }),
    'ns-agent-target': mockElement({ value: '', innerHTML: '', disabled: false, options: [] }),
    'ns-agent-mode': mockElement({ value: 'write' }),
    'ns-agent-approval': mockElement({ value: 'all_writes' }),
    'ns-agent-ttl': mockElement({ value: '90' }),
    'ns-agent-cwd': mockElement({ value: '/tmp/work' }),
    'ns-agent-command': mockElement({ value: '' }),
    'ns-agent-args': mockElement({ value: '--model sonnet' }),
    'ns-agent-status': mockElement({ textContent: '', classList: { add() {}, remove() {}, toggle() {} } }),
    'ns-connect': mockElement({ disabled: false }),
  };
  const probe = bootRenderer({ elements: fields });
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    const calls = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      calls.push({ url, options });
      if (url === '/api/agent/launch') return { ok: true, session: { sessionId: 'agt_new' }, run: { runId: 'run_1', label: 'Claude Code · COM5' } };
      return {};
    };
    probe.sandbox.adoptOpenedSession = () => {};
    probe.sandbox.refreshSessions = async () => {};
    probe.sandbox.loadMcpAttachments = async () => {};
    probe.sandbox.appendTerminal = () => {};
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_1', type: 'serial', port: 'COM5', state: 'connected' },
        { sessionId: 'ser_2', type: 'serial', port: 'COM6', state: 'connected' },
      ];
    `);
    probe.call('switchNsSessionType', 'agent');
    assert.equal(probe.read('nsModal.agentTarget.value'), 'ser_1');
    probe.read(`nsModal.agentTarget.value = 'ser_2'; updateModalConnect();`);
    assert.equal(probe.read('nsModal.connectBtn.disabled'), false);
    await probe.call('launchAgentFromModal');
    const launch = calls.find((call) => call.url === '/api/agent/launch');
    assert.ok(launch, 'launch request was sent');
    assert.equal(launch.options.body.cli, 'claude');
    assert.equal(launch.options.body.sessionId, 'ser_2');
    assert.equal(launch.options.body.mode, 'write');
    assert.equal(launch.options.body.approvalPolicy, 'all_writes');
    assert.equal(launch.options.body.ttlMinutes, 90);
    assert.equal(launch.options.body.cwd, '/tmp/work');
    assert.deepEqual(Array.from(launch.options.body.args), ['--model', 'sonnet']);
  } finally {
    probe.cleanup();
  }
});

test('the new session markup exposes Local and Agent tabs and the header agent action', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  assert.match(html, /data-ns-type="local"/);
  assert.match(html, /data-ns-type="agent"/);
  assert.match(html, /id="ns-local-shell"/);
  assert.match(html, /id="ns-agent-target"/);
  assert.match(html, /id="header-launch-agent"/);
  assert.match(html, /id="terminal-approval-host"/);
  assert.match(html, /id="wm-today-text"/);
});

test('an inline terminal approval can allow an attachment and clears when answered', async () => {
  const handlers = {};
  const buttons = {
    '.terminal-approval-allow': { disabled: false, addEventListener(_event, handler) { handlers.allow = handler; } },
    '.terminal-approval-scope': { disabled: false, addEventListener(_event, handler) { handlers.scope = handler; } },
    '.terminal-approval-deny': { disabled: false, addEventListener(_event, handler) { handlers.deny = handler; } },
  };
  const host = {
    innerHTML: '',
    hidden: true,
    classList: {
      add() { host.hidden = true; },
      remove() { host.hidden = false; },
    },
    querySelectorAll() { return Object.values(buttons); },
    querySelector(selector) { return buttons[selector] || null; },
  };
  const probe = bootRenderer({
    elements: {
      'terminal-approval-host': () => host,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    const calls = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      calls.push({ url, options });
      return { ok: true, allowed: true, reason: 'allowed', scope: 'attachment' };
    };
    probe.sandbox.__payload = {
      type: 'agent.confirm_request',
      requestId: 'cfm_inline',
      agentId: 'atc_inline',
      sessionId: 'sess_1',
      command: 'AT+CSQ',
      risk: 'write',
      expiresInMs: 120000,
    };
    probe.read('state.agentLabels["atc_inline"] = "Claude · desk"');
    probe.read('state.inlineApprovals.set(__payload.requestId, __payload)');
    probe.call('renderTerminalApproval');
    assert.equal(host.hidden, false);
    assert.match(host.innerHTML, /AT\+CSQ/);
    assert.match(host.innerHTML, /Allow for this attachment/);
    assert.equal(typeof handlers.scope, 'function');
    handlers.scope();
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(calls.length, 1);
    assert.match(calls[0].url, /\/api\/agent\/atc_inline\/confirm$/);
    assert.deepEqual(
      { requestId: calls[0].options.body.requestId, allow: calls[0].options.body.allow, scope: calls[0].options.body.scope },
      { requestId: 'cfm_inline', allow: true, scope: 'attachment' },
    );
    assert.equal(probe.read('state.inlineApprovals.size'), 0);
    assert.equal(host.hidden, true);
  } finally {
    probe.cleanup();
  }
});
