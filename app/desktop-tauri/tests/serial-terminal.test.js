const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function boot() {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  return probe;
}

function fakeControl(value = '') {
  return {
    value,
    checked: false,
    disabled: false,
    hidden: false,
    textContent: '',
    style: {},
    classList: { add() {}, remove() {}, toggle() {}, contains() { return false; } },
    addEventListener() {},
    setAttribute() {},
    removeAttribute() {},
    focus() {},
    setSelectionRange() {},
  };
}

function fakeSidebarBlock() {
  const makeClassList = () => {
    const names = new Set();
    return {
      names,
      toggle(name, enabled) { if (enabled) names.add(name); else names.delete(name); },
      remove(name) { names.delete(name); },
      contains(name) { return names.has(name); },
    };
  };
  const block = {
    classList: makeClassList(),
    body: { classList: makeClassList() },
    toggleBtn: { title: '', setAttribute() {} },
  };
  block.querySelector = (selector) => {
    if (selector === '.block-body') return block.body;
    if (selector === '.sidebar-collapse-btn') return block.toggleBtn;
    return null;
  };
  return block;
}

test('connecting a port uses the AT role shown in the picker before slow refreshes', async (t) => {
  const quickBlock = fakeSidebarBlock();
  const autoOpenSetting = fakeControl();
  autoOpenSetting.checked = true;
  const probe = bootRenderer({
    elements: {
      'sidebar-quick': () => quickBlock,
      'setting-auto-open-quick-commands-at-port': () => autoOpenSetting,
    },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  probe.read(`
    state.profile.settings.autoOpenAtPanel = true;
    state.portCatalog = new Map([['COM7', { device: 'COM7', role: 'serial' }]]);
    nsModal.sessionType = 'serial';
    nsModal.selectedPort = 'COM7';
    nsModal.ports = [{ device: 'COM7', role: 'at', roleLabel: 'AT' }];
  `);
  probe.sandbox.createSessionTerminal = () => {};
  probe.sandbox.activateSessionTerminal = () => {};
  probe.sandbox.requestJson = async () => ({
    sessionId: 'serial-at', type: 'serial', port: 'COM7', baudrate: 115200, state: 'connected',
  });
  let visibleWhenSaved = false;
  probe.sandbox.saveProfile = async () => { visibleWhenSaved = probe.read('state.atPanelVisible'); };
  let finishRefresh;
  probe.sandbox.refreshSessions = () => new Promise((resolve) => { finishRefresh = resolve; });

  const connecting = probe.call('connectFromModal');
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(probe.read('state.atPanelVisible'), true);
  assert.equal(visibleWhenSaved, true, 'the opened state is included in the connection save');
  assert.equal(probe.call('isLikelyAtPort', 'COM7'), true, 'other UI uses the same port role');
  assert.equal(probe.read('state.sidebarExpandedBlock'), 'sidebar-quick',
    'a new AT session opens Quick Commands beside the terminal');

  probe.call('setAtPanelVisible', false);
  finishRefresh();
  await connecting;
  assert.equal(probe.read('state.atPanelVisible'), false,
    'a slow refresh must not override a manual close');
});

test('AT auto-open respects the preference, other roles and failed connections', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.sandbox.createSessionTerminal = () => {};
  probe.sandbox.activateSessionTerminal = () => {};
  probe.sandbox.saveProfile = async () => {};
  probe.sandbox.refreshSessions = async () => {};
  let fails = false;
  probe.sandbox.requestJson = async () => {
    if (fails) throw new Error('port busy');
    return { sessionId: 'serial-7', type: 'serial', port: 'COM7', baudrate: 115200, state: 'connected' };
  };

  probe.read('state.profile.settings.autoOpenAtPanel = false');
  await probe.call('connectPort', { portOverride: 'COM7', portInfo: { device: 'COM7', role: 'at' } });
  assert.equal(probe.read('state.atPanelVisible'), false);

  probe.read('state.profile.settings.autoOpenAtPanel = true');
  await probe.call('connectPort', { portOverride: 'COM7', portInfo: { device: 'COM7', role: 'at' } });
  assert.equal(probe.read('state.atPanelVisible'), true);

  await probe.call('connectPort', {
    portOverride: 'COM7',
    portInfo: { device: 'COM7', role: 'diag', description: 'Quectel modem diagnostic port' },
  });
  assert.equal(probe.read('state.atPanelVisible'), false,
    'switching from an AT port to a DIAG port must close the panel');

  fails = true;
  await probe.call('connectPort', { portOverride: 'COM7', portInfo: { device: 'COM7', role: 'at' } });
  assert.equal(probe.read('state.atPanelVisible'), false, 'a failed open does not show the panel');
});

test('switching between open sessions follows each serial port AT role', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  const entry = (port) => ({
    xterm: { focus() {} },
    xtermFit: {},
    observer: { disconnect() {} },
    vpEl: {},
    slot: { style: {}, querySelector() { return null; } },
    text: '',
    port,
  });
  probe.sandbox.__atEntry = entry('COM7');
  probe.sandbox.__diagEntry = entry('COM8');
  probe.sandbox.fitAndSnapTerminal = () => {};
  probe.sandbox.scheduleAnalysisRefresh = () => {};
  probe.sandbox.scheduleLiveLineNumberRefresh = () => {};
  probe.sandbox.refreshActiveSessionItemClass = () => {};
  probe.sandbox.updateFooterStatus = () => {};
  probe.read(`
    state.profile.settings.autoOpenAtPanel = true;
    state.portCatalog = new Map([
      ['COM7', { device: 'COM7', role: 'at' }],
      ['COM8', { device: 'COM8', role: 'diag' }],
    ]);
    state.sessionsCache = [
      { sessionId: 'at-session', type: 'serial', port: 'COM7', state: 'connected' },
      { sessionId: 'diag-session', type: 'serial', port: 'COM8', state: 'connected' },
    ];
    state.activeTab = 'terminal';
    terminalMap.set('at-session', __atEntry);
    terminalMap.set('diag-session', __diagEntry);
    state.atPanelVisible = true;
  `);

  probe.call('selectSessionForView', 'diag-session');
  assert.equal(probe.read('state.atPanelVisible'), false,
    'selecting a non-AT session closes the panel');

  probe.call('selectSessionForView', 'at-session');
  assert.equal(probe.read('state.atPanelVisible'), true,
    'selecting an AT session opens the panel');

  probe.call('setAtPanelVisible', false);
  probe.call('selectSessionForView', 'at-session');
  assert.equal(probe.read('state.atPanelVisible'), false,
    're-selecting the same session keeps a manual close');
});

