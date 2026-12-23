const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

async function bootExplorer() {
  const classes = new Set();
  const attributes = new Map();
  const probe = bootRenderer({
    elements: {
      'explorer-follow-terminal': () => ({
        addEventListener() {},
        classList: {
          toggle(name, enabled) { if (enabled) classes.add(name); else classes.delete(name); },
          contains: (name) => classes.has(name),
        },
        setAttribute: (name, value) => attributes.set(name, value),
        getAttribute: (name) => attributes.get(name),
      }),
    },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  const requests = [];
  const listings = [];
  probe.sandbox.fxProto = () => 'sftp';
  probe.sandbox.setFxProto = () => {};
  probe.sandbox.setBlockExpanded = () => {};
  probe.sandbox.updateFxConnectionStatus = () => {};
  probe.sandbox.updateFooterStatus = () => {};
  probe.sandbox.recordAppEvent = () => {};
  probe.sandbox.refreshSessionsDebounced = () => {};
  probe.sandbox.renderExplorerTree = (entries, message) => listings.push({ entries, message });
  probe.sandbox.resetExplorerTree = (entries) => listings.push({ entries });
  probe.sandbox.renderFxTree = () => {};
  probe.sandbox.showFxOutput = () => {};
  probe.sandbox.requestJsonWithTimeout = async (url, options) => {
    requests.push({ url, body: options.body });
    return { path: '/home/new', entries: [{ path: '/home/new/data', name: 'data', isDir: true }] };
  };
  probe.read(`
    state.sessionsCache = [
      { sessionId: 'old', type: 'ssh', state: 'connected', host: 'old-host', username: 'old-user' },
      { sessionId: 'new', type: 'ssh', state: 'connecting', host: 'new-host', sshPort: 2222,
        username: '', fileTransferReady: false }
    ];
    state.sessionId = 'old';
    els.fxPassword.value = 'old-password';
    els.fxKeyFile.value = '/old/key';
    els.fxCurrentPath.value = '/old/path';
    els.explorerPath.value = '/old/path';
  `);
  return { probe, requests, listings };
}

test('SSH connected waits for authentication, then lists the selected session once it is ready', async () => {
  const { probe, requests, listings } = await bootExplorer();
  try {
    probe.read("state.sessionId = 'new'; state.fileTransferSshSessionId = ''");
    await probe.call('handleSocketMessage', { type: 'session.state', sessionId: 'new', state: 'connected' });
    assert.equal(requests.length, 0, 'a login/password prompt is not SFTP readiness');
    await probe.call('handleSocketMessage', {
      type: 'ssh.ready',
      session: { sessionId: 'new', type: 'ssh', state: 'connected', host: 'new-host',
        sshPort: 2222, username: 'new-user', fileTransferReady: true },
    });
    assert.equal(requests.length, 1);
    assert.equal(requests[0].url, '/api/sftp/list');
    assert.equal(requests[0].body.sshSessionId, 'new');
    assert.equal(requests[0].body.host, 'new-host');
    assert.equal(requests[0].body.port, 2222);
    assert.equal(requests[0].body.username, 'new-user', 'interactive username must be refreshed');
    assert.equal(requests[0].body.password, '');
    assert.equal(requests[0].body.keyFile, undefined);
    assert.equal(requests[0].body.path, '.');
    assert.equal(probe.read('els.explorerPath.value'), '/home/new');
    assert.ok(listings.some((item) => item.entries?.[0]?.name === 'data'));
    assert.equal(probe.read('state.sessionId'), 'new', 'refreshing Explorer does not change terminals');
  } finally {
    probe.cleanup();
  }
});

test('ready-before-cache and duplicate notifications issue only one initial listing', async () => {
  const { probe, requests } = await bootExplorer();
  try {
    probe.read("state.sessionsCache = []; state.sessionId = 'new'");
    const session = { sessionId: 'new', type: 'ssh', state: 'connected', host: 'new-host',
      username: 'user', fileTransferReady: true };
    await probe.call('handleSocketMessage', { type: 'ssh.ready', session });
    await probe.call('handleSocketMessage', { type: 'session.state', sessionId: 'new', state: 'connected' });
    await probe.call('refreshExplorerForSshSession', session);
    assert.equal(requests.length, 1);
    assert.equal(probe.read('state.sessionsCache[0].username'), 'user');
  } finally {
    probe.cleanup();
  }
});

test('fast connections browse without waiting for another socket notification', async () => {
  const { probe, requests } = await bootExplorer();
  try {
    probe.read(`
      state.sessionsCache.push(
        { sessionId: 'fast', type: 'ssh', state: 'connected', host: 'fast-host', fileTransferReady: true },
        { sessionId: 'serial', type: 'serial', state: 'connected' });
      state.sessionId = 'fast';
    `);
    await probe.call('refreshExplorerForSshSession');
    assert.equal(requests.length, 1);
    assert.equal(requests[0].body.sshSessionId, 'fast');
    probe.read("state.sessionId = 'serial'");
    await probe.call('refreshExplorerForSshSession');
    assert.equal(requests.length, 1);
  } finally {
    probe.cleanup();
  }
});

test('a late connect response does not overwrite the authenticated interactive username', async () => {
  const { probe, requests } = await bootExplorer();
  try {
    probe.read(`
      nsModal.sshHost.value = 'new-host';
      nsModal.sshPort.value = '2222';
      nsModal.sshCommand.value = '';
      nsModal.sshUser.value = '';
      nsModal.sshAuthMethod.value = 'prompt';
    `);
    probe.sandbox.activateSessionById = (id) => { probe.read(`state.sessionId = '${id}'`); };
    probe.sandbox.requestJson = async () => ({
      sessionId: 'new', type: 'ssh', state: 'connecting', host: 'new-host',
      sshPort: 2222, username: '', fileTransferReady: false,
    });
    probe.sandbox.refreshSessions = async () => {
      await probe.call('handleSocketMessage', {
        type: 'ssh.ready',
        session: { sessionId: 'new', type: 'ssh', state: 'connected', host: 'new-host',
          sshPort: 2222, username: 'authenticated-user', fileTransferReady: true },
      });
    };
    await probe.call('connectSshFromModal');
    assert.equal(requests.length, 1);
    assert.equal(probe.read('els.fxUser.value'), 'authenticated-user');
    assert.equal(probe.read('els.explorerPath.value'), '/home/new');
  } finally {
    probe.cleanup();
  }
});

test('automatic listing failures remain visible in Explorer', async () => {
  const { probe, listings } = await bootExplorer();
  try {
    probe.sandbox.requestJsonWithTimeout = async () => { throw new Error('Permission denied'); };
    await probe.call('refreshExplorerForSshSession', {
      sessionId: 'new', type: 'ssh', state: 'connected', host: 'new-host', fileTransferReady: true,
    });

    assert.match(listings.at(-1).message, /SFTP authentication failed/);
  } finally {
    probe.cleanup();
  }
});

test('a slower listing of the previous tab cannot replace the newly selected SSH session', async () => {
  const { probe, listings } = await bootExplorer();
  try {
    const pending = new Map();
    probe.sandbox.requestJsonWithTimeout = (url, options) => new Promise((resolve) => {
      pending.set(options.body.sshSessionId, resolve);
    });
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'first', type: 'ssh', state: 'connected', host: 'first-host', fileTransferReady: true },
        { sessionId: 'second', type: 'ssh', state: 'connected', host: 'second-host', fileTransferReady: true },
      ];
      state.sessionId = 'first';
    `);
    const first = probe.call('syncExplorerWithActiveSession');
    probe.read("state.sessionId = 'second'");
    const second = probe.call('syncExplorerWithActiveSession');
    pending.get('second')({ path: '/second', entries: [{ name: 'second-dir' }] });
    await second;
    pending.get('first')({ path: '/first', entries: [{ name: 'first-dir' }] });
    await first;
    assert.equal(probe.read('els.explorerPath.value'), '/second');
    assert.equal(probe.read('state.fileTransferSshSessionId'), 'second');
    assert.ok(listings.some((item) => item.entries?.[0]?.name === 'second-dir'));
    assert.ok(!listings.some((item) => item.entries?.[0]?.name === 'first-dir'));
  } finally {
    probe.cleanup();
  }
});

test('Explorer follows the selected tab: each SSH shows its own files, serial shows none, and paths are remembered', async () => {
  const { probe, requests, listings } = await bootExplorer();
  try {
    probe.sandbox.requestJsonWithTimeout = async (url, options) => {
      requests.push(options.body);
      return { path: options.body.path === '.' ? `/home/${options.body.sshSessionId}` : options.body.path, entries: [] };
    };
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'serial', type: 'serial', state: 'connected', port: '/dev/ttyUSB0' },
        { sessionId: 'a', type: 'ssh', state: 'connected', host: 'a-host', fileTransferReady: true },
        { sessionId: 'b', type: 'ssh', state: 'connected', host: 'b-host', fileTransferReady: true },
      ];
      state.fileTransferSshSessionId = '';
      state.sessionId = 'a';
    `);
    await probe.call('syncExplorerWithActiveSession');
    assert.equal(requests.at(-1).sshSessionId, 'a');
    await probe.call('explorerBrowse', '/home/a/src');

    probe.read("state.sessionId = 'b'");
    await probe.call('syncExplorerWithActiveSession');
    assert.equal(requests.at(-1).sshSessionId, 'b');
    assert.equal(requests.at(-1).path, '.');

    probe.read("state.sessionId = 'serial'");
    const count = requests.length;
    await probe.call('syncExplorerWithActiveSession');
    assert.equal(requests.length, count, 'a serial tab lists nothing');
    assert.equal(probe.read('state.fileTransferSshSessionId'), '');
    assert.match(listings.at(-1).message, /not SSH/);
    await probe.call('explorerBrowse');
    assert.equal(requests.length, count, 'Refresh on a serial tab does not reach any SSH host');

    probe.read("state.sessionId = 'a'");
    await probe.call('syncExplorerWithActiveSession');
    assert.equal(requests.at(-1).sshSessionId, 'a');
    assert.equal(requests.at(-1).path, '/home/a/src', 'switching back returns to the folder left open');
  } finally {
    probe.cleanup();
  }
});

