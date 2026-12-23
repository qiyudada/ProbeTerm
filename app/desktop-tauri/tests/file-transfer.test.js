const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

function node(value = '') {
  const classes = new Set();
  const attributes = new Map();
  let html = '';
  const element = {
    value, checked: true, disabled: false, textContent: '', title: '', dataset: {}, style: {},
    children: [], handlers: {},
    classList: {
      add(...names) { names.forEach((name) => classes.add(name)); },
      remove(...names) { names.forEach((name) => classes.delete(name)); },
      contains: (name) => classes.has(name),
      toggle(name, force = !classes.has(name)) {
        if (force) classes.add(name); else classes.delete(name);
        return force;
      },
    },
    addEventListener(type, handler) { (this.handlers[type] ||= []).push(handler); },
    setAttribute(name, val) { attributes.set(name, String(val)); },
    getAttribute(name) { return attributes.get(name) ?? null; },
    removeAttribute(name) { attributes.delete(name); },
    appendChild(child) { this.children.push(child); },
    querySelectorAll(selector) { return selector === '.fx-tree-row' ? this.children : []; },
    querySelector(selector) { return this.parts?.[selector] || null; },
    focus() {},
  };
  Object.defineProperty(element, 'innerHTML', {
    get: () => html,
    set: (next) => { html = next; element.children = []; },
  });
  return element;
}

async function bootTransfer(proto = 'ftp') {
  const defaults = {
    'fx-port': proto === 'sftp' ? '22' : '21',
    'fx-current-path': '.',
    'fx-list-path': '.',
  };
  const ids = [
    'fx-host', 'fx-port', 'fx-user', 'fx-password', 'fx-key-file', 'fx-strict-check', 'fx-passive',
    'fx-connection-mode', 'fx-connection-label', 'fx-use-active-ssh', 'fx-sftp-extra', 'fx-ftp-extra',
    'fx-current-path', 'fx-filter', 'fx-tree-count', 'fx-selection', 'fx-tree', 'fx-refresh-btn', 'fx-up-btn',
    'fx-list-path', 'fx-list-btn', 'fx-list-output', 'fx-upload-local', 'fx-upload-local-browse',
    'fx-upload-remote', 'fx-upload-btn', 'fx-upload-progress', 'fx-upload-output', 'fx-download-remote',
    'fx-download-local', 'fx-download-local-browse', 'fx-download-btn', 'fx-download-progress',
    'fx-download-output', 'fx-delete-remote', 'fx-delete-btn', 'fx-delete-output', 'editor-textarea',
    'editor-stage', 'editor-status', 'editor-save-btn', 'editor-path', 'editor-log-viewer', 'editor-log-scroll',
    'editor-log-spacer', 'editor-log-rows', 'editor-log-search', 'editor-log-case', 'editor-log-count', 'editor-log-goto',
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, node(defaults[id] || '')]));
  for (const kind of ['upload', 'download']) {
    nodes[`fx-${kind}-progress`].parts = {
      '.fx-progress-bar': node(),
      '.fx-progress-target': node(),
      span: node(),
    };
  }
  const tabs = ['ftp', 'sftp'].map((name) => {
    const tab = node();
    tab.dataset.xferProto = name;
    tab.classList.toggle('is-active', name === proto);
    return tab;
  });
  const activeTab = { dataset: {} };
  Object.defineProperty(activeTab.dataset, 'xferProto', {
    get: () => tabs.find((tab) => tab.classList.contains('is-active'))?.dataset.xferProto,
  });
  const probe = bootRenderer({
    elements: Object.fromEntries(ids.map((id) => [id, () => nodes[id]])),
    querySelector: { '[data-xfer-proto].is-active': () => activeTab },
    querySelectorAll: { '[data-xfer-proto]': () => tabs },
  });
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.sandbox.document.createElement = () => node();
  probe.sandbox.AbortController = AbortController;
  probe.sandbox.confirm = () => true;
  probe.sandbox.setBlockExpanded = () => {};
  return { probe, nodes, tabs };
}

function dispatch(element, type, event = {}) {
  for (const handler of element.handlers[type] || []) handler(event);
}