test('an AT session opens Quick Commands when the sidebar is expanded', async (t) => {
  const quickBlock = fakeSidebarBlock();
  const autoOpenSetting = fakeControl();
  autoOpenSetting.checked = true;
  const probe = bootRenderer({
    elements: {
      'sidebar-quick': () => quickBlock,
      'setting-auto-open-quick-commands-at-port': () => autoOpenSetting,
    },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const entry = {
    xterm: { focus() {} },
    xtermFit: {},
    observer: { disconnect() {} },
    vpEl: {},
    slot: { style: {}, querySelector() { return null; } },
    text: '',
    port: 'COM316',
  };
  probe.sandbox.__atEntry = entry;
  probe.sandbox.fitAndSnapTerminal = () => {};
  probe.sandbox.scheduleAnalysisRefresh = () => {};
  probe.sandbox.scheduleLiveLineNumberRefresh = () => {};
  probe.sandbox.refreshActiveSessionItemClass = () => {};
  probe.sandbox.renderSessionControls = () => {};
  probe.sandbox.updateFooterStatus = () => {};
  probe.read(`
    state.profile.settings.autoOpenQuickCommandsAtPort = true;
    state.portCatalog = new Map([['COM316', { device: 'COM316', role: 'at' }]]);
    state.sessionsCache = [{ sessionId: 'at-session', type: 'serial', port: 'COM316', state: 'connected' }];
    state.activeTab = 'home';
    state.sidebarCollapsed = false;
    state.sidebarExpandedBlock = '';
    terminalMap.set('at-session', __atEntry);
  `);

  probe.call('selectSessionForView', 'at-session');
  assert.equal(probe.read('state.sidebarExpandedBlock'), 'sidebar-quick');
  assert.ok(quickBlock.classList.contains('is-expanded'));

  autoOpenSetting.checked = false;
  probe.call('setBlockExpanded', '');
  probe.call('autoOpenQuickCommandsForAtPort', 'COM316');
  assert.equal(probe.read('state.sidebarExpandedBlock'), '', 'the preference can disable auto-open');
  assert.equal(probe.call('readAppSettings').autoOpenQuickCommandsAtPort, false);

  autoOpenSetting.checked = true;
  probe.read('state.sidebarCollapsed = true');
  probe.call('autoOpenQuickCommandsForAtPort', 'COM316');
  assert.equal(probe.read('state.sidebarExpandedBlock'), '',
    'auto-open never expands a sidebar the user collapsed');
});

test('AT command sends keep the composer text and write a local echo', async (t) => {
  const input = fakeControl('AT+CSQ');
  const probe = bootRenderer({ elements: { 'terminal-input': () => input } });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__writes = writes;
  probe.read(`
    state.profile.settings.autoOpenQuickCommandsAtPort = true;
    state.portCatalog = new Map([['COM316', { device: 'COM316', role: 'at' }]]);
    state.sessionsCache = [{ sessionId: 'at-session', type: 'serial', port: 'COM316', state: 'connected' }];
    state.sessionId = 'at-session';
    state.activeTerminalKey = 'at-session';
    terminalMap.set('at-session', {
      xterm: { write(text, done) { __writes.push(text); if (done) done(); } },
      text: '',
      port: 'COM316',
    });
    state.terminalText = '';
  `);
  const requests = [];
  probe.sandbox.requestJson = async (url, options) => {
    requests.push({ url, options });
    return {};
  };

  await probe.call('sendCommand');

  assert.equal(input.value, 'AT+CSQ', 'the AT command stays available for a repeat send');
  assert.equal(requests.length, 1);
  assert.deepEqual(writes, ['AT+CSQ\r\n']);
  assert.match(probe.read('state.terminalText'), /AT\+CSQ\r?\n/);
});

test('an AT device echo is removed even when split across serial frames', async (t) => {
  const input = fakeControl('AT+CSQ');
  const probe = bootRenderer({ elements: { 'terminal-input': () => input } });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__writes = writes;
  probe.read(`
    state.portCatalog = new Map([['COM316', { device: 'COM316', role: 'at' }]]);
    state.sessionsCache = [{ sessionId: 'at-session', type: 'serial', port: 'COM316', state: 'connected' }];
    state.sessionId = 'at-session';
    state.activeTerminalKey = 'at-session';
    terminalMap.set('at-session', {
      xterm: { write(text, done) { __writes.push(text); if (done) done(); } },
      text: '',
      port: 'COM316',
    });
    state.terminalText = '';
  `);
  probe.sandbox.requestJson = async () => ({});

  await probe.call('sendCommand');
  await probe.call('handleSocketMessage', {
    type: 'serial.data',
    sessionId: 'at-session',
    bytes: Buffer.from('AT+CS'),
  });
  probe.call('flushTerminalDataQueue');
  assert.deepEqual(writes, ['AT+CSQ\r\n'], 'a partial echo is held back');

  await probe.call('handleSocketMessage', {
    type: 'serial.data',
    sessionId: 'at-session',
    bytes: Buffer.from('Q\r\nOK\r\n'),
  });
  probe.call('flushTerminalDataQueue');
  assert.deepEqual(writes, ['AT+CSQ\r\n', 'OK\r\n']);
});

test('serial output that is not an AT echo is preserved', async (t) => {
  const input = fakeControl('AT+CSQ');
  const probe = bootRenderer({ elements: { 'terminal-input': () => input } });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__writes = writes;
  probe.read(`
    state.portCatalog = new Map([['COM316', { device: 'COM316', role: 'at' }]]);
    state.sessionsCache = [{ sessionId: 'at-session', type: 'serial', port: 'COM316', state: 'connected' }];
    state.sessionId = 'at-session';
    state.activeTerminalKey = 'at-session';
    terminalMap.set('at-session', {
      xterm: { write(text, done) { __writes.push(text); if (done) done(); } },
      text: '',
      port: 'COM316',
    });
    state.terminalText = '';
  `);
  probe.sandbox.requestJson = async () => ({});

  await probe.call('sendCommand');
  await probe.call('handleSocketMessage', {
    type: 'serial.data',
    sessionId: 'at-session',
    bytes: Buffer.from('+CSQ: 24,99\r\nOK\r\n'),
  });
  probe.call('flushTerminalDataQueue');

  assert.deepEqual(writes, ['AT+CSQ\r\n', '+CSQ: 24,99\r\nOK\r\n']);
});

test('non-AT serial sends keep their normal clear and skip the local echo', async (t) => {
  const input = fakeControl('linux-command');
  const probe = bootRenderer({ elements: { 'terminal-input': () => input } });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__writes = writes;
  probe.read(`
    state.portCatalog = new Map([['COM8', { device: 'COM8', role: 'diag' }]]);
    state.sessionsCache = [{ sessionId: 'diag-session', type: 'serial', port: 'COM8', state: 'connected' }];
    state.sessionId = 'diag-session';
    state.activeTerminalKey = 'diag-session';
    terminalMap.set('diag-session', {
      xterm: { write(text, done) { __writes.push(text); if (done) done(); } },
      text: '',
      port: 'COM8',
    });
    state.terminalText = '';
  `);
  probe.sandbox.requestJson = async () => ({});

  await probe.call('sendCommand');

  assert.equal(input.value, '', 'non-AT terminals retain clear-after-send');
  assert.deepEqual(writes, [], 'device-echoing terminals are not given a duplicate line');
});

test('Quick Commands use the same visible AT echo path', async (t) => {
  const input = fakeControl();
  const probe = bootRenderer({
    elements: {
      'terminal-input': () => input,
      'qc-search': () => fakeControl(),
      'quick-command-list': () => ({ innerHTML: '', querySelectorAll: () => [] }),
    },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__writes = writes;
  probe.read(`
    state.profile.settings.autoOpenQuickCommandsAtPort = true;
    state.profile.quickCommands = [];
    state.portCatalog = new Map([['COM316', { device: 'COM316', role: 'at' }]]);
    state.sessionsCache = [{ sessionId: 'at-session', type: 'serial', port: 'COM316', state: 'connected' }];
    state.sessionId = 'at-session';
    state.activeTerminalKey = 'at-session';
    terminalMap.set('at-session', {
      xterm: { write(text, done) { __writes.push(text); if (done) done(); } },
      text: '',
      port: 'COM316',
    });
    state.terminalText = '';
  `);
  const requests = [];
  probe.sandbox.requestJson = async (url, options) => {
    requests.push({ url, options });
    return {};
  };
  probe.sandbox.saveProfile = async () => true;

  await probe.call('qcExecuteCommand', 'at_at');

  assert.equal(input.value, 'AT');
  assert.equal(requests.length, 1);
  assert.equal(requests[0].options.body.text, 'AT');
  assert.ok(writes.includes('AT\r\n'));
});

test('port scans update the catalog used by recent connections', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.sandbox.renderModalPorts = () => {};
  probe.sandbox.loadPortsTwoPass = async (apply) => {
    apply({ ports: [{ device: 'COM8', role: 'at', roleLabel: 'AT' }] }, { level: 'enriched' });
  };
  await probe.call('loadModalPorts');
  assert.equal(probe.call('isLikelyAtPort', 'COM8'), true);
});

test('the timestamp toolbar control toggles and restores the profile setting', async (t) => {
  const handlers = {};
  const attributes = {};
  const classes = new Set();
  const button = {
    addEventListener(event, handler) { handlers[event] = handler; },
    setAttribute(name, value) { attributes[name] = value; },
    classList: {
      toggle(name, enabled) { if (enabled) classes.add(name); else classes.delete(name); },
    },
  };
  const probe = bootRenderer({ elements: { 'terminal-timestamp-toggle': () => button } });
  t.after(() => probe.cleanup());
  await new Promise((resolve) => setTimeout(resolve, 60));
  let saves = 0;
  probe.sandbox.saveProfile = async () => { saves += 1; };

  assert.equal(attributes['aria-pressed'], 'false');
  handlers.click();
  assert.equal(attributes['aria-pressed'], 'true');
  assert.equal(classes.has('is-active'), true);
  assert.equal(probe.call('readAppSettings').terminalTimestamps, true);
  assert.equal(saves, 1);

  probe.call('applyAppSettings', { terminalTimestamps: false });
  assert.equal(attributes['aria-pressed'], 'false');
  probe.call('applyAppSettings', { terminalTimestamps: true });
  assert.equal(attributes['aria-pressed'], 'true');
  handlers.click();
  assert.equal(probe.call('readAppSettings').terminalTimestamps, false);
});

test('serial timestamping preserves split lines, session boundaries and escape sequences', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  const first = new Date(2026, 11, 7, 19, 24, 51, 123).getTime();
  const second = first + 1000;
  const stamp1 = '[2026-12-07 19:24:51.123] ';
  const stamp2 = '[2026-12-07 19:24:52.123] ';
  const format = (session, text, at, enabled = true) =>
    probe.call('formatSerialTimestampChunk', session, text, at, enabled);

  assert.equal(format('a', 'OK\r', first), `${stamp1}OK\r`);
  assert.equal(format('a', '\n+CS', second), `\n${stamp2}+CS`);
  assert.equal(format('b', 'other\r\n', first), `${stamp1}other\r\n`);
  assert.equal(format('a', 'Q: 9\r\n', second), 'Q: 9\r\n');
  assert.equal(format('a', '\x1b[3', first), '\x1b[3');
  assert.equal(format('a', '1mWARN\x1b[0m\r\n', second), `1m${stamp2}WARN\x1b[0m\r\n`);
  assert.equal(format('a', '\x1b]0;title\ninside\x1b\\READY\r\n', first),
    `\x1b]0;title\ninside\x1b\\${stamp1}READY\r\n`);

  assert.equal(format('a', 'partial', first, false), 'partial');
  assert.equal(format('a', ' tail\r\nnext', second), ` tail\r\n${stamp2}next`,
    'enabling mid-line starts with the next line');
});

test('queued timestamps use arrival time, leave SSH untouched, and feed raw data to automation', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  let now = new Date(2026, 11, 7, 19, 24, 51, 123).getTime();
  probe.sandbox.Date = class extends Date { static now() { return now; } };
  const writes = [];
  const automation = [];
  probe.sandbox.writeMonitoredTerminal = (_term, display, raw) => writes.push({ display, raw });
  probe.sandbox.autoReplyFeedRaw = (raw) => automation.push(raw);
  probe.sandbox.__backgroundWrite = (text) => writes.push({ background: text });
  probe.read(`
    state.terminalTimestamps = true;
    state.sessionId = 'early';
    state.activeTerminalKey = 'early';
    state.sessionsCache = [];
  `);

  probe.call('enqueueTerminalData', 'early', 'hello\r\n');
  probe.call('flushTerminalDataQueue');
  assert.equal(writes.length, 0, 'output waits for its session terminal');
  now += 10_000;
  probe.read(`
    state.sessionsCache = [
      { sessionId: 'early', type: 'serial' },
      { sessionId: 'ssh', type: 'ssh' },
    ];
    terminalMap.set('early', { xterm: {}, text: '' });
    terminalMap.set('ssh', { xterm: { write: __backgroundWrite }, text: '' });
  `);
  probe.call('enqueueTerminalData', 'ssh', '\x1b[2Jlogin: ');
  probe.call('flushTerminalDataQueue');

  assert.deepEqual(writes, [
    { display: '[2026-12-07 19:24:51.123] hello\r\n', raw: 'hello\r\n' },
    { background: '\x1b[2Jlogin: ' },
  ]);
  assert.deepEqual(automation, ['hello\r\n']);
  assert.equal(probe.read('terminalMap.get("ssh").text'), '\x1b[2Jlogin: ');

  writes.length = 0;
  probe.call('enqueueTerminalData', 'early', 'enabled\r\n');
  probe.read('state.terminalTimestamps = false');
  probe.call('enqueueTerminalData', 'early', 'disabled\r\n');
  probe.call('flushTerminalDataQueue');
  assert.equal(writes[0].display, '[2026-12-07 19:25:01.123] enabled\r\ndisabled\r\n');
});

test('active serial data is written to the session terminal, never a stale global xterm', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.read(`
    globalThis.writesA = [];
    globalThis.writesB = [];
    state.sessionId = 'serial-b';
    state.activeTerminalKey = 'serial-b';
    state.sessionsCache = [
      { sessionId: 'serial-a', type: 'serial', port: 'COM229' },
      { sessionId: 'serial-b', type: 'serial', port: 'COM299' },
    ];
    terminalMap.set('serial-a', { xterm: { write: (text) => writesA.push(text) }, text: '' });
    terminalMap.set('serial-b', { xterm: { write: (text) => writesB.push(text) }, text: '' });
    xterm = terminalMap.get('serial-a').xterm;
  `);

  probe.call('enqueueTerminalData', 'serial-b', 'COM299 payload\\r\\n');
  probe.call('flushTerminalDataQueue');

  assert.match(Array.from(probe.read('writesB')).join(''), /COM299 payload/);
  assert.equal(Array.from(probe.read('writesA')).length, 0,
    'a stale global xterm must not receive another session data');
});