test('Explorer close targets the selected SSH session, and a disconnect clears the tree', async () => {
  const { probe, listings } = await bootExplorer();
  try {
    const deleted = [];
    probe.sandbox.requestJson = async (url, options) => { deleted.push({ url, method: options?.method }); return {}; };
    probe.sandbox.refreshSessions = async () => {};
    probe.sandbox.appendTerminal = () => {};
    probe.read(`
      state.sessionsCache[0].fileTransferReady = true;
      state.fileTransferSshSessionId = '';
    `);
    await probe.call('syncExplorerWithActiveSession');
    assert.equal(probe.read('state.fileTransferSshSessionId'), 'old');
    await probe.call('handleSocketMessage', { type: 'session.state', sessionId: 'old', state: 'disconnected' });
    assert.equal(probe.read('state.fileTransferSshSessionId'), '');
    assert.match(listings.at(-1).message, /SSH session disconnected/);

    probe.read("state.sessionId = 'new'; state.sessionsCache[1].state = 'connected'; state.sessionsCache[1].fileTransferReady = true");
    await probe.call('syncExplorerWithActiveSession');
    probe.call('updateExplorerCloseButton');
    await probe.call('closeSession', probe.read('state.fileTransferSshSessionId'));
    assert.deepEqual(deleted, [{ url: '/api/sessions/new', method: 'DELETE' }]);
  } finally {
    probe.cleanup();
  }
});

