// Auto Reply: what fires, when it fires, and what it must never do.
//
// The feature types into the device, so these tests are as much about the
// guards as the feature: no answer without a response, no answer without the
// user pressing Enter (unless the rule was armed), no answer to the device's
// echo of the last answer, nothing sent once the session the rule matched is
// gone, and the response never written into the transcript.

const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// Captures the send endpoints rather than reaching a server. `requestJson`
// calls fetch with a URL and a JSON body, so the pair is enough to say what
// would have reached the device.
function captureSends(probe) {
  const calls = [];
  probe.sandbox.fetch = (url, options) => {
    calls.push({ url: String(url), body: options?.body ? JSON.parse(options.body) : null });
    return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({ ok: true }) });
  };
  return calls;
}

// `autoSend` defaults to true here so these tests exercise the send engine
// itself; the confirmation path has its own helper below and its own tests.
function bootConfigured(rules, { sessionId = 'sess_1', enabled = true, autoSend = true } = {}) {
  const probe = bootRenderer();
  const calls = captureSends(probe);
  probe.read(`state.sessionId = ${JSON.stringify(sessionId)};`);
  const seeded = rules.map((rule) => ({ autoSend, ...rule }));
  probe.read(`state.autoReply.rules = ${JSON.stringify(seeded)}.map(autoReplySeedRule);`);
  if (enabled) { probe.read('state.autoReply.enabled = true'); }
  return { probe, calls };
}

// A rule that has not been armed: the match only shows a hint and waits.
function bootWaiting(rules, { sessionId = 'sess_1', enabled = true } = {}) {
  const probe = bootRenderer();
  const calls = captureSends(probe);
  probe.read(`state.sessionId = ${JSON.stringify(sessionId)};`);
  // No `autoSend` here at all: the default has to be "wait for Enter", and a
  // helper that armed them would hide a regression in that default.
  probe.read(`state.autoReply.rules = ${JSON.stringify(rules)}.map(autoReplySeedRule);`);
  if (enabled) { probe.read('state.autoReply.enabled = true'); }
  return { probe, calls };
}

// The line assembler is fed the raw chunk the device sent, as
// flushTerminalDataQueue does.
const feed = (probe, text) => probe.call('autoReplyFeedRaw', text);

// What the xterm onData handler does with a keystroke. Returns whether the key
// was consumed (and therefore never reached the device as typed input).
const pressKey = (probe, data) => probe.call('autoReplyHandlePendingKey', data);

// Only the device writes: boot and profile traffic share the same fetch stub.
const sendCalls = (calls) => calls.filter((call) => /\/send-raw$/.test(call.url));
const sentBytes = (calls) => sendCalls(calls).map((call) => Buffer.from(call.body.base64, 'base64').toString('utf8'));

// The terminal the hint is drawn on. The renderer reaches it through the
// module-level `xterm`, so it is assigned the same way activateSessionTerminal
// would. Container stubs answer writes with nothing, so the hint is otherwise
// unobservable. The write queue waits for the applied callback, so the stub
// calls it synchronously, the way xterm does for an already-open terminal.
function attachTerminal(probe) {
  const writes = [];
  probe.sandbox.autoReplyTestTerminal = {
    probexRawWrite(text, onApplied) {
      writes.push(String(text));
      onApplied?.();
    },
    write(text, onApplied) {
      writes.push(String(text));
      onApplied?.();
    },
  };
  probe.read('xterm = autoReplyTestTerminal');
  return writes;
}

function pendingElement() {
  const classes = new Set(['hidden']);
  return {
    textContent: '',
    classList: {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
    },
  };
}

test('a prompt with no trailing newline is answered, not waited on', (t) => {
  // The whole reason the tail is matched: a login prompt is printed and the
  // device then waits, so a rule that only saw complete lines would never fire.
  const { probe, calls } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'UniHALO login: ');
  assert.equal(sendCalls(calls).length, 1, 'the unfinished tail must be matched');
  assert.match(sendCalls(calls)[0].url, /\/api\/serial\/sess_1\/send-raw$/);
  assert.equal(Buffer.from(sendCalls(calls)[0].body.base64, 'base64').toString('utf8'), 'root\r');
});

test('a prompt that arrives in pieces fires once', async (t) => {
  // Transports split wherever they like. Without per-line dedupe, `login` then
  // `:` would answer twice, and the second answer would land in the password
  // field.
  const { probe, calls } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'UniHALO log');
  assert.equal(sendCalls(calls).length, 0, 'half a pattern must not match');
  feed(probe, 'in: ');
  assert.equal(sendCalls(calls).length, 1, 'the completing piece fires the rule');
  feed(probe, ' ');
  assert.equal(sendCalls(calls).length, 1, 'growing the same line must not fire again');
  await delay(10);
});

test('a line that completes later does not fire a second time', async (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'Password:', response: 'secret\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'Password: ');
  assert.equal(sendCalls(calls).length, 1);
  feed(probe, '\r\nWelcome\r\n');
  assert.equal(sendCalls(calls).length, 1, 'the completed line is the same line');
  await delay(10);
});

test('the next prompt on a new line fires again', async (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'Password:', response: 'secret\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'Password: ');
  feed(probe, '\r\n');
  feed(probe, 'Password: ');
  // Sends to one session go out one after another.
  await delay(10);
  assert.equal(sendCalls(calls).length, 2, 'a fresh line is a fresh prompt');
});

test('an echo of the last response is not answered', async (t) => {
  // `root` -> `root\n` matches its own reply. Without the echo guard this rule
  // answers the echo, which echoes again: a runaway that types forever.
  const { probe, calls } = bootConfigured([{ pattern: 'root', response: 'root\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'root prompt ');
  assert.equal(sendCalls(calls).length, 1);
  feed(probe, '\r\nroot\r\n');
  assert.equal(sendCalls(calls).length, 1, 'the device echoing the reply must not match the rule');
  await delay(10);
});

test('an echo of a multi-line response is suppressed line by line', async (t) => {
  const { probe, calls } = bootConfigured([{
    pattern: 'password',
    response: 'enable\\npassword\\n',
  }]);
  t.after(() => probe.cleanup());

  feed(probe, 'password: ');
  assert.equal(sendCalls(calls).length, 1);
  feed(probe, '\r\nenable\r\npassword\r\n');
  assert.equal(sendCalls(calls).length, 1,
    'the echoed password line must not trigger the rule that sent it');
});

test('an empty response never fires, but the global switch can be enabled before rules are ready', (t) => {
  // The two password rules load disabled with no response precisely so this
  // holds: the feature must never send an empty line at a prompt.
  const { probe, calls } = bootConfigured([
    { pattern: 'Password:', response: '', enabled: true },
  ]);
  t.after(() => probe.cleanup());

  feed(probe, 'Password: ');
  assert.equal(sendCalls(calls).length, 0, 'a rule with nothing to send stays silent');

  probe.read('state.autoReply.enabled = false');
  probe.call('autoReplySetEnabled', true);
  assert.equal(probe.read('state.autoReply.enabled'), true);
  assert.equal(probe.read('els.settingAutoReplyStatus.textContent'), 'On - waiting for rules');
});

test('a disabled rule stays quiet while its neighbours still answer', (t) => {
  const { probe, calls } = bootConfigured([
    { pattern: 'login:', response: 'root\\n', enabled: false },
    { pattern: 'Password:', response: 'pw\\n', enabled: true },
  ]);
  t.after(() => probe.cleanup());

  feed(probe, 'login: ');
  assert.equal(sendCalls(calls).length, 0);
  feed(probe, '\r\nPassword: ');
  assert.equal(sendCalls(calls).length, 1);
  assert.equal(Buffer.from(sendCalls(calls)[0].body.base64, 'base64').toString('utf8'), 'pw\r');
});

test('with the master switch off nothing is watched', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }], { enabled: false });
  t.after(() => probe.cleanup());

  feed(probe, 'login: ');
  assert.equal(sendCalls(calls).length, 0);
  assert.equal(probe.read('state.autoReply.line'), '', 'an off feature must not assemble lines');
});