test('terminal buffer overflow keeps a proportional reserve before prompting', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());

  assert.equal(probe.call('terminalBufferReserve', 30000), 3000);
  assert.equal(probe.call('terminalBufferCapacity', 30000), 33000);
  assert.equal(probe.call('terminalBufferCapacity', 200000), 220000,
    'the reserve is capped so the largest setting does not double the buffer');
  assert.equal(probe.call('terminalBufferLimitReached', 30000, 30000), false);
  assert.equal(probe.call('terminalBufferLimitReached', 30001, 30000), true);
});

test('the overflow timeout clears the offending session and resets its numbering', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__overflowTerm = {
    buffer: { active: { length: 30001, baseY: 0, cursorY: 0, getLine() { return null; } } },
    write(text) { writes.push(text); },
  };
  probe.read(`
    state.profile.settings.scrollback = 30000;
    state.activeTerminalKey = 'serial-overflow';
    state.sessionId = 'serial-overflow';
    xterm = __overflowTerm;
    terminalMap.set('serial-overflow', { xterm: __overflowTerm, text: 'old output', port: 'COM7' });
  `);

  probe.call('maybePromptTerminalBufferOverflow', probe.sandbox.__overflowTerm, 'serial-overflow');
  const alert = probe.read('state.terminalBufferOverflow');
  assert.equal(alert.sessionId, 'serial-overflow');
  assert.ok(alert.deadline > Date.now());
  assert.equal(probe.read('terminalMap.get("serial-overflow").text'), 'old output');
  probe.call('finishTerminalBufferOverflow', { clear: true, reason: 'timeout' });
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), '');
  assert.equal(probe.read('state.terminalBufferOverflow.deadline'), 0);
  assert.equal(writes[0], '\x1b[H\x1b[2J\x1b[3J', 'the screen and scrollback are both erased');
  assert.match(writes[1], /automatically cleared/, 'the reset marker explains why numbering restarted');
  assert.equal(probe.read('terminalMap.get("serial-overflow").text'), '');
  assert.equal(probe.read('state.terminalText'), '');
});