test('editing a bound target detaches File Transfer without redirecting the SSH Explorer', async (t) => {
  const { probe, nodes } = await bootTransfer('sftp');
  t.after(() => probe.cleanup());
  const requests = [];
  probe.sandbox.requestJsonWithTimeout = async (url, options) => {
    requests.push({ url, body: { ...options.body } });
    return { path: options.body.path, entries: [] };
  };
  probe.read(`
    state.sessionsCache = [{ sessionId: 'ssh-a', type: 'ssh', state: 'connected',
      host: 'ssh-a.example', sshPort: 2222, username: 'alice', fileTransferReady: true }];
    state.sessionId = 'ssh-a';
  `);
  await probe.call('syncExplorerWithActiveSession');
  const bound = probe.call('fxBuildBody').body;
  assert.equal(bound.sshSessionId, 'ssh-a');
  assert.equal(bound.requireSshSession, true);

  nodes['fx-host'].value = 'manual.example';
  dispatch(nodes['fx-host'], 'input');
  const manual = probe.call('fxBuildBody').body;
  assert.equal(probe.read('state.fileTransfer.mode'), 'manual');
  assert.equal(manual.host, 'manual.example');
  assert.equal(manual.sshSessionId, undefined);
  assert.equal(nodes['fx-connection-mode'].textContent, 'Manual target');

  nodes['fx-current-path'].value = '/manual/directory';
  probe.read("els.explorerPath.value = '/ssh/directory'");
  assert.equal(probe.call('hydrateExplorerFromActiveSsh'), true);
  assert.equal(nodes['fx-host'].value, 'manual.example');
  assert.equal(probe.read('state.fileTransfer.mode'), 'manual');
  assert.equal(probe.read('els.explorerPath.value'), '/ssh/directory');

  await probe.call('explorerList', '/home/alice');
  assert.equal(requests.at(-1).body.host, 'ssh-a.example');
  assert.equal(requests.at(-1).body.sshSessionId, 'ssh-a');
  assert.equal(requests.at(-1).body.requireSshSession, true);
  nodes['fx-download-remote'].value = '/manual/file';
  probe.call('selectExplorerEntry', { path: '/home/alice/other', isDir: false });
  assert.equal(nodes['fx-download-remote'].value, '/manual/file');
});

test('a disconnected or unready SSH session cannot silently become a new connection', async (t) => {
  const { probe, nodes } = await bootTransfer('sftp');
  t.after(() => probe.cleanup());
  probe.sandbox.requestJsonWithTimeout = async (url, options) => ({ path: options.body.path, entries: [] });
  probe.read(`
    state.sessionsCache = [
      { sessionId: 'ssh-a', type: 'ssh', state: 'connected', host: 'server', username: 'alice', fileTransferReady: true },
      { sessionId: 'serial', type: 'serial', state: 'connected' },
      { sessionId: 'pending', type: 'ssh', state: 'connecting', host: 'pending', fileTransferReady: false }
    ];
    state.sessionId = 'ssh-a';
  `);
  await probe.call('syncExplorerWithActiveSession');
  probe.read("state.sessionId = 'serial'");
  await probe.call('syncExplorerWithActiveSession');
  nodes['fx-download-remote'].value = '/remote/file';
  nodes['fx-download-local'].value = '/tmp/file';
  await probe.call('fxDownload');
  assert.match(nodes['fx-download-output'].textContent, /SSH session is not available/);
  probe.read("state.sessionId = 'pending'");
  assert.equal(probe.call('hydrateFileTransferFromActiveSsh'), false);
});

test('late listings cannot replace a newer directory or a changed target', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  nodes['fx-host'].value = 'first.example';
  dispatch(nodes['fx-host'], 'input');
  const pending = [];
  probe.sandbox.requestJsonWithTimeout = (url, options) => new Promise((resolve) => {
    pending.push({ path: options.body.path, resolve });
  });
  const first = probe.call('fxBrowse', '/old');
  const second = probe.call('fxBrowse', '/new');
  pending[1].resolve({ path: '/new', entries: [{ path: '/new/current.txt', isDir: false }] });
  await second;
  pending[0].resolve({ path: '/old', entries: [{ path: '/old/stale.txt', isDir: false }] });
  await first;
  assert.equal(nodes['fx-current-path'].value, '/new');
  assert.equal(probe.read('state.fileTransfer.entries[0].path'), '/new/current.txt');

  const third = probe.call('fxBrowse', '/old-target');
  nodes['fx-host'].value = 'second.example';
  dispatch(nodes['fx-host'], 'input');
  pending[2].resolve({ path: '/old-target', entries: [{ path: '/old-target/stale', isDir: false }] });
  await third;
  assert.equal(nodes['fx-current-path'].value, '.');
  assert.equal(probe.read('state.fileTransfer.entries.length'), 0);
  assert.match(nodes['fx-tree'].innerHTML, /Connect and refresh/);
});