test('switching SSH sessions while choosing an upload cannot redirect it to the new host', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  probe.sandbox.showEditorToast = () => {};
  probe.sandbox.confirm = () => true;
  await probe.call('syncExplorerWithActiveSession');
  let resolveDialog;
  probe.sandbox.probexDesktop.showOpenDialog = () => new Promise((resolve) => { resolveDialog = resolve; });
  const upload = probe.call('explorerUploadDialog', '/old/path', 'file');
  probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
  await probe.call('syncExplorerWithActiveSession');
  resolveDialog({ filePaths: ['/tmp/example.txt'] });
  await upload;
  assert.ok(!requests.some((request) => request.url === '/api/sftp/upload'));
  assert.match(messages.at(-1), /session changed/i);
});

test('an upload chosen without changing sessions uses the original SSH target', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  probe.sandbox.showEditorToast = () => {};
  probe.sandbox.confirm = () => true;
  probe.sandbox.probexDesktop.showOpenDialog = async () => ({ filePaths: ['/tmp/example.txt'] });
  await probe.call('syncExplorerWithActiveSession');
  await probe.call('explorerUploadDialog', '/old/path', 'file');
  const upload = requests.find((request) => request.url === '/api/sftp/upload');
  assert.equal(upload.body.sshSessionId, 'old');
  assert.equal(upload.body.remotePath, '/old/path/example.txt');
});