test('exporting from the overflow dialog writes the retained buffer before clearing it', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  const writes = [];
  const requests = [];
  const rows = ['boot', 'ready', 'OK'];
  probe.sandbox.__overflowTerm = {
    buffer: {
      active: {
        // The setting clamps to 1,000; keep only three readable rows above the
        // cursor while reporting a length just past that user-facing limit.
        length: 1001,
        baseY: 0,
        cursorY: rows.length - 1,
        getLine(row) { return row < rows.length ? { translateToString() { return rows[row]; } } : null; },
      },
    },
    write(text) { writes.push(text); },
  };
  probe.sandbox.probexDesktop.showSaveDialog = async () => ({ filePath: '/tmp/probex-overflow.log' });
  probe.sandbox.requestJson = async (_path, options) => {
    requests.push(options.body);
    return { outputPath: options.body.outputPath };
  };
  probe.read(`
    state.profile.settings.scrollback = 1000;
    state.activeTerminalKey = 'serial-overflow';
    state.sessionId = 'serial-overflow';
    xterm = __overflowTerm;
    terminalMap.set('serial-overflow', { xterm: __overflowTerm, text: 'mirror', port: '/dev/ttyUSB0' });
  `);

  probe.call('maybePromptTerminalBufferOverflow', probe.sandbox.__overflowTerm, 'serial-overflow');
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), 'serial-overflow');
  assert.equal(probe.call('terminalBufferPlainText', probe.sandbox.__overflowTerm), 'boot\nready\nOK');
  await probe.call('exportTerminalBufferOverflow');

  assert.equal(requests.length, 1);
  assert.equal(requests[0].serialPort, '/dev/ttyUSB0');
  assert.match(requests[0].content, /# Port: \/dev\/ttyUSB0/);
  assert.match(requests[0].content, /boot\nready\nOK/);
  assert.equal(writes[0], '\x1b[H\x1b[2J\x1b[3J', 'exporting is followed by the same buffer reset');
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), '');
});

