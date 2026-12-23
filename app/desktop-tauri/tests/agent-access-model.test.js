const assert = require('node:assert/strict');
const test = require('node:test');
const model = require('../src/agent-access-model.js');

test('the packaged app loads the agent access model before the renderer', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const html = fs.readFileSync(path.join(__dirname, '..', 'src', 'index.html'), 'utf8');
  const model_ = html.indexOf('<script src="./agent-access-model.js"></script>');
  assert.ok(model_ > 0);
  assert.ok(model_ < html.indexOf('<script src="./renderer.js"></script>'));
});

const ctx = { labels: { atc_1: 'Claude · desk' }, portOf: (id) => (id === 's1' ? 'COM3' : '') };

test('a denied command never reads as an executed one', () => {
  const denied = model.describeActivity(
    { type: 'agent.command_denied', agentId: 'atc_1', sessionId: 's1', command: 'reboot', reason: 'user_denied', seq: 4 },
    ctx,
  );
  assert.equal(denied.tone, 'warn');
  assert.equal(denied.who, 'Claude · desk');
  assert.match(denied.title, /Not run · COM3/);
  assert.match(denied.detail, /you denied it/);
  assert.equal(denied.body, 'reboot');

  const timeout = model.describeActivity(
    { type: 'agent.command_denied', agentId: 'atc_1', command: 'reboot', reason: 'timeout' }, ctx,
  );
  assert.match(timeout.detail, /confirmation timed out/);
});

test('a command and its reply are described with port, size and why reading stopped', () => {
  const sent = model.describeActivity(
    { type: 'agent.command', agentId: 'atc_1', port: 'COM3', command: 'AT+CSQ' }, ctx,
  );
  assert.equal(sent.title, 'Sent · COM3');
  assert.equal(sent.body, 'AT+CSQ');
  assert.equal(sent.tone, 'info');

  const risky = model.describeActivity(
    { type: 'agent.command', agentId: 'atc_1', command: 'reboot', risk: 'reboot' }, ctx,
  );
  assert.equal(risky.tone, 'warn');
  assert.match(risky.detail, /Dangerous: reboot, confirmed/);

  const reply = model.describeActivity({
    type: 'agent.command_result', agentId: 'atc_1', port: 'COM3', responseBytes: 2048,
    elapsedMs: 1500, stoppedBy: 'quiet', response: '+CSQ: 20,99\r\nOK\r\n',
  }, ctx);
  assert.equal(reply.detail, 'Received 2.0 KB · 1.5 s · ended after the reply went quiet');
  assert.match(reply.body, /OK/);
});

test('attach and detach events carry the attachment id, and ports come from the event', () => {
  const attached = model.describeActivity({
    type: 'agent.attached', attachId: 'atc_9', mode: 'write', label: 'x', ports: ['COM3', 'COM5'],
    remote: { port: 38471 },
  }, { labels: { atc_9: 'Remote Claude' } });
  assert.equal(attached.agentId, 'atc_9');
  assert.equal(attached.who, 'Remote Claude');
  assert.equal(attached.title, 'Authorised · read + write');
  assert.equal(attached.detail, 'COM3, COM5 · remote (port 38471)');

  assert.equal(model.describeActivity({ type: 'agent.detached', attachId: 'atc_9', reason: 'expired' }).tone, 'warn');
  assert.equal(model.describeActivity({ type: 'agent.detached', attachId: 'atc_9', reason: 'detached' }).tone, 'info');
});

test('unknown agents are named, and the in-app task is not mistaken for an outside one', () => {
  assert.equal(model.agentName('agt_1', {}), 'Built-in AI');
  assert.equal(model.agentName('atc_7', {}), 'atc_7');
  assert.equal(model.isExternalAgentId('atc_7'), true);
  assert.equal(model.isExternalAgentId('agt_1'), false);
  assert.equal(model.isExternalAgentId(''), false);
});

test('merging keeps order, drops the overlap between the fetch and the live stream, and is bounded', () => {
  const a = [{ seq: 1 }, { seq: 2 }];
  const merged = model.mergeEntries(a, [{ seq: 2 }, { seq: 4 }, { seq: 3 }, { type: 'no seq' }]);
  assert.deepEqual(merged.map((e) => e.seq), [1, 2, 3, 4]);
  const many = Array.from({ length: model.MAX_ENTRIES + 10 }, (_, i) => ({ seq: i + 1 }));
  const bounded = model.mergeEntries([], many);
  assert.equal(bounded.length, model.MAX_ENTRIES);
  assert.equal(bounded[bounded.length - 1].seq, model.MAX_ENTRIES + 10);
});

test('the exported log is readable text with commands and replies indented under their line', () => {
  const text = model.entriesToText([
    { seq: 1, ts: '2026-01-01T00:00:00.000Z', type: 'agent.command', agentId: 'atc_1', port: 'COM3', command: 'AT' },
    { seq: 2, ts: '2026-01-01T00:00:01.000Z', type: 'agent.command_result', agentId: 'atc_1', port: 'COM3', responseBytes: 4, elapsedMs: 80, stoppedBy: 'quiet', response: 'OK\r\n' },
  ], ctx);
  const lines = text.split('\n');
  assert.equal(lines[0], '2026-01-01T00:00:00.000Z | Claude · desk | Sent · COM3');
  assert.equal(lines[1], '    AT');
  assert.match(lines[2], /^2026-01-01T00:00:01.000Z \| Claude · desk \| Reply · COM3 \| Received 4 B/);
  assert.equal(lines[3], '    OK');
});