test('regex rules match as written, and an invalid one is inert', (t) => {
  const { probe, calls } = bootConfigured([
    { pattern: '^\\[\\d+\\] password', isRegex: true, response: 'pw\\n' },
  ]);
  t.after(() => probe.cleanup());

  feed(probe, 'nope\r\n[42] password: ');
  assert.equal(sendCalls(calls).length, 1);

  probe.read('state.autoReply.rules = [{ pattern: "([", isRegex: true, response: "x\\\\n", enabled: true, autoSend: true }].map(autoReplySeedRule);');
  probe.read('state.autoReply.fired = new Set(); state.autoReply.line = ""');
  feed(probe, '([\r\n');
  assert.equal(sendCalls(calls).length, 1, 'a malformed expression must not send on a guessed match');
});

test('plain rules are case-insensitive unless the rule opts in', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'Press ENTER', response: '\\n' }]);
  t.after(() => probe.cleanup());

  feed(probe, 'press enter to continue');
  assert.equal(sendCalls(calls).length, 1);
  assert.equal(Buffer.from(sendCalls(calls)[0].body.base64, 'base64').toString('utf8'), '\r');
});

test('a delayed rule sends after its delay, and not if the switch is turned off', async (t) => {
  // The harness has no setTimeout of its own, so this one is supplied: the
  // delay is the feature, and asserting on it needs a timer that fires.
  const timers = [];
  const probe = bootRenderer();
  probe.sandbox.setTimeout = (fn, ms) => {
    const timer = { fn, ms, cleared: false };
    timers.push(timer);
    return timer;
  };
  probe.sandbox.clearTimeout = (timer) => { if (timer) { timer.cleared = true; } };
  t.after(() => probe.cleanup());

  const calls = captureSends(probe);
  probe.read('state.sessionId = "sess_1"');
  probe.read('state.autoReply.rules = [{ pattern: "boot>", response: "go\\\\n", delayMs: 250, enabled: true, autoSend: true }].map(autoReplySeedRule);');
  probe.read('state.autoReply.enabled = true');

  probe.call('autoReplyFeedRaw', 'boot> ');
  assert.equal(sendCalls(calls).length, 0, 'a delayed rule must not send immediately');
  assert.equal(timers.length, 1);
  assert.equal(timers[0].ms, 250);

  timers[0].fn();
  assert.equal(sendCalls(calls).length, 1, 'the delayed send goes out when the timer fires');
  assert.equal(Buffer.from(sendCalls(calls)[0].body.base64, 'base64').toString('utf8'), 'go\r');

  // A second fire, then the switch goes off before its timer runs.
  probe.call('autoReplyFeedRaw', '\r\nboot> ');
  assert.equal(timers.length, 2);
  probe.read('state.autoReply.enabled = false');
  timers[1].fn();
  assert.equal(sendCalls(calls).length, 1, 'a reply waiting out its delay must not outlive the switch');
});

test('a reply waiting out its delay does not follow the user to another session', (t) => {
  const timers = [];
  const probe = bootRenderer();
  probe.sandbox.setTimeout = (fn, ms) => {
    const timer = { fn, ms };
    timers.push(timer);
    return timer;
  };
  t.after(() => probe.cleanup());

  const calls = captureSends(probe);
  probe.read('state.sessionId = "sess_1"');
  probe.read('state.autoReply.rules = [{ pattern: "boot>", response: "go", delayMs: 100, enabled: true, autoSend: true }].map(autoReplySeedRule);');
  probe.read('state.autoReply.enabled = true');
  probe.call('autoReplyFeedRaw', 'boot> ');

  probe.read('state.sessionId = "sess_2"');
  timers[0].fn();
  assert.equal(sendCalls(calls).length, 0, 'the match belonged to sess_1, and sess_1 is not the active stream');
});

test('closing the session resets its stream but preserves the global switch', (t) => {
  const { probe } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());

  probe.call('autoReplyStopForSession', 'session closed');
  assert.equal(probe.read('state.autoReply.enabled'), true);
  assert.equal(probe.read('state.autoReply.line'), '');
  assert.match(probe.read('state.terminalText'), /\[auto-reply\] Stream stopped: session closed\./);
});

test('the response is never written to the transcript', (t) => {
  // The transcript can be exported, copied and pasted into a ticket. A
  // password rule's response must not end up there as a side effect of the
  // feature reporting what it did.
  const { probe } = bootConfigured([{ pattern: 'Password:', response: 's3cret!\\n' }]);
  t.after(() => probe.cleanup());
  probe.read('state.terminalText = ""');

  feed(probe, 'Password: ');
  const text = probe.read('state.terminalText');
  assert.doesNotMatch(text, /s3cret!/, 'the response must not reach the transcript');
  assert.match(text, /\[auto-reply\] Matched "Password:" — sent 8 byte\(s\)\./);
});

test('rules round-trip through readAppSettings and applyAppSettings', async (t) => {
  // saveProfile() replaces the settings object wholesale, so a rule list that
  // readAppSettings() forgets is erased the next time anything else saves.
  const probe = bootRenderer();
  t.after(() => probe.cleanup());
  await delay(60);

  probe.read('state.autoReply.rules = [{ pattern: "login:", response: "root\\\\n", isRegex: false, caseSensitive: true, delayMs: 120, enabled: false }].map(autoReplySeedRule)');

  const settings = probe.call('readAppSettings');
  const savedRule = JSON.parse(JSON.stringify(settings.autoReplyRules[0]));
  assert.match(savedRule.id, /^ar_/);
  assert.equal(savedRule.pattern, 'login:');
  assert.equal(savedRule.response, 'root\\n');
  assert.equal(savedRule.isRegex, false);
  assert.equal(savedRule.caseSensitive, true);
  assert.equal(savedRule.delayMs, 120);
  assert.equal(savedRule.enabled, false);
  assert.equal(savedRule.autoSend, false);
  assert.equal(savedRule.replies.length, 1);
  assert.match(savedRule.replies[0].id, /^arr_/);
  assert.equal(savedRule.replies[0].response, 'root\\n');
  assert.equal(settings.autoReplyEnabled, false);

  probe.call('applyAppSettings', {
    autoReplyRules: [{ pattern: 'Password:', response: 'pw\\n', isRegex: false, caseSensitive: false, delayMs: 0, enabled: true }],
  });
  assert.equal(probe.read('state.autoReply.rules.length'), 1);
  assert.equal(probe.read('state.autoReply.rules[0].pattern'), 'Password:');
  assert.equal(probe.read('state.autoReply.rules[0].autoSend'), false,
    'a rule from an older profile waits for Enter like a new one');
  assert.equal(probe.read('state.autoReply.enabled'), false,
    'legacy profiles without an explicit global opt-in stay off');
});