test('alternate-screen log shield holds only kernel console lines and replays after exit', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.read(`
    terminalMap.set('shielded-vi', { xterm: {}, text: '', shieldState: null });
  `);
  const altTerm = { buffer: { active: { type: 'alternate' } } };

  const first = probe.call(
    'shieldTerminalOutputForSession',
    'shielded-vi',
    altTerm,
    'vi header\r\n[  12.345678] ath10k: firmware event\r\nwireless content\r\n',
  );
  assert.equal(first.displayText, 'vi header\r\nwireless content\r\n');
  assert.equal(probe.read("terminalMap.get('shielded-vi').shieldState.hiddenLines"), 1);
  assert.match(probe.read("terminalMap.get('shielded-vi').shieldState.hidden.join('')"), /ath10k/);

  const splitStart = probe.call('shieldTerminalOutputForSession', 'shielded-vi', altTerm, 'vi row\r\n[  13.4');
  assert.equal(splitStart.displayText, 'vi row\r\n');
  const splitEnd = probe.call(
    'shieldTerminalOutputForSession', 'shielded-vi', altTerm, '56] mac80211: beacon loss\r\n',
  );
  assert.equal(splitEnd.displayText, '');
  assert.equal(probe.read("terminalMap.get('shielded-vi').shieldState.hiddenLines"), 2);

  const splitCR = probe.call(
    'shieldTerminalOutputForSession', 'shielded-vi', altTerm, 'vi row\r\n[  14.2] cfg80211: scan done\r',
  );
  assert.equal(splitCR.displayText, 'vi row\r\n');
  const splitLF = probe.call('shieldTerminalOutputForSession', 'shielded-vi', altTerm, '\nvi next row\r\n');
  assert.equal(splitLF.displayText, 'vi next row\r\n', 'the LF that completes a held CRLF belongs to the hidden log');
  assert.equal(probe.read("terminalMap.get('shielded-vi').shieldState.hiddenLines"), 3);

  const exit = probe.call('shieldTerminalOutputForSession', 'shielded-vi', altTerm, '\x1b[?1049l');
  assert.equal(exit.displayText, '\x1b[?1049l');
  assert.equal(exit.releaseAfterWrite, true);

  const writes = [];
  probe.sandbox.__shieldWrites = writes;
  probe.read(`
    terminalMap.get('shielded-vi').xterm = {
      write(text, done) { __shieldWrites.push(text); if (done) done(); },
    };
    state.activeTerminalKey = 'shielded-vi';
  `);
  probe.call('releaseShieldedTerminalLogs', 'shielded-vi', probe.read("terminalMap.get('shielded-vi').xterm"));
  assert.match(writes[0], /replayed 3 held background log lines/);
  assert.match(writes[1], /ath10k/);
  assert.match(writes[1], /cfg80211/);
  assert.equal(probe.read("terminalMap.get('shielded-vi').shieldState.hiddenLines"), 0);
});