test('an attachment is waiting until a call arrives: a configuration is not a connection', () => {
  const now = Date.parse('2026-01-01T01:00:00Z');
  const base = { expiresAt: '2026-01-01T02:00:00Z', toolCalls: 0 };
  assert.equal(model.describeAttachment(base, now).state, 'waiting');
  assert.equal(model.describeAttachment(base, now).remainingMinutes, 60);
  const active = model.describeAttachment({ ...base, toolCalls: 3, lastUsedAt: '2026-01-01T00:59:40Z' }, now);
  assert.equal(active.state, 'active');
  assert.match(active.text, /20 s ago/);
  const idle = model.describeAttachment({ ...base, toolCalls: 3, lastUsedAt: '2026-01-01T00:50:00Z' }, now);
  assert.equal(idle.state, 'idle');
  assert.match(idle.text, /10 min ago/);
});

test('only connected serial sessions can be authorised, the current one first', () => {
  const choices = model.sessionChoices([
    { sessionId: 'a', type: 'serial', state: 'connected', port: 'COM5', baudrate: 9600 },
    { sessionId: 'b', type: 'ssh', state: 'connected', port: '' },
    { sessionId: 'c', type: 'serial', state: 'closed', port: 'COM9' },
    { sessionId: 'd', type: 'serial', state: 'connected', port: 'COM3', baudrate: 115200 },
  ], 'd');
  assert.deepEqual(choices.map((c) => [c.sessionId, c.isCurrent]), [['d', true], ['a', false]]);
});

test('the attach request names exactly the ticked sessions and only asks for remote when chosen', () => {
  const local = model.buildAttachRequest({
    sessionIds: ['d', 'a'], mode: 'read', label: ' desk ', ttlMinutes: '30', where: 'local',
    remotePort: '9', remoteHost: 'ignored',
  });
  assert.deepEqual(local, { sessionId: 'd', sessionIds: ['d', 'a'], mode: 'read', label: 'desk', ttlMinutes: 30, language: 'en' });

  const chinese = model.buildAttachRequest({
    sessionIds: ['d'], mode: 'read', language: 'zh-CN', where: 'local',
  });
  assert.equal(chinese.language, 'zh');

  const remote = model.buildAttachRequest({
    sessionIds: ['d'], mode: 'write', where: 'remote', remotePort: '', remoteHost: 'dev-box',
  });
  assert.equal(remote.mode, 'write');
  assert.deepEqual(remote.remote, { enabled: true, port: undefined, sshHost: 'dev-box' });
});

test('the link and the sentence to hand it over come first; a remote agent also gets the tunnel', () => {
  const links = { prompt: 'read http://x/agent/t', mcpAddCommand: 'claude mcp add --transport http probeterm http://x/mcp/t' };
  const local = model.setupSteps({ links, command: 'claude --mcp-config f', remote: null });
  assert.deepEqual(local.map((s) => s.id), ['prompt', 'mcp', 'launch']);
  assert.match(local[0].title, /^1\. /);
  assert.equal(local[0].text, links.prompt);

  const remote = model.setupSteps({
    links,
    remote: { sshCommand: 'ssh -R', sshConfig: 'Host x', verifyCommand: 'curl' },
  });
  assert.deepEqual(remote.map((s) => s.id), ['tunnel', 'prompt', 'mcp', 'verify']);
  assert.match(remote[0].text, /ssh -R/);
  assert.match(remote[0].text, /Host x/);
  assert.match(remote[3].title, /^4\. /);
});

test('only connected SSH sessions can carry the one-click tunnel', () => {
  const choices = model.sshChoices([
    { sessionId: 's1', type: 'ssh', state: 'connected', host: 'dev', username: 'me', sshPort: 22 },
    { sessionId: 's2', type: 'ssh', state: 'closed', host: 'old' },
    { sessionId: 's3', type: 'ssh', state: 'connected', host: 'lab', sshPort: 2222 },
    { sessionId: 'p', type: 'serial', state: 'connected', port: 'COM5' },
  ]);
  assert.deepEqual(choices, [
    { sessionId: 's1', label: 'me@dev' },
    { sessionId: 's3', label: 'lab:2222' },
  ]);
});