test('settings and sidebar share a persisted global switch, restored on a fresh boot', async (t) => {
  const handlers = {};
  const checkbox = (id) => ({
    checked: false,
    addEventListener(event, handler) { handlers[`${id}:${event}`] = handler; },
  });
  const sidebar = checkbox('sidebar');
  const settings = checkbox('settings');
  const probe = bootRenderer({
    elements: {
      'auto-reply-enabled': () => sidebar,
      'setting-auto-reply-enabled': () => settings,
    },
  });
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.autoReply.rules = [{ pattern: "login:", response: "root\\\\n" }].map(autoReplySeedRule)');
  const calls = captureSends(probe);

  settings.checked = true;
  handlers['settings:change']();
  await delay(10);
  assert.equal(sidebar.checked, true);
  const saved = calls.find((call) => call.url.endsWith('/api/profile')).body;
  assert.equal(saved.settings.autoReplyEnabled, true);

  const restored = bootRenderer({
    fetch: () => Promise.resolve({ ok: true, json: () => Promise.resolve(saved) }),
  });
  t.after(() => restored.cleanup());
  await delay(60);
  assert.equal(restored.read('state.autoReply.enabled'), true);
  assert.equal(restored.call('readAppSettings').autoReplyEnabled, true);
  restored.read('state.sessionId = "new_session"');
  const sends = captureSends(restored);
  feed(restored, 'login: ');
  assert.equal(sendCalls(sends).length, 0, 'a restored rule still waits for Enter');
  pressKey(restored, '\r');
  assert.equal(sendCalls(sends).length, 1, 'a new session uses the restored global setting');

  sidebar.checked = false;
  handlers['sidebar:change']();
  assert.equal(settings.checked, false);
  assert.equal(probe.call('readAppSettings').autoReplyEnabled, false);
});

test('switching away and back discards delayed replies and stream-local echo state', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'root', response: 'root\\n', delayMs: 100 }]);
  t.after(() => probe.cleanup());
  const timers = [];
  probe.sandbox.setTimeout = (fn) => { const timer = { fn }; timers.push(timer); return timer; };
  probe.sandbox.clearTimeout = () => {};
  feed(probe, 'root');
  assert.equal(timers.length, 1);
  probe.call('autoReplyRememberEcho', 'root\r');

  probe.call('activateSessionTerminal', 'sess_2');
  probe.read('state.sessionId = "sess_2"');
  assert.equal(probe.read('state.autoReply.echoes.size'), 0);
  assert.equal(probe.read('state.autoReply.line'), '');
  probe.call('activateSessionTerminal', 'sess_1');
  probe.read('state.sessionId = "sess_1"');
  timers[0].fn();
  assert.equal(sendCalls(calls).length, 0, 'returning to the original device must not revive its cancelled reply');
  assert.equal(probe.read('state.autoReply.enabled'), true);
  feed(probe, 'root');
  timers[1].fn();
  assert.equal(sendCalls(calls).length, 1, 'new prompts are still answered after switching');
});

test('disconnect cancels delayed replies and the next session starts with a fresh prompt', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'login:', response: 'root\\n', delayMs: 100 }]);
  t.after(() => probe.cleanup());
  const timers = [];
  probe.sandbox.setTimeout = (fn) => { const timer = { fn }; timers.push(timer); return timer; };
  probe.sandbox.clearTimeout = () => {};
  feed(probe, 'login: ');
  probe.call('autoReplyStopForSession', 'session disconnected');
  timers[0].fn();
  assert.equal(sendCalls(calls).length, 0);
  probe.read('state.sessionId = ""');
  feed(probe, 'login: ');
  assert.equal(timers.length, 1, 'no session means no reply');
  probe.read('state.sessionId = "sess_2"');
  feed(probe, 'login: ');
  timers[1].fn();
  assert.equal(sendCalls(calls).length, 1);
  assert.match(sendCalls(calls)[0].url, /\/sess_2\/send-raw$/);
});

test('the defaults ship seven rules, and the password ones start disarmed', (t) => {
  const probe = bootRenderer();
  t.after(() => probe.cleanup());

  assert.equal(probe.read('AUTO_REPLY_DEFAULT_RULES.length'), 7);
  const rules = JSON.parse(probe.read('JSON.stringify(state.autoReply.rules)'));
  assert.equal(rules.length, 7);
  const passwords = rules.filter((rule) => /password/i.test(rule.pattern));
  assert.equal(passwords.length, 2);
  for (const rule of passwords) {
    assert.equal(rule.enabled, false, `${rule.pattern} must ship disabled`);
    assert.equal(rule.response, '', `${rule.pattern} must ship with no response for an old profile to send`);
  }
});

test('loading the defaults is a replace, not an append', (t) => {
  const { probe } = bootConfigured([{ pattern: 'custom:', response: 'x\\n' }]);
  t.after(() => probe.cleanup());

  probe.call('autoReplyLoadDefaults');
  assert.equal(probe.read('state.autoReply.rules.length'), 7);
});

test('adding a rule validates the pattern and refuses an empty response', (t) => {
  // The inputs have to arrive through bootRenderer's `elements`: `els` is filled
  // at script-evaluation time, so stubbing getElementById afterwards would not
  // be the node autoReplyAddRule reads.
  const inputs = {
    'auto-reply-pattern-input': { value: 'login:', addEventListener() {} },
    'auto-reply-response-input': { value: '', addEventListener() {} },
    'auto-reply-is-regex': { checked: false, addEventListener() {} },
    'auto-reply-case-sensitive': { checked: false, addEventListener() {} },
    'auto-reply-delay-input': { value: '0', addEventListener() {} },
  };
  const probe = bootRenderer({
    elements: Object.fromEntries(Object.entries(inputs).map(([id, el]) => [id, () => el])),
  });
  t.after(() => probe.cleanup());
  probe.read('state.autoReply.rules = []');

  probe.call('autoReplyAddRule');
  assert.equal(probe.read('state.autoReply.rules.length'), 0, 'an empty response can never send');
  assert.match(probe.read('state.terminalText'), /empty response/);

  inputs['auto-reply-response-input'].value = 'root\\n';
  probe.call('autoReplyAddRule');
  assert.equal(probe.read('state.autoReply.rules.length'), 1);
  assert.equal(probe.read('state.autoReply.rules[0].pattern'), 'login:');
  assert.equal(probe.read('state.autoReply.rules[0].response'), 'root\\n',
    'the editor field keeps the escaped form; only the send path decodes it');

  inputs['auto-reply-pattern-input'].value = '([';
  inputs['auto-reply-is-regex'].checked = true;
  inputs['auto-reply-response-input'].value = 'x\\n';
  probe.call('autoReplyAddRule');
  assert.equal(probe.read('state.autoReply.rules.length'), 1, 'a malformed regex is refused');
});