test('the alternate-screen log shield leaves normal terminal output untouched', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.read("terminalMap.set('normal-shell', { xterm: {}, text: '', shieldState: null });");
  const result = probe.call(
    'shieldTerminalOutputForSession',
    'normal-shell',
    { buffer: { active: { type: 'normal' } } },
    '[  12.345678] kernel: still visible before vi\r\n',
  );
  assert.equal(result.displayText, '[  12.345678] kernel: still visible before vi\r\n');
  assert.equal(probe.read("terminalMap.get('normal-shell').shieldState.hiddenLines"), 0);
  assert.equal(probe.call('nextTerminalAlternateScreenState', false, '\x1b[?1049h'), true);
  assert.equal(probe.call('nextTerminalAlternateScreenState', true, '\x1b[?1049l'), false);
  assert.equal(probe.call('isKernelConsoleLogLine', 'Jan  1 12:00:00 OpenWrt kern.warn: radio reset'), true);
});

test('the log shield catches wireless telemetry fragments without hiding config or vi status', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  probe.read("terminalMap.set('driver-vi', { xterm: {}, text: '', shieldState: null });");
  const altTerm = { buffer: { active: { type: 'alternate' } } };
  const config = [
    "config wifi-device 'radio0'",
    "\toption type 'mac80211'",
    "\toption path 'platform/soc/soc:ap-ahb/22220000.sdio/mmc_host/mmc2/mmc2:0001/mmc",
    "- wireless 1/52 1%",
    '',
  ].join('\r\n');

  const visible = probe.call('shieldTerminalOutputForSession', 'driver-vi', altTerm, config);
  assert.equal(visible.displayText, config);
  assert.equal(probe.read("terminalMap.get('driver-vi').shieldState.hiddenLines"), 0);

  const telemetry = '                           cket_count= 0; ul dl_rx_bytes= 0; u32 dl_sent_packet_count=0; l_sent_failed_packet_count= 0; ul min_time_per_xfer= 0(ns);';
  const hidden = probe.call('shieldTerminalOutputForSession', 'driver-vi', altTerm, telemetry);
  assert.equal(hidden.displayText, '');
  assert.equal(probe.read("terminalMap.get('driver-vi').shieldState.hiddenLines"), 1);

  const awake = '[65557.4acs_exclude_dfs \'1\'  is awake, awake_cnt = 8381';
  const hiddenAwake = probe.call('shieldTerminalOutputForSession', 'driver-vi', altTerm, awake);
  assert.equal(hiddenAwake.displayText, '');
  assert.equal(probe.read("terminalMap.get('driver-vi').shieldState.hiddenLines"), 2);

  const nextViWrite = "config wifi-device 'radio1'\r\n\toption type 'mac80211'\r\n";
  const afterTelemetry = probe.call('shieldTerminalOutputForSession', 'driver-vi', altTerm, nextViWrite);
  assert.equal(afterTelemetry.displayText, nextViWrite, 'a partial telemetry fragment must not hold the next vi write');
});