test('the browser filters and sorts entries without treating a folder selection as navigation', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  nodes['fx-current-path'].value = '/logs';
  nodes['fx-upload-local'].value = '/tmp/a.txt';
  probe.call('suggestFxUploadPath');
  const entries = [
    { path: '/logs/file10.txt', isDir: false, size: 10 },
    { path: '/logs/folder', isDir: true },
    { path: '/logs/file2.txt', isDir: false, size: 2 },
  ];
  probe.call('renderFxTree', entries, '');
  assert.deepEqual(nodes['fx-tree'].children.map((row) => row.dataset.path),
    ['/logs/folder', '/logs/file2.txt', '/logs/file10.txt']);
  nodes['fx-filter'].value = 'FILE1';
  dispatch(nodes['fx-filter'], 'input');
  assert.equal(nodes['fx-tree-count'].textContent, '1 / 3 items');
  assert.equal(nodes['fx-tree'].children[0].dataset.path, '/logs/file10.txt');

  probe.call('selectFxEntry', entries[1]);
  assert.equal(nodes['fx-current-path'].value, '/logs');
  assert.equal(nodes['fx-upload-remote'].value, '/logs/a.txt');
  probe.call('selectFxEntry', entries[0]);
  nodes['fx-download-local'].value = '/tmp/file10.txt';
  probe.call('selectFxEntry', entries[2]);
  assert.equal(nodes['fx-download-remote'].value, '/logs/file2.txt');
  assert.equal(nodes['fx-delete-remote'].value, '/logs/file2.txt');
  assert.equal(nodes['fx-download-local'].value, '');

  nodes['fx-filter'].value = '';
  dispatch(nodes['fx-filter'], 'input');
  let opened;
  probe.sandbox.fxBrowse = async (path) => { opened = path; };
  dispatch(nodes['fx-tree'].children[0], 'keydown', { key: 'Enter', preventDefault() {} });
  assert.equal(opened, '/logs/folder');
});

test('suggested upload names follow the source while manually edited destinations stay intact', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  nodes['fx-current-path'].value = '/remote';
  nodes['fx-upload-local'].value = '/tmp/one.bin';
  dispatch(nodes['fx-upload-local'], 'input');
  assert.equal(nodes['fx-upload-remote'].value, '/remote/one.bin');
  nodes['fx-upload-local'].value = 'C:\\files\\two.bin';
  dispatch(nodes['fx-upload-local'], 'input');
  assert.equal(nodes['fx-upload-remote'].value, '/remote/two.bin');
  nodes['fx-upload-remote'].value = '/custom/name.bin';
  dispatch(nodes['fx-upload-remote'], 'input');
  nodes['fx-upload-local'].value = '/tmp/three.bin';
  dispatch(nodes['fx-upload-local'], 'input');
  assert.equal(nodes['fx-upload-remote'].value, '/custom/name.bin');
});

test('uploads confirm known or unverified overwrites and reject directory destinations', async (t) => {
  const { probe } = await bootTransfer();
  t.after(() => probe.cleanup());
  const prompts = [];
  probe.sandbox.confirm = (message) => { prompts.push(message); return false; };
  probe.read("state.fileTransfer.listedPath = '/remote'");
  probe.call('renderFxTree', [
    { path: '/remote/existing.txt', isDir: false },
    { path: '/remote/folder', isDir: true },
  ], '');
  const body = { host: 'server', port: 21, remotePath: '/remote/existing.txt' };
  assert.equal(probe.call('confirmFxUpload', 'ftp', body), false);
  assert.match(prompts.at(-1), /Replace remote file \/remote\/existing\.txt/);
  body.remotePath = '/remote/new.txt';
  assert.equal(probe.call('confirmFxUpload', 'ftp', body), true);
  assert.equal(prompts.length, 1);
  body.remotePath = '/unchecked/new.txt';
  assert.equal(probe.call('confirmFxUpload', 'ftp', body), false);
  assert.match(prompts.at(-1), /Existing files may be replaced/);
  body.remotePath = '/remote/folder';
  assert.throws(() => probe.call('confirmFxUpload', 'ftp', body), /destination is a folder/);
});