test('clearing all rules keeps the global preference enabled and waits for rules', (t) => {
  const { probe } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());

  probe.call('autoReplyClearAll');
  assert.equal(probe.read('state.autoReply.rules.length'), 0);
  assert.equal(probe.read('state.autoReply.enabled'), true);
  assert.equal(probe.read('els.autoReplyStatus.textContent'), 'On - waiting for rules');
});

function bootRuleEditor() {
  const inputs = {
    'auto-reply-pattern-input': { value: '', focus() {}, addEventListener() {} },
    'auto-reply-response-input': { value: '', addEventListener() {} },
    'auto-reply-press-enter': { checked: true },
    'auto-reply-is-regex': { checked: false, addEventListener() {} },
    'auto-reply-case-sensitive': { checked: false, addEventListener() {} },
    'auto-reply-auto-send': { checked: false, addEventListener() {} },
    'auto-reply-delay-input': { value: '0', addEventListener() {} },
  };
  const probe = bootRenderer({
    elements: Object.fromEntries(Object.entries(inputs).map(([id, input]) => [id, () => input])),
  });
  // `armed` mirrors the editor's Auto send tick. Off is the default, so tests
  // that want a rule to fire without help have to say so.
  const enterRule = (pattern, response, pressEnter = true, armed = false) => {
    inputs['auto-reply-pattern-input'].value = pattern;
    inputs['auto-reply-response-input'].value = response;
    inputs['auto-reply-press-enter'].checked = pressEnter;
    inputs['auto-reply-auto-send'].checked = armed;
    probe.call('autoReplyAddRule');
  };
  return { probe, inputs, enterRule };
}