test('an automatic tunnel replaces the manual ssh -R steps with a verified status', () => {
  const request = model.buildAttachRequest({
    sessionIds: ['d'], mode: 'write', where: 'remote', sshSessionId: 's1', remoteHost: 'ignored',
  });
  assert.deepEqual(request.remote, { enabled: true, sshSessionId: 's1', port: undefined });

  const links = { prompt: 'read http://127.0.0.1:40001/agent/t', mcpAddCommand: 'claude mcp add x' };
  const result = {
    links,
    command: 'claude --mcp-config f',
    remote: {
      sshCommand: 'ssh -R', sshConfig: 'Host x', verifyCommand: 'curl',
      automatic: { sshSessionId: 's1', host: 'dev', port: 40001 },
    },
    tunnelCheck: { status: 'ok' },
  };
  assert.deepEqual(model.setupSteps(result).map((s) => s.id), ['prompt', 'mcp']);
  const ok = model.tunnelStatus(result);
  assert.equal(ok.tone, 'ok');
  assert.match(ok.text, /127\.0\.0\.1:40001 on dev/);
  assert.match(ok.text, /verified from Linux/);

  const failed = model.tunnelStatus({ ...result, tunnelCheck: { status: 'failed' } });
  assert.equal(failed.tone, 'error');
  assert.match(failed.text, /AllowTcpForwarding/);
  assert.equal(model.tunnelStatus({ links, remote: { sshCommand: 'ssh -R' } }), null);

  const row = model.describeActivity({ seq: 1, type: 'agent.detached', attachId: 'att_1', reason: 'tunnel_closed' });
  assert.equal(row.tone, 'warn');
  assert.match(row.detail, /SSH session carrying the tunnel ended/);
});

test('a live access change is logged with the new mode', () => {
  const row = model.describeActivity({ seq: 2, type: 'agent.mode_changed', attachId: 'att_1', mode: 'read' });
  assert.equal(row.title, 'Access changed · read-only');
  assert.equal(row.tone, 'info');
});

test('a port-scope change keeps the link and says which ports are now shared', () => {
  const row = model.describeActivity({
    seq: 2,
    type: 'agent.scope_changed',
    attachId: 'att_1',
    ports: ['COM3', 'COM5'],
    addedSessionIds: ['s5'],
    removedSessionIds: [],
  });
  assert.equal(row.title, 'Port access changed');
  assert.equal(row.detail, 'COM3, COM5 · added 1 · same link');
  assert.equal(model.describeActivity({
    type: 'agent.command_denied', reason: 'scope_changed', command: 'AT',
  }).detail, 'port access changed');
});

test('a renewal is logged as needing no new hand-over', () => {
  const row = model.describeActivity({ seq: 3, type: 'agent.extended', attachId: 'att_1', expiresAt: '2026-12-07T10:00:00Z' });
  assert.equal(row.title, 'Access extended');
  assert.match(row.detail, /^Until .+ · same link, no new hand-over$/);
});

test('a port update sends the complete selected scope and can clear notes', () => {
  const request = model.buildScopeUpdateRequest({
    sessionIds: ['s1', 's2'], notes: { s1: ' image A ', s2: '', s9: 'not selected' }, label: ' Claude ',
  });
  assert.deepEqual(request, {
    sessionIds: ['s1', 's2'], portNotes: { s1: 'image A' }, label: 'Claude',
  });
  assert.deepEqual(model.buildScopeUpdateRequest({ sessionIds: ['s1'] }), {
    sessionIds: ['s1'], portNotes: {},
  });
});

test('the setup link is the one thing to paste, with the full prompt kept as a fallback', () => {
  const links = {
    guideUrl: 'http://127.0.0.1:1/agent/token',
    handover: 'full block',
    prompt: 'read it',
    mcpAddCommand: 'claude mcp add x',
  };
  const steps = model.setupSteps({ links, remote: { automatic: { port: 1 } } });
  assert.deepEqual(steps.map((s) => s.id), ['link', 'handover', 'mcp']);
  assert.equal(steps[0].primary, true);
  assert.match(steps[0].text, /Use ProbeTerm for this task/);
  assert.match(steps[0].text, /\/agent\/token/);
  assert.equal(steps[1].text, 'full block');
});

test('port notes travel with the request only for ticked ports and label every row', () => {
  const request = model.buildAttachRequest({
    sessionIds: ['s1', 's2'], mode: 'write', where: 'local',
    notes: { s1: ' image A ', s2: '', s9: 'not ticked' },
  });
  assert.deepEqual(request.portNotes, { s1: 'image A' });
  assert.equal(model.buildAttachRequest({ sessionIds: ['s1'], where: 'local' }).portNotes, undefined);

  const noted = { ...ctx, noteOf: (id) => (id === 's1' ? 'image A' : '') };
  const row = model.describeActivity(
    { type: 'agent.command', agentId: 'atc_1', sessionId: 's1', command: 'AT', seq: 1 }, noted,
  );
  assert.equal(row.title, 'Sent · COM3 (image A)');
});

test('an AI Trace entry names time, agent and port, with the payload indented', () => {
  const text = model.traceText(
    { type: 'agent.command_result', agentId: 'atc_1', sessionId: 's1', ts: '2026-01-01T10:00:00',
      response: 'OK\r\nREADY\r\n', responseBytes: 11, stoppedBy: 'quiet', seq: 2 },
    ctx,
  );
  assert.match(text, /^\[agent 10:00:00\] · Claude · desk · Reply · COM3 · Received 11 B/);
  assert.match(text, /\n {4}OK\n {4}READY$/);
});