test('delete requires confirmation and cannot be submitted twice while pending', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  nodes['fx-host'].value = 'server';
  dispatch(nodes['fx-host'], 'input');
  nodes['fx-delete-remote'].value = '/logs/data.txt';
  let calls = 0;
  let resolve;
  probe.sandbox.requestJsonWithTimeout = () => {
    calls++;
    return new Promise((done) => { resolve = done; });
  };
  probe.sandbox.fxBrowse = async () => {};
  probe.sandbox.confirm = () => false;
  await probe.call('fxDelete');
  assert.equal(calls, 0);
  let prompt;
  probe.sandbox.confirm = (message) => { prompt = message; return true; };
  const pending = probe.call('fxDelete');
  await probe.call('fxDelete');
  assert.equal(calls, 1);
  assert.equal(nodes['fx-delete-btn'].disabled, true);
  assert.match(prompt, /\/logs\/data\.txt.*ftp:\/\/server:21/);
  resolve({ ok: true, output: 'Deleted.' });
  await pending;
  assert.equal(nodes['fx-delete-btn'].disabled, false);
  assert.equal(nodes['fx-delete-remote'].value, '');
});

test('real progress is displayed and an incomplete stream is never reported as success', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  const progress = nodes['fx-upload-progress'];
  const sentinel = probe.read('sendFile.source = { marker: "serial" }');
  const chunks = [
    'event: progress\ndata: {"bytesDone":512,',
    '"bytesTotal":1024,"current":"file"}\n\nevent: done\ndata: {"ok":true,"output":"Uploaded."}\n\n',
  ].map((text) => new TextEncoder().encode(text));
  probe.sandbox.fetch = async () => ({
    ok: true,
    body: { getReader: () => ({ read: async () => chunks.length ? { value: chunks.shift(), done: false } : { done: true } }) },
  });
  const result = await probe.call('streamFxTransfer', 'upload', 'ftp', { host: 'server', port: 21 });
  assert.equal(result.output, 'Uploaded.');
  assert.equal(progress.getAttribute('aria-valuenow'), '50');
  assert.equal(progress.parts['.fx-progress-bar'].style.width, '50%');
  assert.match(progress.parts.span.textContent, /512 B \/ 1\.0 KB · 50%/);
  assert.equal(progress.parts['.fx-progress-target'].textContent, 'ftp://server:21');
  assert.equal(probe.read('sendFile.source'), sentinel, 'file transfer must not replace the serial stream controller');

  probe.call('setFxTransferProgress', 'upload', true, { bytesDone: 512, bytesTotal: 0 });
  assert.equal(progress.getAttribute('aria-valuenow'), null);
  assert.equal(progress.classList.contains('is-indeterminate'), true);
  probe.sandbox.streamSse = async () => ({ events: [] });
  await assert.rejects(probe.call('streamFxTransfer', 'upload', 'ftp', {}), /without confirmation/);
  probe.sandbox.streamSse = async () => ({ events: [{ event: 'cancelled', data: {} }] });
  await assert.rejects(probe.call('streamFxTransfer', 'upload', 'ftp', {}), /destination may be incomplete/);
  probe.sandbox.streamSse = async () => ({ events: [{ event: 'error', data: { message: 'Disk full' } }] });
  await assert.rejects(probe.call('streamFxTransfer', 'upload', 'ftp', {}), /Disk full/);
});