test('custom login, password and Enter-only rules created in settings send the exact key sequences', async (t) => {
  const { probe, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.sessionId = "sess_login"; state.autoReply.rules = []');
  probe.call('autoReplySetEnabled', true);
  enterRule('login:', 'root', true, true);
  enterRule('Password:', 'admin', true, true);
  enterRule('Press ENTER', '', true, true);
  enterRule('boot>', 'go', false, true);

  const sends = captureSends(probe);
  feed(probe, 'Module log');
  feed(probe, 'in: ');
  feed(probe, ' ');
  feed(probe, '\r\nroot\r\nPass');
  feed(probe, 'word: ');
  feed(probe, '\r\nWelcome\r\nPress ENTER to continue');
  feed(probe, '\r\nboot>');
  await delay(10);
  assert.deepEqual(sendCalls(sends).map((call) => Buffer.from(call.body.base64, 'base64').toString('utf8')),
    ['root\r', 'admin\r', '\r', 'go']);
  assert.doesNotMatch(probe.read('state.terminalText'), /admin/);
  assert.equal(probe.call('readAppSettings').autoReplyRules[1].response, 'admin\\n');
});

test('editing a rule replaces it in place, preserves its enabled flag and supports changing Enter', async (t) => {
  const { probe, inputs, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.autoReply.rules = []');
  enterRule('login:', 'root');
  const id = probe.read('state.autoReply.rules[0].id');
  probe.read('state.autoReply.rules[0].sends = 3');
  probe.call('autoReplySetRuleEnabled', id, false);
  probe.call('autoReplyEditRule', id);
  assert.equal(inputs['auto-reply-pattern-input'].value, 'login:');
  assert.equal(inputs['auto-reply-response-input'].value, 'root');
  assert.equal(inputs['auto-reply-press-enter'].checked, true);
  assert.equal(inputs['auto-reply-auto-send'].checked, false, 'a new rule ships unarmed');
  inputs['auto-reply-delay-input'].value = '120';
  enterRule('username:', 'operator', false, true);
  assert.equal(probe.read('state.autoReply.rules.length'), 1);
  const saved = JSON.parse(JSON.stringify(probe.call('readAppSettings').autoReplyRules[0]));
  assert.equal(saved.id, id);
  assert.equal(saved.pattern, 'username:');
  assert.equal(saved.response, 'operator');
  assert.equal(saved.isRegex, false);
  assert.equal(saved.caseSensitive, false);
  assert.equal(saved.delayMs, 120);
  assert.equal(saved.enabled, false);
  assert.equal(saved.autoSend, true);
  assert.equal(saved.replies.length, 1);
  assert.equal(saved.replies[0].response, 'operator');
  assert.equal(probe.read('state.autoReply.rules[0].id'), id);
  assert.equal(probe.read('state.autoReply.rules[0].sends'), 3, 'editing keeps the row send count');
  assert.equal(probe.read('state.autoReply.editingRuleId'), '');
  probe.call('autoReplyEditRule', id);
  assert.equal(inputs['auto-reply-press-enter'].checked, false);
  assert.equal(inputs['auto-reply-auto-send'].checked, true, 'the editor shows the stored arm state');
  probe.call('autoReplyResetEditor');
  assert.equal(inputs['auto-reply-response-input'].value, '');
  assert.equal(probe.read('state.autoReply.rules[0].response'), 'operator', 'cancel does not change the stored rule');
});

test('a rule created after loading a saved profile gets a fresh id and edits itself', async (t) => {
  // The id counters reset with the renderer while loaded rules keep ar_8..:
  // without lifting the counter, the next new rule is handed ar_8 again and
  // both rows resolve to the first one on Edit.
  const { probe, inputs, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.call('applyAppSettings', {
    autoReplyRules: [
      { id: 'ar_8', pattern: 'one:', replies: [{ id: 'arr_8', response: '1\\n' }] },
      { id: 'ar_9', pattern: 'two:', replies: [{ id: 'arr_9', response: '2\\n' }] },
      { id: 'ar_10', pattern: 'three:', replies: [{ id: 'arr_10', response: '3\\n' }] },
    ],
  });
  enterRule('four:', '4');
  const rules = JSON.parse(JSON.stringify(probe.read('state.autoReply.rules')));
  assert.equal(rules.length, 4);
  const ids = rules.map((rule) => rule.id);
  assert.equal(new Set(ids).size, 4, `ids must stay unique: ${ids.join(', ')}`);
  const newId = ids[3];
  assert.notEqual(newId, 'ar_8');
  probe.call('autoReplyEditRule', newId);
  assert.equal(inputs['auto-reply-pattern-input'].value, 'four:');
  enterRule('four-edited:', '40', true, false);
  assert.equal(probe.read('state.autoReply.rules[0].pattern'), 'one:',
    'editing the new rule must not overwrite the first rule');
  assert.equal(probe.read('state.autoReply.rules[3].pattern'), 'four-edited:');
  // A shared id also used to make Remove delete every rule carrying it.
  probe.call('autoReplyRemoveRule', newId);
  assert.equal(probe.read('state.autoReply.rules.length'), 3, 'removing one rule must not remove its siblings');
  assert.deepEqual(
    JSON.parse(JSON.stringify(probe.read('state.autoReply.rules.map((rule) => rule.pattern)'))),
    ['one:', 'two:', 'three:'],
  );
});

test('duplicate rule ids already saved in a profile are separated on load', async (t) => {
  const { probe, inputs, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.call('applyAppSettings', {
    autoReplyRules: [
      { id: 'ar_8', pattern: 'one:', replies: [{ id: 'arr_8', response: '1\\n' }] },
      { id: 'ar_8', pattern: 'two:', replies: [{ id: 'arr_8', response: '2\\n' }] },
      { id: 'ar_8', pattern: 'three:', replies: [{ id: 'arr_8', response: '3\\n' }] },
    ],
  });
  const rules = JSON.parse(JSON.stringify(probe.read('state.autoReply.rules')));
  assert.equal(new Set(rules.map((rule) => rule.id)).size, 3);
  probe.call('autoReplyEditRule', rules[2].id);
  assert.equal(inputs['auto-reply-pattern-input'].value, 'three:');
  enterRule('three-edited:', '30', true, false);
  assert.equal(probe.read('state.autoReply.rules[0].pattern'), 'one:');
  assert.equal(probe.read('state.autoReply.rules[2].pattern'), 'three-edited:');
  probe.call('autoReplyRemoveRule', rules[1].id);
  assert.equal(probe.read('state.autoReply.rules.length'), 2, 'a repaired profile removes only the chosen row');
  assert.deepEqual(
    JSON.parse(JSON.stringify(probe.read('state.autoReply.rules.map((rule) => rule.pattern)'))),
    ['one:', 'three-edited:'],
  );
});

test('Press Enter does not duplicate an explicit Enter escape, and validation is visible in settings', async (t) => {
  const { probe, inputs, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.autoReply.rules = []');
  enterRule('login:', 'root\\n');
  assert.equal(probe.read('state.autoReply.rules[0].response'), 'root\\n');
  enterRule('Password:', '', false);
  assert.equal(probe.read('state.autoReply.rules.length'), 1);
  assert.match(probe.read('els.autoReplyEditorError.textContent'), /Press Enter/);
  inputs['auto-reply-is-regex'].checked = true;
  enterRule('([', 'invalid');
  assert.equal(probe.read('state.autoReply.rules.length'), 1);
  assert.match(probe.read('els.autoReplyEditorError.textContent'), /Invalid regex/);
});

test('changing rules cancels delayed responses captured from their old definitions', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'Password:', response: 'old\\n', delayMs: 100 }]);
  t.after(() => probe.cleanup());
  const timers = [];
  probe.sandbox.setTimeout = (fn) => { const timer = { fn }; timers.push(timer); return timer; };
  probe.sandbox.clearTimeout = () => {};
  feed(probe, 'Password: ');
  probe.call('autoReplySetRuleEnabled', probe.read('state.autoReply.rules[0].id'), false);
  timers[0].fn();
  assert.equal(calls.filter((call) => /send-raw$/.test(call.url)).length, 0);
});

test('an enabled preference with no rules round-trips and resumes after adding a rule', async (t) => {
  const { probe, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.call('applyAppSettings', { autoReplyEnabled: true, autoReplyRules: [] });
  assert.equal(probe.call('readAppSettings').autoReplyEnabled, true);
  assert.equal(probe.read('els.settingAutoReplyStatus.textContent'), 'On - waiting for rules');
  probe.read('state.sessionId = "sess_1"');
  enterRule('login:', 'root', true, true);
  assert.equal(probe.read('els.settingAutoReplyStatus.textContent'), 'On');
  const sends = captureSends(probe);
  feed(probe, 'login: ');
  assert.equal(sendCalls(sends).length, 1);
  probe.call('autoReplyRemoveRule', probe.read('state.autoReply.rules[0].id'));
  assert.equal(probe.call('readAppSettings').autoReplyEnabled, true);
});

test('editing a rule with mixed Enter choices keeps the explicit escape and reply ids', async (t) => {
  const { probe, inputs, enterRule } = bootRuleEditor();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.call('applyAppSettings', {
    autoReplyRules: [{
      id: 'ar_8',
      pattern: 'login:',
      replies: [
        { id: 'arr_8', response: 'root\\n' },
        { id: 'arr_9', response: 'admin' },
      ],
    }],
  });
  probe.call('autoReplyEditRule', 'ar_8');
  assert.equal(inputs['auto-reply-press-enter'].checked, false,
    'only a rule where every choice has Enter can fold into the checkbox');
  assert.equal(inputs['auto-reply-response-input'].value, 'root\\n\nadmin',
    'the choice with Enter keeps its explicit escape on screen');
  enterRule('login:', inputs['auto-reply-response-input'].value, false, false);
  const saved = JSON.parse(JSON.stringify(probe.read('state.autoReply.rules[0].replies')));
  assert.deepEqual(saved.map((reply) => reply.response), ['root\\n', 'admin']);
  assert.deepEqual(saved.map((reply) => reply.id), ['arr_8', 'arr_9'],
    'an untouched choice keeps its id and remembered device choice');
});

test('the rule list escapes literal backslashes so they cannot read as Enter', async (t) => {
  const probe = bootRenderer();
  t.after(() => probe.cleanup());
  await delay(60);
  // Stored response is the escaped form for a literal backslash followed by n:
  // its text is a\\nb, which sends two ordinary characters rather than Enter.
  probe.read(`state.autoReply.rules = ${JSON.stringify([{ pattern: 'x', response: 'a\\\\nb' }])}.map(autoReplySeedRule)`);
  assert.equal(probe.call('autoReplyEscapedResponse', probe.read('state.autoReply.rules[0]')), 'a\\\\nb');
});

test('the sidebar block is the fifth header and is part of the accordion', (t) => {
  const probe = bootRenderer();
  t.after(() => probe.cleanup());

  const ids = Array.from(probe.read('SIDEBAR_BLOCK_IDS'));
  assert.deepEqual(ids, [
    'sidebar-explorer', 'sidebar-session-ctrl', 'sidebar-quick',
    'sidebar-log-monitor', 'sidebar-auto-reply',
  ]);
});

// ── Confirmation ──────────────────────────────────────────────────────
//
// An unarmed rule (the default) announces its match and sends nothing until
// the user presses Enter. The hint shows the offered reply, so it is written
// only to the xterm and never through appendTerminal or the log monitor.

test('an unarmed rule shows the reply and sends nothing', (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'UniHALO login: ');
  assert.equal(sendCalls(calls).length, 0, 'nothing may reach the device before Enter');

  const hint = writes.join('');
  assert.match(hint, /\[auto reply 1\/1\]---->/);
  assert.match(hint, /root/, 'the hint has to show what would be sent');
  assert.match(hint, /^ {3}\x1b\[2m/, 'the hint follows the prompt on its own line');
  assert.equal(probe.read('state.autoReply.pending.pattern'), 'login:');
  assert.equal(probe.read('state.autoReply.pending.sessionId'), 'sess_1');
});

test('Enter sends the offered reply and is swallowed', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'UniHALO login: ');
  assert.equal(pressKey(probe, '\r'), true, 'the confirming Enter belongs to the hint');
  await delay(10);

  assert.deepEqual(sentBytes(calls), ['root\r']);
  assert.equal(probe.read('state.autoReply.pending'), null);
  assert.match(probe.read('state.terminalText'), /\[auto-reply\] Matched "login:" — sent 5 byte\(s\)\./);
  assert.doesNotMatch(probe.read('state.terminalText'), /root/, 'the response never reaches the transcript');
});