test('turning Log Shield off releases both a held line and an unfinished candidate', async (t) => {
  const probe = await boot();
  t.after(() => probe.cleanup());
  const writes = [];
  probe.sandbox.__shieldWrites = writes;
  probe.read(`
    terminalMap.set('shield-toggle', {
      xterm: { write(text, done) { __shieldWrites.push(text); if (done) done(); } },
      text: '',
      shieldState: {
        alternate: true,
        pending: '[  16.7',
        hidden: ['[  15.1] kernel: held while editing\\r\\n'],
        hiddenChars: 32,
        hiddenLines: 1,
        dropped: false,
        inKernelLine: false,
        suppressLeadingLf: false,
        timer: null,
      },
    });
    state.activeTerminalKey = 'shield-toggle';
    state.terminalLogShield = true;
  `);
  probe.call('setTerminalLogShield', false);

  assert.equal(probe.read('state.terminalLogShield'), false);
  assert.equal(writes[0], '[  16.7', 'an unfinished candidate is not lost');
  assert.match(writes[1], /Log Shield disabled/);
  assert.match(writes[2], /held while editing/);
  assert.equal(probe.read("terminalMap.get('shield-toggle').shieldState.hiddenLines"), 0);
});

test('the compact Log Shield button shows its held count inside the same icon box', async (t) => {
  const classes = new Set();
  const attributes = {};
  const button = {
    addEventListener() {},
    classList: {
      toggle(name, enabled) { if (enabled) classes.add(name); else classes.delete(name); },
    },
    setAttribute(name, value) { attributes[name] = value; },
    title: '',
  };
  const count = {
    textContent: '',
    classList: {
      toggle(name, enabled) { if (enabled) classes.add(`count:${name}`); else classes.delete(`count:${name}`); },
    },
  };
  const compactButton = {
    attributes: {},
    addEventListener() {},
    setAttribute(name, value) { this.attributes[name] = value; },
  };
  const compactCount = {
    textContent: '',
    classList: {
      toggle(name, enabled) { if (enabled) classes.add(`compact-count:${name}`); else classes.delete(`compact-count:${name}`); },
    },
  };
  const probe = bootRenderer({
    elements: {
      'terminal-log-shield-toggle': () => button,
      'terminal-log-shield-count': () => count,
      'header-toggle-log-shield': () => compactButton,
      'header-log-shield-compact-count': () => compactCount,
    },
  });
  t.after(() => probe.cleanup());
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.read(`
    state.activeTerminalKey = 'shield-count';
    state.terminalLogShield = true;
    terminalMap.set('shield-count', {
      xterm: {},
      text: '',
      shieldState: { hiddenLines: 23 },
    });
  `);
  probe.call('syncTerminalLogShieldButton');

  assert.equal(count.textContent, '23');
  assert.equal(classes.has('count:hidden'), false);
  assert.equal(classes.has('is-active'), true);
  assert.equal(attributes['aria-pressed'], 'true');
  assert.equal(compactButton.attributes['aria-checked'], 'true');
  assert.equal(compactCount.textContent, '23');
  assert.equal(classes.has('compact-count:hidden'), false);
  assert.match(button.title, /Holding 23 background log lines/);
});