test('switching SSH sessions while entering a name cancels creation on either host', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  probe.sandbox.showEditorToast = () => {};
  await probe.call('syncExplorerWithActiveSession');
  let resolveInput;
  probe.sandbox.promptExplorerInput = () => new Promise((resolve) => { resolveInput = resolve; });
  const create = probe.call('explorerCreateEntry', '/old/path', 'file');
  probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
  await probe.call('syncExplorerWithActiveSession');
  resolveInput('example.txt');
  await create;
  assert.ok(!requests.some((request) => request.url === '/api/sftp/write'));
  assert.match(messages.at(-1), /session changed/i);
});

test('a completed operation on the previous host does not alter the new Explorer view', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  probe.sandbox.showEditorToast = () => {};
  probe.sandbox.confirm = () => true;
  await probe.call('syncExplorerWithActiveSession');
  let finishDelete;
  probe.sandbox.requestJsonWithTimeout = (url, options) => {
    requests.push({ url, body: options.body });
    if (url === '/api/sftp/delete') return new Promise((resolve) => { finishDelete = resolve; });
    return Promise.resolve({ path: options.body.path, entries: [] });
  };
  const deletion = probe.call('explorerDeleteEntries', [{ path: '/old/path/file.txt', isDir: false }]);
  probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
  await probe.call('syncExplorerWithActiveSession');
  const count = requests.length;
  finishDelete({ ok: true });
  await deletion;
  assert.equal(requests.length, count, 'the previous operation must not refresh old paths on the new host');
  assert.match(messages.at(-1), /session changed/i);
});

test('a failed local path check stops an Explorer download', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  probe.sandbox.showEditorToast = () => {};
  probe.sandbox.probexDesktop.showOpenDialog = async () => ({ filePaths: ['/tmp'] });
  probe.sandbox.probexDesktop.statPaths = async (paths) => paths.map((path, index) => ({
    path, exists: false, isDir: false, ...(index ? {} : { error: 'Permission denied' }),
  }));
  await probe.call('syncExplorerWithActiveSession');
  await probe.call('explorerDownloadEntries', [
    { path: '/old/a.txt', isDir: false },
    { path: '/old/b.txt', isDir: false },
  ]);
  assert.ok(!requests.some((request) => request.url === '/api/sftp/download'));
  assert.match(messages.at(-1), /Permission denied/);
});

test('a late operation refresh cannot replace the new SSH session tree', async (t) => {
  const { probe } = await bootExplorer();
  t.after(() => probe.cleanup());
  await probe.call('syncExplorerWithActiveSession');
  let finishOldListing;
  probe.sandbox.requestJsonWithTimeout = (url, options) => {
    if (options.body.sshSessionId === 'old') {
      return new Promise((resolve) => { finishOldListing = resolve; });
    }
    return Promise.resolve({ path: '/new', entries: [] });
  };
  const refresh = probe.call('explorerRefreshAfter', []);
  probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
  await probe.call('syncExplorerWithActiveSession');
  probe.read("state.explorer.roots = [{ path: '/new/current' }]");
  finishOldListing({ entries: [{ path: '/old/stale' }] });
  await refresh;
  assert.equal(probe.read('state.explorer.roots[0].path'), '/new/current');
});

test('an internal drag cannot move paths from an old SSH session on a new one', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  probe.sandbox.showEditorToast = () => {};
  await probe.call('syncExplorerWithActiveSession');
  const target = probe.call('captureExplorerSession');
  const payload = JSON.stringify({ paths: ['/old/file.txt'], target });
  probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
  await probe.call('syncExplorerWithActiveSession');
  await probe.call('explorerDrop', {
    preventDefault() {}, stopPropagation() {},
    dataTransfer: { getData: () => payload, files: [] },
  }, '/new');
  assert.ok(!requests.some((request) => /\/api\/sftp\/(move|copy)/.test(request.url)));
  assert.match(messages.at(-1), /session changed/i);
});