test('Up and Down choose among reply options and Enter sends the selected one', async (t) => {
  const { probe, calls } = bootWaiting([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_a', response: 'alpha\\n' },
      { id: 'reply_b', response: 'beta\\n' },
      { id: 'reply_c', response: 'gamma\\n' },
    ],
  }]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'Password: ');
  assert.equal(probe.read('state.autoReply.pending.selectedIndex'), 0);
  assert.match(writes.join(''), /1\/3/);

  assert.equal(pressKey(probe, '\x1b[B'), true, 'Down changes the local choice');
  assert.equal(probe.read('state.autoReply.pending.selectedIndex'), 1);
  assert.equal(probe.read('state.autoReply.pending.response'), 'beta\\n');
  assert.match(writes.join(''), /2\/3[\s\S]*beta/);

  assert.equal(pressKey(probe, '\x1bOB'), true, 'application-cursor Down keeps cycling');
  assert.equal(probe.read('state.autoReply.pending.selectedIndex'), 2);
  assert.equal(pressKey(probe, '\x1b[A'), true, 'Up moves back');
  assert.equal(probe.read('state.autoReply.pending.selectedIndex'), 1);

  assert.equal(pressKey(probe, '\r'), true);
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['beta\r']);
  assert.notEqual(probe.call('readAppSettings').autoReplyMemory, undefined);
  assert.doesNotMatch(probe.read('state.terminalText'), /beta/);
});

test('separate rules with the same pattern become one set of reply choices', async (t) => {
  const { probe, calls } = bootWaiting([
    { pattern: 'Password:', response: 'first-password\\n' },
    { pattern: 'Password:', response: 'second-password\\n' },
  ]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'Password: ');
  assert.equal(probe.read('state.autoReply.pending.replies.length'), 2,
    'both duplicate-pattern rules contribute a candidate');
  assert.match(writes.join(''), /\[auto reply 1\/2\]---->/);

  assert.equal(pressKey(probe, '\x1b[B'), true);
  assert.match(writes.join(''), /\[auto reply 2\/2\][\s\S]*second-password/);
  assert.equal(pressKey(probe, '\r'), true);
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['second-password\r']);
});

test('automatic replies rotate across separate duplicate-pattern rules after failure', async (t) => {
  const probe = bootRenderer();
  const calls = captureSends(probe);
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.sessionId = "sess_1"');
  const rules = JSON.stringify([
    { pattern: 'Password:', response: 'rule-one\\n', autoSend: true },
    { pattern: 'Password:', response: 'rule-two\\n', autoSend: true },
  ]);
  probe.read(`state.autoReply.rules = ${rules}.map(autoReplySeedRule); state.autoReply.enabled = true`);

  feed(probe, 'Password: ');
  await delay(10);
  feed(probe, '\r\nLogin incorrect\r\n');
  feed(probe, 'Password: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['rule-one\r', 'rule-two\r']);
  assert.equal(probe.read('state.autoReply.rules[0].sends'), 1);
  assert.equal(probe.read('state.autoReply.rules[1].sends'), 1);
});

test('automatic replies remember the device choice across a renamed port', async (t) => {
  const { probe, calls } = bootConfigured([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_usb_a', response: 'usb-a\\n' },
      { id: 'reply_usb_b', response: 'usb-b\\n' },
    ],
  }]);
  t.after(() => probe.cleanup());
  await delay(60);
  calls.length = 0;
  const rememberedRules = JSON.stringify([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_usb_a', response: 'usb-a\\n' },
      { id: 'reply_usb_b', response: 'usb-b\\n' },
    ],
    autoSend: true,
  }]);
  probe.read(`
    state.autoReply.rules = ${rememberedRules}.map(autoReplySeedRule);
    state.autoReply.enabled = true;
    state.sessionId = 'sess_a';
    state.sessionsCache = [{ sessionId: 'sess_a', type: 'serial', port: 'COM238' }];
    state.portCatalog = new Map([['COM238', {
      device: 'COM238', serial_number: 'USB-SERIAL-42', vid: '0x2c7c', pid: '0x6005',
      friendly_name: 'EC200A', role: 'at', usb: { interface_number: 2 }
    }]]);
  `);
  const firstKey = probe.call('autoReplyMemoryKey', 'sess_a');

  feed(probe, 'Password: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['usb-a\r']);
  feed(probe, '\r\n$ ');

  probe.read(`
    state.sessionId = 'sess_b';
    state.sessionsCache = [{ sessionId: 'sess_b', type: 'serial', port: 'COM12' }];
    state.portCatalog = new Map([['COM12', {
      device: 'COM12', serial_number: 'USB-SERIAL-42', vid: '0x2c7c', pid: '0x6005',
      friendly_name: 'EC200A', role: 'at', usb: { interface_number: 2 }
    }]]);
  `);
  assert.equal(probe.call('autoReplyMemoryKey', 'sess_b'), firstKey,
    'the USB serial number, not the COM name, identifies the remembered device');
  feed(probe, 'Password: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['usb-a\r', 'usb-a\r'],
    'a new prompt starts with the remembered choice');
});

test('an automatic reply advances after failure and stops after every option fails', async (t) => {
  const { probe, calls } = bootConfigured([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_1', response: 'first\\n' },
      { id: 'reply_2', response: 'second\\n' },
    ],
  }]);
  t.after(() => probe.cleanup());
  await delay(60);
  calls.length = 0;
  const rotationRules = JSON.stringify([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_1', response: 'first\\n' },
      { id: 'reply_2', response: 'second\\n' },
    ],
    autoSend: true,
  }]);
  probe.read(`
    state.autoReply.rules = ${rotationRules}.map(autoReplySeedRule);
    state.autoReply.enabled = true;
    state.sessionId = 'sess_1';
  `);

  feed(probe, 'Password: ');
  await delay(10);
  feed(probe, '\r\nLogin incorrect\r\n');
  feed(probe, 'Password: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['first\r', 'second\r']);

  feed(probe, '\r\nLogin incorrect\r\n');
  feed(probe, 'Password: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['first\r', 'second\r'],
    'the final failure must not cycle back to the first password');
  assert.match(probe.read('state.terminalText'), /Every reply choice failed/);
});