async function bootWithFakeSessionTerminals() {
  const probe = await boot();
  probe.read('state.profile.settings.scrollback = 30000');
  probe.sandbox.FitAddon = null;
  probe.sandbox.WebglAddon = null;
  probe.sandbox.CanvasAddon = null;
  probe.sandbox.ResizeObserver = null;
  probe.sandbox.__terms = [];
  probe.sandbox.Terminal = class {
    constructor(options = {}) {
      this.options = { ...options };
      this.rows = 24;
      this.cols = 80;
      this.buffer = {
        active: {
          length: 0, baseY: 0, cursorY: 0, viewportY: 0,
          getLine() { return null; },
        },
      };
      this.writeParsedHandler = null;
      probe.sandbox.__terms.push(this);
    }
    onRender() {}
    onResize() {}
    onScroll() {}
    onWriteParsed(handler) { this.writeParsedHandler = handler; }
    open() {}
    loadAddon() {}
    onData() {}
    onSelectionChange() {}
    attachCustomKeyEventHandler() {}
    focus() {}
    write() {}
    writeln() {}
    dispose() {}
    emitWriteParsed() { this.writeParsedHandler?.(); }
  };
  probe.read(`
    state.sessionsCache = [
      { sessionId: 'serial-a', type: 'serial', port: 'COM1', state: 'connected' },
      { sessionId: 'serial-b', type: 'serial', port: 'COM2', state: 'connected' },
      { sessionId: 'serial-c', type: 'serial', port: 'COM3', state: 'connected' },
    ];
  `);
  for (const [sessionId, port] of [['serial-a', 'COM1'], ['serial-b', 'COM2'], ['serial-c', 'COM3']]) {
    probe.call('createSessionTerminal', sessionId, port);
  }
  return probe;
}

test('every open session terminal keeps the configured capacity and reserve', async (t) => {
  const probe = await bootWithFakeSessionTerminals();
  t.after(() => probe.cleanup());

  assert.deepEqual(
    JSON.parse(probe.read('JSON.stringify(__terms.map((term) => term.options.scrollback))')),
    [33000, 33000, 33000],
    'background terminals must not be created with a reduced hidden-only cap',
  );

  probe.read(`state.sessionId = 'serial-a'; activateSessionTerminal('serial-a')`);
  assert.deepEqual(
    JSON.parse(probe.read('JSON.stringify(__terms.map((term) => term.options.scrollback))')),
    [33000, 33000, 33000],
  );

  probe.read(`state.sessionId = 'serial-b'; activateSessionTerminal('serial-b')`);
  assert.deepEqual(
    JSON.parse(probe.read('JSON.stringify(__terms.map((term) => term.options.scrollback))')),
    [33000, 33000, 33000],
    'switching ports must neither shrink the previous terminal nor drop the active reserve',
  );
});

test('a background port crossing the buffer limit prompts and queues behind the current dialog', async (t) => {
  const probe = await bootWithFakeSessionTerminals();
  t.after(() => probe.cleanup());

  probe.read(`state.sessionId = 'serial-a'; activateSessionTerminal('serial-a')`);
  probe.read(`
    __terms[1].buffer.active.length = 30001;
    __terms[1].emitWriteParsed();
  `);
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), 'serial-b',
    'an inactive port reaching its limit must raise the overflow dialog while another port is viewed');

  probe.read(`
    __terms[2].buffer.active.length = 30001;
    __terms[2].emitWriteParsed();
  `);
  assert.deepEqual(
    JSON.parse(probe.read('JSON.stringify(state.terminalBufferOverflow.queue)')),
    ['serial-c'],
    'a second overflowing background port waits instead of being trimmed silently',
  );

  probe.call('finishTerminalBufferOverflow', { clear: false });
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), 'serial-c');
});

test('lowering the buffer limit checks every open terminal, active first', async (t) => {
  const probe = await bootWithFakeSessionTerminals();
  t.after(() => probe.cleanup());

  probe.read(`
    state.sessionId = 'serial-a';
    activateSessionTerminal('serial-a');
    __terms[0].buffer.active.length = 20001;
    __terms[1].buffer.active.length = 20001;
    state.profile.settings.scrollback = 10000;
    applyScrollbackToTerminals(10000);
  `);
  assert.equal(probe.read('state.terminalBufferOverflow.sessionId'), 'serial-a',
    'the active terminal keeps prompt priority after a settings change');
  assert.deepEqual(
    JSON.parse(probe.read('JSON.stringify(state.terminalBufferOverflow.queue)')),
    ['serial-b'],
    'already-overflowing background terminals are queued without waiting for another write',
  );
});