test('Follow tracks the selected terminal and notices cwd changes without parsing typed cd', async () => {
  const { probe, requests } = await bootExplorer();
  try {
    let tick;
    let cwd = '/home/old';
    const queries = [];
    probe.sandbox.setInterval = (callback) => { tick = callback; return 42; };
    probe.sandbox.clearInterval = () => {};
    probe.sandbox.requestJson = async (url, options) => {
      queries.push(options.body.sshSessionId);
      return { cwd };
    };
    probe.sandbox.requestJsonWithTimeout = async (url, options) => {
      requests.push(options.body);
      return { path: options.body.path, entries: [] };
    };
    await probe.call('followTerminalFolder');
    assert.equal(probe.read('state.explorer.followTerminal'), true);
    const button = probe.element('explorer-follow-terminal');
    assert.equal(button.classList.contains('is-active'), true);
    assert.equal(button.getAttribute('aria-pressed'), 'true');
    assert.match(button.getAttribute('title'), /click to stop/);
    assert.equal(requests[0].sshSessionId, 'old');
    assert.equal(requests[0].path, '/home/old');
    await probe.call('syncTerminalFolder');
    assert.equal(requests.length, 1, 'unchanged cwd must not reload the tree');
    cwd = '/home/old/1803_sdk';
    await probe.call('syncTerminalFolder');
    assert.equal(requests[1].path, '/home/old/1803_sdk');
    probe.read("Object.assign(state.sessionsCache[1], { state: 'connected', fileTransferReady: true }); state.sessionId = 'new'");
    cwd = '/home/new/path with spaces';
    await probe.call('syncTerminalFolder');
    assert.equal(queries.at(-1), 'new');
    assert.equal(requests[2].sshSessionId, 'new');
    assert.equal(requests[2].path, cwd);
    assert.equal(typeof tick, 'function');
    await probe.call('followTerminalFolder');
    await probe.call('syncTerminalFolder');
    assert.equal(probe.read('state.explorer.followTerminal'), false);
    assert.equal(button.classList.contains('is-active'), false);
    assert.equal(button.getAttribute('aria-pressed'), 'false');
    assert.match(button.getAttribute('title'), /toggle automatic tracking/);
    assert.equal(requests.length, 3);
  } finally {
    probe.cleanup();
  }
});

test('Follow ignores a cwd response after the terminal changes or tracking is stopped', async () => {
  const { probe, requests } = await bootExplorer();
  try {
    let resolve;
    probe.sandbox.requestJson = () => new Promise((done) => { resolve = done; });
    const start = probe.call('followTerminalFolder');
    probe.read("state.sessionId = 'new'");
    resolve({ cwd: '/old/late' });
    await start;
    assert.equal(requests.length, 0);
    probe.read("state.sessionsCache[1].state = 'connected'");
    const pending = probe.call('syncTerminalFolder');
    await probe.call('followTerminalFolder');
    resolve({ cwd: '/new/late' });
    await pending;
    assert.equal(requests.length, 0);
  } finally {
    probe.cleanup();
  }
});

test('Follow reports unsupported cwd tracking and stops polling rather than showing a fake home directory', async () => {
  const { probe, listings } = await bootExplorer();
  try {
    probe.sandbox.requestJson = async () => { throw new Error('Terminal folder tracking is unavailable'); };
    await probe.call('followTerminalFolder');
    assert.match(listings.at(-1).message, /tracking is unavailable/);
    assert.equal(probe.read('state.explorer.followTerminal'), false);
    assert.equal(probe.read('state.explorer.followTimer'), null);
    assert.equal(probe.element('explorer-follow-terminal').classList.contains('is-active'), false);
    assert.equal(probe.element('explorer-follow-terminal').getAttribute('aria-pressed'), 'false');
  } finally {
    probe.cleanup();
  }
});

test('terminal cells allow low glyphs and SSH sends Tab and underscores without rewriting', async () => {
  const { probe } = await bootExplorer();
  try {
    let options;
    probe.sandbox.Terminal = class {
      constructor(value) { options = value; }
      onRender() {}
      onResize() {}
      onScroll() {}
      onWriteParsed() {}
      open() {}
    };
    probe.sandbox.FitAddon = null;
    probe.call('createTerminalInstance', { host: { appendChild() {} }, scrollback: 10000 });
    assert.equal(options.lineHeight, 1.2);
    const sent = [];
    probe.sandbox.requestJson = async (url, options) => sent.push({ url, body: options.body });
    await probe.call('sendRawData', 'cd 1803', 'old');
    await probe.call('sendRawData', '\t', 'old');
    await probe.call('sendRawData', '_sdk', 'old');
    assert.equal(sent[1].body.text, '\t', 'Tab must reach the remote shell, not be locally expanded');
    assert.equal(sent[2].body.text, '_sdk');
    assert.equal(sent[2].url, '/api/ssh/old/send-text');
  } finally {
    probe.cleanup();
  }
});

// A stand-in for the DOM node a drag is over: `closest` answers for a row
// (with `path`) or for a folder's empty filler (with `dropDir`).
function dragNode({ path, dropDir } = {}) {
  return {
    closest(selector) {
      if (path && selector.startsWith('.explorer-row')) {
        return { dataset: { path }, classList: { contains: () => true } };
      }
      if (dropDir && selector === '[data-drop-dir]') return { dataset: { dropDir } };
      return null;
    },
  };
}