test('a transfer finishing after an SSH switch identifies its original target', async (t) => {
  const { probe, nodes } = await bootTransfer('sftp');
  t.after(() => probe.cleanup());
  probe.sandbox.requestJsonWithTimeout = async (url, options) => ({ path: options.body.path, entries: [] });
  probe.read(`
    state.sessionsCache = [
      { sessionId: 'first', type: 'ssh', state: 'connected', host: 'first-host', username: 'alice', fileTransferReady: true },
      { sessionId: 'second', type: 'ssh', state: 'connected', host: 'second-host', username: 'bob', fileTransferReady: true }
    ];
    state.sessionId = 'first';
  `);
  await probe.call('syncExplorerWithActiveSession');
  nodes['fx-upload-local'].value = '/tmp/data.txt';
  nodes['fx-upload-remote'].value = '/remote/data.txt';
  let rejectTransfer;
  probe.sandbox.streamFxTransfer = () => new Promise((resolve, reject) => { rejectTransfer = reject; });
  const upload = probe.call('fxUpload');
  probe.read("state.sessionId = 'second'");
  await probe.call('syncExplorerWithActiveSession');
  rejectTransfer(new Error('Permission denied'));
  await upload;
  assert.equal(nodes['fx-host'].value, 'second-host');
  assert.match(nodes['fx-upload-output'].textContent, /Permission denied/);
  assert.match(nodes['fx-upload-output'].textContent, /sftp:\/\/alice@first-host:22 · \/remote\/data\.txt/);
});

test('existing download destinations are confirmed and target changes abort preflight', async (t) => {
  const { probe, nodes } = await bootTransfer();
  t.after(() => probe.cleanup());
  nodes['fx-host'].value = 'server';
  dispatch(nodes['fx-host'], 'input');
  nodes['fx-download-remote'].value = '/remote/a.txt';
  nodes['fx-download-local'].value = '/tmp/a.txt';
  let sent = 0;
  probe.sandbox.streamFxTransfer = async () => { sent++; return { ok: true }; };
  probe.sandbox.probexDesktop.statPaths = async () => [{ exists: true, isDir: false }];
  probe.sandbox.confirm = () => false;
  await probe.call('fxDownload');
  assert.equal(sent, 0);

  probe.sandbox.probexDesktop.statPaths = async () => [{ exists: false, isDir: false, error: 'Permission denied' }];
  await probe.call('fxDownload');
  assert.equal(sent, 0);
  assert.match(nodes['fx-download-output'].textContent, /Could not check local path \/tmp\/a\.txt: Permission denied/);

  let resolve;
  probe.sandbox.probexDesktop.statPaths = () => new Promise((done) => { resolve = done; });
  const pending = probe.call('fxDownload');
  nodes['fx-host'].value = 'other-server';
  dispatch(nodes['fx-host'], 'input');
  resolve([{ exists: false, isDir: false }]);
  await pending;
  assert.equal(sent, 0);
  assert.match(nodes['fx-download-output'].textContent, /target changed/);
});

test('the editor keeps the target used to open a file after File Transfer changes', async (t) => {
  const { probe, nodes } = await bootTransfer('sftp');
  t.after(() => probe.cleanup());
  const requests = [];
  probe.sandbox.setActiveTab = () => {};
  probe.sandbox.requestJsonWithTimeout = async (url, options) => {
    requests.push({ url, body: { ...options.body } });
    return url.endsWith('/read') ? { content: 'original' } : { ok: true };
  };
  const first = { proto: 'sftp', body: { host: 'first', port: 22, username: 'alice' } };
  const second = { proto: 'sftp', body: { host: 'second', port: 22, username: 'alice' } };
  await probe.call('openFileInEditor', '/same/path.txt', first);
  nodes['editor-textarea'].value = 'changed';
  probe.call('markEditorDirty');
  probe.sandbox.confirm = () => false;
  await probe.call('openFileInEditor', '/same/path.txt', second);
  assert.equal(requests.length, 1, 'dirty content is not discarded when the same path belongs to another host');
  await probe.call('saveEditorFile');
  assert.equal(requests.at(-1).body.host, 'first');
  assert.equal(requests.at(-1).body.content, 'changed');
});

test('opening an Explorer file externally uses the selected SSH target, not the editor snapshot', async (t) => {
  const { probe } = await bootTransfer('sftp');
  t.after(() => probe.cleanup());
  probe.read(`
    state.editor.target = { host: 'previous-editor', port: 22 };
    state.sessionsCache = [{ sessionId: 'active', type: 'ssh', state: 'connected',
      host: 'active-host', sshPort: 2222, username: 'alice', fileTransferReady: true }];
    state.sessionId = 'active';
  `);
  let opened;
  probe.sandbox.openFileInExternalEditor = async (options) => { opened = options; };
  await probe.call('openRemoteFileInExternalEditor', '/active/file.txt');
  assert.equal(opened.remoteBody.host, 'active-host');
  assert.equal(opened.remoteBody.sshSessionId, 'active');
  assert.equal(opened.remoteBody.requireSshSession, true);
});