test('a stopped automatic rule stays stopped for the rest of the failure burst', async (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'Password:', response: 'pw\n' }]);
  t.after(() => probe.cleanup());
  await delay(60);
  calls.length = 0;
  const rotationRules = JSON.stringify([{
    pattern: 'Password:',
    replies: [
      { id: 'reply_1', response: 'first\\n' },
      { id: 'reply_2', response: 'second\\n' },
    ],
    autoSend: true,
  }]);
  probe.read(`
    state.autoReply.rules = ${rotationRules}.map(autoReplySeedRule);
    state.autoReply.enabled = true;
    state.sessionId = 'sess_1';
  `);

  feed(probe, 'Password: ');
  await delay(10);
  feed(probe, '\r\nLogin incorrect\r\nPassword: ');
  await delay(10);
  feed(probe, '\r\nLogin incorrect\r\nPassword: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['first\r', 'second\r']);
  assert.match(probe.read('state.terminalText'), /Every reply choice failed/);

  feed(probe, '\r\nPassword: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['first\r', 'second\r'],
    'the next prompt in the same burst must not restart the rotation');

  // The retry window is what releases the stop; a later prompt may try again.
  probe.read('for (const retry of state.autoReply.retries.values()) retry.failedAt = 0');
  feed(probe, '\r\nPassword: ');
  await delay(10);
  assert.equal(sentBytes(calls).length, 3);
});

test('an immediate repeat of an automatic prompt advances without a failure banner', async (t) => {
  const probe = bootRenderer();
  const calls = captureSends(probe);
  t.after(() => probe.cleanup());
  await delay(60);
  probe.read('state.sessionId = "sess_1"');
  const rules = JSON.stringify([{
    pattern: 'Password:',
    replies: [
      { id: 'repeat_first', response: 'first\\n' },
      { id: 'repeat_second', response: 'second\\n' },
    ],
    autoSend: true,
  }]);
  probe.read(`state.autoReply.rules = ${rules}.map(autoReplySeedRule); state.autoReply.enabled = true`);

  feed(probe, 'Password: ');
  await delay(10);
  feed(probe, '\r\nPassword: ');
  await delay(10);
  assert.deepEqual(sentBytes(calls), ['first\r', 'second\r']);
});

test('arrow keys stay local when there is only one reply choice', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'Password:', response: 'only\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'Password: ');
  assert.match(probe.read('state.autoReply.pending.response'), /only/);
  assert.equal(pressKey(probe, '\x1b[B'), true, 'Down is consumed by the hint');
  assert.equal(probe.read('state.autoReply.pending.selectedIndex'), 0);
  assert.equal(probe.read('state.autoReply.pending.response'), 'only\\n');
  assert.equal(pressKey(probe, '\x1b[A'), true, 'Up is consumed by the hint');
  assert.notEqual(probe.read('state.autoReply.pending'), null,
    'a single choice is not dismissed or forwarded');
  await delay(10);
  assert.equal(sendCalls(calls).length, 0);
});

test('Escape cancels the hint without sending, and the key is swallowed', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'Password:', response: 's3cret\\n' }]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'Password: ');
  assert.equal(pressKey(probe, '\x1b'), true, 'a bare Esc must not be forwarded mid-sequence');
  await delay(10);

  assert.equal(sendCalls(calls).length, 0);
  assert.equal(probe.read('state.autoReply.pending'), null);
  assert.match(writes.join(''), /\r\x1b\[2K/, 'the hint is erased from the terminal');
});

test('dismissing a serial prompt hint preserves its displayed timestamp', (t) => {
  const { probe } = bootWaiting([{ pattern: 'Password:', response: 'secret\\n' }]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);
  const now = new Date(2026, 11, 7, 19, 24, 51, 123).getTime();
  probe.sandbox.Date = class extends Date { static now() { return now; } };
  probe.read(`
    state.terminalTimestamps = true;
    state.activeTerminalKey = 'sess_1';
    state.sessionsCache = [{ sessionId: 'sess_1', type: 'serial' }];
    terminalMap.set('sess_1', { xterm, text: '' });
  `);
  probe.call('enqueueTerminalData', 'sess_1', 'Password: ');
  probe.call('flushTerminalDataQueue');
  probe.read('state.terminalTimestamps = false');
  assert.equal(pressKey(probe, '\x1b'), true);
  assert.match(writes.join(''), /\r\x1b\[2K\x1b\[2m\[2026-12-07 19:24:51\.123\] Password: \x1b\[0m/);
});

test('typing anything else dismisses the hint and reaches the device', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'login: ');
  assert.equal(pressKey(probe, 'a'), false, 'the keystroke is the user taking over');
  assert.equal(probe.read('state.autoReply.pending'), null);
  assert.equal(sendCalls(calls).length, 0, 'dismissing must not send the rule response either');
});

test('the SSH login prompt is never answered: Enter there goes to the login, not the rule', async (t) => {
  // Reconnecting from Recent asks for the SSH password in the terminal. A
  // case-insensitive `Password:` rule matches that prompt, and confirming it
  // would log in with the device's password instead of the one typed.
  const { probe, calls } = bootWaiting([{ pattern: 'Password:', response: 'device\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);
  probe.read('state.sessionsCache = [{ sessionId: "sess_1", type: "ssh", state: "connecting" }];');

  feed(probe, "user@host.example's password: ");
  assert.equal(probe.read('state.autoReply.pending'), null, 'no hint on the login prompt');
  assert.equal(pressKey(probe, '\r'), false, 'Enter must reach the login as Enter');

  // Once logged in, the stale prompt tail must not match the first shell line.
  probe.read('state.sessionsCache[0].state = "connected";');
  feed(probe, '\r\nLast login: Mon Dec  7\r\n$ ');
  assert.equal(probe.read('state.autoReply.pending'), null);

  // Inside the shell the rule works again (su, a nested login, ...).
  feed(probe, 'Password: ');
  assert.notEqual(probe.read('state.autoReply.pending'), null);
  await delay(10);
  assert.equal(calls.filter((call) => /\/send-text$/.test(call.url)).length, 0);
});

test('a paste is the user taking over: the next Enter submits it, not the rule response', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'Password:', response: 'device\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);
  probe.read('state.sessionsCache = [{ sessionId: "sess_1", type: "ssh", state: "connected" }];');
  probe.sandbox.navigator = { clipboard: { readText: () => Promise.resolve('typed-secret') } };

  feed(probe, 'Password: ');
  assert.notEqual(probe.read('state.autoReply.pending'), null);

  probe.call('pasteClipboardToTerminal');
  await delay(10);
  assert.equal(probe.read('state.autoReply.pending'), null, 'pasting dismisses the hint');
  assert.equal(pressKey(probe, '\r'), false, 'Enter must reach the session as Enter');
  await delay(10);

  const sent = calls.filter((call) => /\/send-text$/.test(call.url)).map((call) => call.body.text);
  assert.deepEqual(sent, ['typed-secret']);
});

test('keystrokes reach the session in the order they were typed', async (t) => {
  // A password typed at the SSH prompt has no echo: if two keystroke requests
  // overtook each other, the login would fail with no visible reason.
  const probe = bootRenderer();
  t.after(() => probe.cleanup());
  const arrived = [];
  const releases = [];
  probe.sandbox.fetch = (url, options) => {
    if (!/\/api\/ssh\/ssh_1\/send-text$/.test(String(url))) {
      return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({}) });
    }
    const text = JSON.parse(options.body).text;
    return new Promise((resolve) => {
      releases.push(() => {
        arrived.push(text);
        resolve({ ok: true, status: 200, json: () => Promise.resolve({ ok: true }) });
      });
    });
  };
  await delay(60); // let boot's own session refresh settle first
  probe.read('state.sessionsCache = [{ sessionId: "ssh_1", type: "ssh", state: "connecting" }];');

  for (const key of ['p', 'w', '\r']) { probe.call('sendRawData', key, 'ssh_1'); }
  await delay(5);
  assert.equal(releases.length, 1, 'the next key waits for the previous request');
  while (arrived.length < 3) {
    releases[arrived.length]();
    await delay(5);
  }
  assert.deepEqual(arrived, ['p', 'w', '\r']);
});

test('a device line terminator makes the pending prompt stale', (t) => {
  const { probe } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'login: ');
  assert.notEqual(probe.read('state.autoReply.pending'), null);
  feed(probe, '\r\nWelcome\r\n');
  assert.equal(probe.read('state.autoReply.pending'), null,
    'the hint answered a prompt that is now behind the cursor');
});