function seedExplorerTree(probe) {
  probe.read(`
    els.explorerPath.value = '/home/u';
    state.explorer.index = new Map([
      ['/home/u/src', { path: '/home/u/src', isDir: true }],
      ['/home/u/src/lib', { path: '/home/u/src/lib', isDir: true }],
      ['/home/u/src/main.c', { path: '/home/u/src/main.c', isDir: false }],
      ['/home/u/README', { path: '/home/u/README', isDir: false }],
    ]);
  `);
}

test('a drop aims at the folder under the pointer, as in VS Code', async (t) => {
  const { probe } = await bootExplorer();
  t.after(() => probe.cleanup());
  seedExplorerTree(probe);
  const dirFor = (node) => probe.call('explorerDropDirFor', node);
  assert.equal(dirFor(dragNode({ path: '/home/u/src' })), '/home/u/src');
  assert.equal(dirFor(dragNode({ path: '/home/u/src/main.c' })), '/home/u/src', 'a file row stands for its folder');
  assert.equal(dirFor(dragNode({ path: '/home/u/README' })), '/home/u', 'a top-level file is the browsed folder');
  assert.equal(dirFor(dragNode({ dropDir: '/home/u/src/lib' })), '/home/u/src/lib', "an empty folder's filler row");
  assert.equal(dirFor(dragNode()), '/home/u', 'blank space is the browsed folder');
});

test('files dragged in from the OS can be dropped on any row, not only blank space', async (t) => {
  const { probe } = await bootExplorer();
  t.after(() => probe.cleanup());
  seedExplorerTree(probe);
  probe.sandbox.applyExplorerDropHighlight = () => {};
  probe.sandbox.setExplorerStatus = () => {};
  for (const path of ['/home/u/src', '/home/u/src/main.c']) {
    let accepted = false;
    const event = {
      target: dragNode({ path }), clientY: 100,
      preventDefault() { accepted = true; },
      dataTransfer: { types: ['Files'], dropEffect: '' },
    };
    probe.call('explorerTreeDragOver', event);
    assert.equal(accepted, true, `drop allowed over ${path}`);
    assert.equal(event.dataTransfer.dropEffect, 'copy');
    assert.equal(probe.read('state.explorer.dropTarget'), '/home/u/src');
  }
});

test('a folder cannot be dragged into itself or below itself', async (t) => {
  const { probe, requests } = await bootExplorer();
  t.after(() => probe.cleanup());
  seedExplorerTree(probe);
  probe.sandbox.applyExplorerDropHighlight = () => {};
  const messages = [];
  probe.sandbox.setExplorerStatus = (message) => messages.push(message);
  await probe.call('syncExplorerWithActiveSession');
  probe.read("state.explorer.dragging = { entries: [{ path: '/home/u/src', isDir: true }], target: captureExplorerSession() }");
  let accepted = false;
  probe.call('explorerTreeDragOver', {
    target: dragNode({ path: '/home/u/src/lib' }), clientY: 100,
    preventDefault() { accepted = true; },
    dataTransfer: { types: ['application/x-probex-explorer'], dropEffect: '' },
  });
  assert.equal(accepted, false);
  assert.equal(probe.read('state.explorer.dropTarget'), null);
  const target = probe.call('captureExplorerSession');
  const payload = JSON.stringify({ paths: ['/home/u/src'], target });
  requests.length = 0;
  await probe.call('explorerDrop', {
    preventDefault() {}, stopPropagation() {},
    dataTransfer: { getData: () => payload, files: [] },
  }, '/home/u/src/lib');
  assert.ok(!requests.some((request) => /\/api\/sftp\/(move|copy)/.test(request.url)));
  assert.match(messages.at(-1), /into itself/);
});

test('paste and new-item actions land in the focused folder', async (t) => {
  const { probe } = await bootExplorer();
  t.after(() => probe.cleanup());
  seedExplorerTree(probe);
  const focusDir = (path) => {
    probe.read(`state.explorer.selectedPath = ${JSON.stringify(path)}; state.explorer.selectedPaths = new Set([${JSON.stringify(path)}])`);
    return probe.call('explorerFocusDir');
  };
  assert.equal(focusDir('/home/u/src/lib'), '/home/u/src/lib');
  assert.equal(focusDir('/home/u/src/main.c'), '/home/u/src');
  assert.equal(focusDir('/home/u/README'), '/home/u');
});