function droppedFile(name, content) {
  const bytes = typeof content === 'string' ? new TextEncoder().encode(content) : content;
  return {
    name,
    size: bytes.length,
    slice: (start, end) => droppedFile(name, bytes.subarray(start, end)),
    arrayBuffer: async () => bytes.slice().buffer,
  };
}

// The boot helper stubs every global it does not forward, Uint8Array included.
async function bootViewer(t) {
  const booted = await bootTransfer('sftp');
  t.after(() => booted.probe.cleanup());
  booted.probe.sandbox.Uint8Array = Uint8Array;
  booted.probe.sandbox.setActiveTab = (tab) => booted.probe.read(`state.activeTab = ${JSON.stringify(tab)}`);
  booted.nodes['editor-log-rows'].style.setProperty = () => {};
  return booted;
}

async function dropOnEditor(nodes, file) {
  const event = {
    dataTransfer: { types: ['Files'], files: [file] },
    prevented: false,
    preventDefault() { this.prevented = true; },
  };
  dispatch(nodes['editor-stage'], 'drop', event);
  await new Promise((resolve) => setTimeout(resolve, 10));
  return event;
}

const viewerLines = (probe) => JSON.parse(probe.read('JSON.stringify(state.editor.log && state.editor.log.lines)'));

test('a capture raw.bin dropped on the editor opens cleaned in the read-only log viewer', async (t) => {
  const { probe, nodes } = await bootViewer(t);
  const requests = [];
  probe.sandbox.requestJsonWithTimeout = async (url) => { requests.push(url); return { content: 'remote' }; };
  const event = await dropOnEditor(nodes,
    droppedFile('raw.bin', '\x1b[32m+CSQ: 20,99\x1b[0m\r\nOK\r\n\x00boot\rdone\n<b>\n'));
  assert.equal(event.prevented, true, 'the webview must not navigate to the dropped file');
  assert.deepEqual(viewerLines(probe), ['+CSQ: 20,99', 'OK', 'boot', 'done', '<b>']);
  assert.equal(nodes['editor-log-viewer'].classList.contains('hidden'), false);
  assert.equal(nodes['editor-textarea'].classList.contains('hidden'), true);
  assert.equal(nodes['editor-save-btn'].disabled, true);
  assert.equal(nodes['editor-status'].textContent, 'Read-only · 5 lines');
  assert.match(nodes['editor-log-rows'].innerHTML, /<span class="editor-log-gutter">5<\/span><span class="editor-log-text">&lt;b&gt;/);
  await probe.call('saveEditorFile');
  await probe.call('reloadEditorFile');
  assert.deepEqual(requests, [], 'a local file is never written or re-read over SFTP');

  await probe.call('openFileInEditor', '/remote/file.txt', { proto: 'sftp', body: { host: 'h', port: 22 } });
  assert.equal(nodes['editor-textarea'].value, 'remote');
  assert.equal(nodes['editor-log-viewer'].classList.contains('hidden'), true, 'a remote file goes back to the editable textarea');
});