test('a hint does not follow the user to another session', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'login: ');
  probe.call('autoReplyResetStream', 'sess_2');
  probe.read('state.sessionId = "sess_2"');
  assert.equal(probe.read('state.autoReply.pending'), null);

  // Even a direct confirm cannot send: the match belonged to the old session.
  probe.read('state.autoReply.pending = { ruleId: state.autoReply.rules[0].id, pattern: "login:", line: "login: ", response: "root\\r", sessionId: "sess_1", rendered: false };');
  await probe.call('autoReplyConfirmPending');
  assert.equal(sendCalls(calls).length, 0);
  assert.equal(probe.read('state.autoReply.pending'), null);
});

test('confirming after the rule was disabled or removed sends nothing', async (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);
  const id = probe.read('state.autoReply.rules[0].id');

  feed(probe, 'login: ');
  probe.call('autoReplySetRuleEnabled', id, false);
  await probe.call('autoReplyConfirmPending');
  assert.equal(sendCalls(calls).length, 0, 'a rule switched off after it matched must not fire');

  probe.read('state.autoReply.rules = []');
  probe.read(`state.autoReply.pending = { ruleId: ${JSON.stringify(id)}, pattern: 'login:', line: 'login: ', response: 'root\\r', sessionId: 'sess_1', rendered: false };`);
  await probe.call('autoReplyConfirmPending');
  assert.equal(sendCalls(calls).length, 0, 'a deleted rule cannot be confirmed');
});

test('confirmation honours the rule delay and its cancellation', async (t) => {
  const timers = [];
  const probe = bootRenderer();
  probe.sandbox.setTimeout = (fn, ms) => { const timer = { fn, ms }; timers.push(timer); return timer; };
  probe.sandbox.clearTimeout = () => {};
  t.after(() => probe.cleanup());

  const calls = captureSends(probe);
  probe.read('state.sessionId = "sess_1"');
  probe.read('state.autoReply.rules = [{ pattern: "boot>", response: "go", delayMs: 250, enabled: true }].map(autoReplySeedRule);');
  probe.read('state.autoReply.enabled = true');
  attachTerminal(probe);

  feed(probe, 'boot> ');
  assert.equal(timers.length, 0, 'an unarmed rule waits for Enter, not for a timer');
  pressKey(probe, '\r');
  assert.equal(sendCalls(calls).length, 0);
  assert.equal(timers.length, 1, 'the rule delay still applies once confirmed');
  assert.equal(timers[0].ms, 250);

  timers[0].fn();
  assert.deepEqual(sentBytes(calls), ['go']);
});

test('the hint is written to the terminal only, never indexed as device output', (t) => {
  // The log monitor reads what the terminal is given; a hint written through
  // the monitored path would be counted as a device line and could match a
  // keyword. It is also not app prose: it shows the response.
  const { probe } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);
  probe.read('state.logMonitor.keywords = [{ id: "kw", text: "auto reply", hits: 0 }]');
  probe.read('state.logMonitor.totalLines = 0');

  feed(probe, 'login: ');
  assert.equal(probe.read('state.logMonitor.matches.length'), 0);
  assert.equal(probe.read('state.logMonitor.totalLines'), 0);
  assert.equal(probe.read('state.terminalText').includes('auto reply'), false,
    'the transcript must not gain app prose from the hint');
});

test('the settings and sidebar both announce the pending rule', (t) => {
  const settings = pendingElement();
  const sidebar = pendingElement();
  const probe = bootRenderer({
    elements: {
      'auto-reply-pending': () => settings,
      'auto-reply-sidebar-pending': () => sidebar,
    },
  });
  t.after(() => probe.cleanup());
  probe.read('state.sessionId = "sess_1"');
  probe.read('state.autoReply.rules = [{ pattern: "login:", response: "root\\\\n" }].map(autoReplySeedRule);');
  probe.read('state.autoReply.enabled = true');
  attachTerminal(probe);

  feed(probe, 'login: ');
  for (const el of [settings, sidebar]) {
    assert.equal(el.classList.contains('hidden'), false);
    assert.match(el.textContent, /login:/);
    assert.match(el.textContent, /Enter to send/);
    assert.doesNotMatch(el.textContent, /root/, 'the DOM does not repeat the response');
  }

  pressKey(probe, '\x1b');
  for (const el of [settings, sidebar]) {
    assert.equal(el.classList.contains('hidden'), true);
  }
});

test('an armed rule still sends without a hint', (t) => {
  const { probe, calls } = bootConfigured([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'login: ');
  assert.deepEqual(sentBytes(calls), ['root\r']);
  assert.equal(probe.read('state.autoReply.pending'), null);
  assert.equal(writes.join(''), '', 'nothing is offered when the rule is armed');
});

test('a pending hint does not survive the master switch going off', (t) => {
  const { probe, calls } = bootWaiting([{ pattern: 'login:', response: 'root\\n' }]);
  t.after(() => probe.cleanup());
  attachTerminal(probe);

  feed(probe, 'login: ');
  probe.call('autoReplySetEnabled', false);
  assert.equal(probe.read('state.autoReply.pending'), null);
  assert.equal(pressKey(probe, '\r'), false);
  assert.equal(sendCalls(calls).length, 0);
});

test('a replaced hint erases the previous one before drawing', (t) => {
  const { probe } = bootWaiting([
    { pattern: 'login:', response: 'root\\n' },
    { pattern: 'Password:', response: 'pw\\n' },
  ]);
  t.after(() => probe.cleanup());
  const writes = attachTerminal(probe);

  feed(probe, 'login: ');
  const afterFirst = writes.length;
  feed(probe, '\r\nPassword: ');
  const second = writes.slice(afterFirst).join('');
  assert.match(second, /\r\x1b\[2K/, 'the old hint is cleared first');
  assert.match(second, /pw/);
  assert.equal(probe.read('state.autoReply.pending.pattern'), 'Password:');
});