test('the log viewer searches every line, steps through matches and jumps to a line', async (t) => {
  const { probe, nodes } = await bootViewer(t);
  const lines = Array.from({ length: 5000 }, (_, i) => (i % 1000 === 7 ? `+CME ERROR: ${i}` : `line ${i}`));
  await dropOnEditor(nodes, droppedFile('modem.log', lines.join('\n')));
  assert.equal(probe.read('state.editor.log.lines.length'), 5000);
  assert.doesNotMatch(nodes['editor-log-rows'].innerHTML, /data-line="4000"/, 'only rows on screen are rendered');

  nodes['editor-log-case'].checked = false;
  nodes['editor-log-search'].value = 'cme error';
  probe.call('runEditorLogSearch');
  assert.equal(nodes['editor-log-count'].textContent, '1 / 5');
  assert.equal(probe.read('state.editor.log.focusLine'), 7);
  assert.match(nodes['editor-log-rows'].innerHTML, /<mark>CME ERROR<\/mark>: 7/);
  probe.call('stepEditorLogMatch', 1);
  probe.call('stepEditorLogMatch', 1);
  assert.equal(nodes['editor-log-count'].textContent, '3 / 5');
  assert.match(nodes['editor-log-rows'].innerHTML, /class="editor-log-row is-current" data-line="2008"/);
  probe.call('stepEditorLogMatch', -1);
  probe.call('stepEditorLogMatch', -1);
  probe.call('stepEditorLogMatch', -1);
  assert.equal(nodes['editor-log-count'].textContent, '5 / 5', 'stepping back from the first match wraps');

  nodes['editor-log-case'].checked = true;
  probe.call('runEditorLogSearch');
  assert.equal(nodes['editor-log-count'].textContent, 'No matches');

  nodes['editor-log-goto'].value = '4,321';
  probe.call('goToEditorLogLine');
  assert.equal(probe.read('state.editor.log.focusLine'), 4320);
  assert.match(nodes['editor-log-rows'].innerHTML, /data-line="4321"><span class="editor-log-gutter">4321<\/span><span class="editor-log-text">line 4320/);

  probe.read("state.activeTab = 'editor'");
  assert.equal(probe.call('runAppShortcut', 'go-to-line'), true, 'Go to Line targets the viewer, not the terminal');
});

test('large logs stream in chunks without splitting characters, and scale past the scroll height cap', async (t) => {
  const { probe, nodes } = await bootViewer(t);
  probe.read('editorLocalLimits.chunkBytes = 7');
  await dropOnEditor(nodes, droppedFile('zh.log', '\u6ce8\u518c\u6210\u529f\r\n\u7b2c\u4e8c\u884c\r\n'));
  assert.deepEqual(viewerLines(probe), ['\u6ce8\u518c\u6210\u529f', '\u7b2c\u4e8c\u884c'],
    'a CRLF or a multi-byte character cut by a chunk boundary still decodes');

  probe.read('editorLocalLimits.chunkBytes = 1024; editorLocalLimits.maxBytes = 64');
  await dropOnEditor(nodes, droppedFile('lines.jsonl',
    '{"line": 1, "ts": "2026-12-04T19:44:37.117", "text": "+CSQ: 20,99", "raw_bytes": 11}\n'
    + '{"line": 2, "ts": "2026-12-04T19:44:37.117", "text": "OK", "raw_bytes": 2}\n'));
  assert.deepEqual(viewerLines(probe), [], 'a record cut by the size limit is dropped, not shown half-parsed');
  assert.match(nodes['editor-status'].textContent, /^Read-only · first 64 B of 160 B$/);

  probe.read('editorLocalLimits.maxBytes = 1 << 20');
  await dropOnEditor(nodes, droppedFile('lines.jsonl',
    '{"line": 1, "ts": "2026-12-04T19:44:37.117", "text": "+CSQ: 20,99", "raw_bytes": 11}\n'));
  assert.deepEqual(viewerLines(probe), ['[2026-12-04T19:44:37.117] +CSQ: 20,99']);

  await dropOnEditor(nodes, droppedFile('image.png', new Uint8Array(4096)));
  assert.equal(probe.read('state.editor.open'), false);
  assert.match(nodes['editor-status'].textContent, /image\.png is a binary file/);

  probe.read("state.editor.open = true; state.editor.local = true; state.editor.log = emptyEditorLog(); state.editor.log.lines = Array.from({ length: 2000000 }, (_, i) => 'x' + i)");
  probe.call('scrollEditorLogToLine', 1999999);
  assert.equal(nodes['editor-log-spacer'].style.height, '8000000px', 'the spacer stays under the browser height cap');
  assert.match(nodes['editor-log-rows'].innerHTML, /data-line="2000000"/, 'the last line is still reachable');
});

test('a GBK log is detected and decoded', async (t) => {
  const { probe, nodes } = await bootViewer(t);
  // "注册成功" in GBK.
  await dropOnEditor(nodes, droppedFile('gbk.log', new Uint8Array([0xd7, 0xa2, 0xb2, 0xe1, 0xb3, 0xc9, 0xb9, 0xa6, 0x0a])));
  assert.deepEqual(viewerLines(probe), ['\u6ce8\u518c\u6210\u529f']);
  assert.equal(nodes['editor-status'].textContent, 'Read-only · 1 lines · GB18030');
});
