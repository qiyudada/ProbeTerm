// The Tauri bridge (src-tauri/src/bridge/probex-bridge.js) replaces Electron's
// preload: it must expose `window.probexDesktop`, answer the page's /api
// fetches over IPC with a streamed Response, and turn the event channel into a
// WebSocket the unchanged renderer can read — including sequence gaps.

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const bridgeSource = fs.readFileSync(path.join(__dirname, '..', 'src-tauri', 'src', 'bridge', 'probex-bridge.js'), 'utf8');

const config = {
  appVersion: '9.9.9',
  coreVersion: 'Rust core 9.9.9',
  webviewVersion: 'WebKitGTK 2.50',
  tauriVersion: '2.x',
  initialAppearance: 'light',
  initialTheme: 'violet',
  initialLanguage: 'zh',
  platform: 'linux',
  hasCustomTitleBar: true,
  apiBaseUrl: 'http://127.0.0.1:1234',
  apiToken: 'tok',
  wsUrl: 'ws://127.0.0.1:1234/ws?token=tok',
  wsUrlPrefix: 'ws://127.0.0.1:1234/ws',
};

function loadBridge(onInvoke) {
  const channels = [];
  class Channel { constructor() { this.onmessage = null; channels.push(this); } }
  const calls = [];
  const window = {
    fetch: async () => { throw new Error('native fetch should not be used for /api'); },
    WebSocket: function NativeWebSocket() { this.native = true; },
    addEventListener: () => {},
    __TAURI__: { core: { Channel }, event: { listen: async () => () => {} } },
    __TAURI_INTERNALS__: {
      invoke: async (cmd, args, options) => {
        calls.push({ cmd, args, options });
        return onInvoke ? onInvoke(cmd, args) : null;
      },
    },
  };
  const context = vm.createContext({
    window, document: { addEventListener: () => {} }, console,
    URL, Headers, Request, Response, ReadableStream, AbortController, setTimeout, TextDecoder, TextEncoder, DataView, Uint8Array, ArrayBuffer,
    EventTarget, Event, MessageEvent, CloseEvent: class CloseEvent extends Event {}, DOMException, Blob, URLSearchParams, Promise, BigInt,
  });
  vm.runInContext(bridgeSource.replace('__PROBEX_CONFIG__', JSON.stringify(config)), context, { filename: 'probex-bridge.js' });
  return { window, calls, channels };
}

test('exposes the probexDesktop contract the renderer reads', () => {
  const { window } = loadBridge();
  const bridge = window.probexDesktop;
  assert.equal(bridge.apiBaseUrl, 'http://127.0.0.1:1234');
  assert.equal(bridge.apiToken, 'tok');
  assert.equal(bridge.appVersion, '9.9.9');
  assert.equal(bridge.initialAppearance, 'light');
  assert.equal(bridge.initialTheme, 'violet');
  assert.equal(bridge.initialLanguage, 'zh');
  assert.equal(bridge.hasCustomTitleBar, true);
  assert.equal(bridge.versions.core, 'Rust core 9.9.9');
  for (const fn of ['showOpenDialog', 'showSaveDialog', 'readClipboardFiles', 'readClipboardText', 'startDrag',
    'statPaths', 'openDeviceProperties', 'checkForUpdates', 'checkForAppUpdate', 'installAppUpdate', 'openRelease', 'openExternal', 'minimizeWindow', 'toggleMaximizeWindow', 'closeWindow', 'isWindowMaximized', 'toggleFullScreen',
    'toggleDevTools', 'quitApp', 'onWindowStateChange', 'getPathForFile', 'stageDroppedFiles']) {
    assert.equal(typeof bridge[fn], 'function', fn);
  }
});

test('signed update checks and installs use narrow native commands', async () => {
  const { window, calls, channels } = loadBridge();
  const progress = [];
  const installed = window.probexDesktop.installAppUpdate((event) => progress.push(event));
  const installCall = calls.find((item) => item.cmd === 'desktop_install_app_update');
  assert.ok(installCall.args.onEvent instanceof Object);
  channels.at(-1).onmessage({
    phase: 'downloading', downloaded: 42, contentLength: 100,
  });
  assert.deepEqual(progress, [{
    phase: 'downloading', downloaded: 42, contentLength: 100,
  }]);
  await installed;
  await window.probexDesktop.checkForAppUpdate();
  assert.ok(calls.some((item) => item.cmd === 'desktop_check_for_app_update'));
});

test('update checks and release pages use the narrow native commands', async () => {
  const { window, calls } = loadBridge();
  await window.probexDesktop.checkForUpdates();
  const url = 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0';
  await window.probexDesktop.openRelease(url);
  assert.equal(calls.find((item) => item.cmd === 'desktop_check_for_updates')?.args, undefined);
  assert.equal(calls.find((item) => item.cmd === 'desktop_open_release')?.args.url, url);
});

test('allow-listed external pages use the narrow system browser command', async () => {
  const { window, calls } = loadBridge();
  const url = 'https://ollama.com/download';
  await window.probexDesktop.openExternal(url);
  assert.equal(calls.find((item) => item.cmd === 'desktop_open_external')?.args.url, url);
});

test('Windows device properties go through the narrow native command', async () => {
  const { window, calls } = loadBridge();
  const deviceId = 'USB\\VID_2C7C&PID_6005&MI_02\\6&1b2c3d4&0&0002';
  await window.probexDesktop.openDeviceProperties(deviceId);
  const call = calls.find((item) => item.cmd === 'desktop_open_device_properties');
  assert.equal(call.args.deviceId, deviceId);
});

test('api fetches go over IPC and stream the body back', async () => {
  const { window, calls, channels } = loadBridge((cmd) => {
    if (cmd === 'api_request') {
      const channel = channels[channels.length - 1];
      setTimeout(() => {
        channel.onmessage({ kind: 'head', status: 200, headers: { 'content-type': 'text/event-stream' } });
        channel.onmessage(new TextEncoder().encode('event: progress\ndata: {"sent":1}\n\n').buffer);
        channel.onmessage(new TextEncoder().encode('event: done\ndata: {}\n\n').buffer);
        channel.onmessage({ kind: 'end' });
      }, 0);
    }
    return null;
  });
  const response = await window.fetch('http://127.0.0.1:1234/api/serial/s1/send-file', {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-probex-token': 'tok' },
    body: JSON.stringify({ path: '/tmp/x' }),
  });
  assert.equal(response.status, 200);
  assert.equal(await response.text(), 'event: progress\ndata: {"sent":1}\n\nevent: done\ndata: {}\n\n');
  const request = calls.find((c) => c.cmd === 'api_request');
  assert.equal(request.args.method, 'POST');
  assert.equal(request.args.path, '/api/serial/s1/send-file');
  assert.equal(request.args.body, '{"path":"/tmp/x"}');
});

test('aborting a streaming request tells the core to drop it', async () => {
  const { window, calls } = loadBridge();
  const controller = new AbortController();
  const pending = window.fetch('http://127.0.0.1:1234/api/iperf/stream', { method: 'POST', signal: controller.signal });
  await new Promise((resolve) => setTimeout(resolve, 5));
  assert.ok(calls.some((c) => c.cmd === 'api_request'), 'request should be in flight');
  controller.abort();
  await assert.rejects(pending, (err) => err.name === 'AbortError');
  assert.ok(calls.some((c) => c.cmd === 'api_abort'));
});

test('non-api URLs keep the native fetch and WebSocket', async () => {
  const { window } = loadBridge();
  await assert.rejects(window.fetch('https://example.com/x'), /native fetch/);
  const socket = new window.WebSocket('wss://example.com/live');
  assert.equal(socket.native, true);
});

test('event socket delivers JSON events and serial frames with gap detection', async () => {
  const { window, channels } = loadBridge((cmd) => (cmd === 'events_subscribe' ? 7 : null));
  const socket = new window.WebSocket(config.wsUrl);
  const messages = [];
  socket.addEventListener('message', (event) => messages.push(event.data));
  await new Promise((resolve) => socket.addEventListener('open', resolve));
  const channel = channels[channels.length - 1];
  const frame = (seq, text) => {
    const sid = new TextEncoder().encode('s1');
    const body = new TextEncoder().encode(text);
    const buf = new ArrayBuffer(11 + sid.length + body.length);
    const view = new DataView(buf);
    view.setUint8(0, 1);
    view.setBigUint64(1, BigInt(seq), true);
    view.setUint16(9, sid.length, true);
    new Uint8Array(buf, 11).set(sid);
    new Uint8Array(buf, 11 + sid.length).set(body);
    return buf;
  };
  channel.onmessage({ type: 'session.state', sessionId: 's1', state: 'connected' });
  channel.onmessage(frame(1, 'a'));
  channel.onmessage(frame(4, 'b'));
  assert.equal(messages[0].type, 'session.state');
  assert.equal(messages[1].type, 'serial.data');
  assert.equal(new TextDecoder().decode(messages[1].bytes), 'a');
  assert.equal(messages[1].gap, 0);
  assert.equal(messages[2].gap, 2, 'two dropped chunks must be reported');
});

test('event socket decodes RDP patch frames and tracks their sequence independently', async () => {
  const { window, channels } = loadBridge((cmd) => (cmd === 'events_subscribe' ? 8 : null));
  const socket = new window.WebSocket(config.wsUrl);
  const messages = [];
  socket.addEventListener('message', (event) => messages.push(event.data));
  await new Promise((resolve) => socket.addEventListener('open', resolve));
  const channel = channels[channels.length - 1];
  const frame = (seq, pixels) => {
    const sid = new TextEncoder().encode('rdp_1');
    const buf = new ArrayBuffer(11 + sid.length + 12 + pixels.length);
    const view = new DataView(buf);
    view.setUint8(0, 2);
    view.setBigUint64(1, BigInt(seq), true);
    view.setUint16(9, sid.length, true);
    new Uint8Array(buf, 11).set(sid);
    const fields = 11 + sid.length;
    [640, 480, 10, 20, 2, 1].forEach((value, index) => {
      view.setUint16(fields + index * 2, value, true);
    });
    new Uint8Array(buf, fields + 12).set(pixels);
    return buf;
  };
  channel.onmessage(frame(1, [1, 2, 3, 4, 5, 6, 7, 8]));
  channel.onmessage(frame(4, [9, 10, 11, 12, 13, 14, 15, 16]));

  assert.equal(messages[0].type, 'rdp.frame');
  assert.equal(messages[0].sessionId, 'rdp_1');
  assert.equal(messages[0].width, 640);
  assert.equal(messages[0].height, 480);
  assert.equal(messages[0].x, 10);
  assert.equal(messages[0].y, 20);
  assert.equal(messages[0].patchWidth, 2);
  assert.equal(messages[0].patchHeight, 1);
  assert.deepEqual([...messages[0].pixels], [1, 2, 3, 4, 5, 6, 7, 8]);
  assert.equal(messages[0].gap, 0);
  assert.equal(messages[1].gap, 2, 'dropped RDP patches must trigger a redraw');
});

test('event socket sends terminal input through the direct input command in order', async () => {
  const { window, calls } = loadBridge((cmd) => (cmd === 'events_subscribe' ? 11 : null));
  const socket = new window.WebSocket(config.wsUrl);
  await new Promise((resolve) => socket.addEventListener('open', resolve));
  socket.send(JSON.stringify({ type: 'session.input', sessionId: 'adb_1', encoding: 'base64', data: 'bHM=' }));
  socket.send(JSON.stringify({ type: 'session.input', sessionId: 'adb_1', encoding: 'base64', data: 'DQ==' }));
  await new Promise((resolve) => setTimeout(resolve, 0));
  const input = calls.filter((call) => call.cmd === 'session_input');
  assert.equal(input.length, 2);
  assert.equal(input[0].args.sessionId, 'adb_1');
  assert.equal(input[0].args.data, 'bHM=');
  assert.equal(input[1].args.data, 'DQ==');
});

test('a dropped folder is rebuilt in one staging root, entry by entry', async () => {
  const { window, calls } = loadBridge((cmd, args) => (cmd === 'desktop_stage_file' ? `/stage/${calls.length}` : null));
  const file = (name, text) => ({
    isDirectory: false, name, file: (resolve) => resolve({ arrayBuffer: async () => new TextEncoder().encode(text).buffer }),
  });
  const dir = (name, children) => ({
    isDirectory: true, name,
    createReader() {
      let served = false;
      return { readEntries(resolve) { const batch = served ? [] : children; served = true; resolve(batch); } };
    },
  });
  const staged = await window.probexDesktop.stageDroppedEntries([
    dir('logs', [file('a.txt', 'A'), dir('empty', [])]),
  ]);
  const stageCalls = calls.filter((call) => call.cmd === 'desktop_stage_file');
  const headers = stageCalls.map((call) => call.options.headers);
  assert.deepEqual(headers.map((h) => [decodeURIComponent(h['x-probex-relative-path']), h['x-probex-stage-kind']]), [
    ['logs', 'dir'], ['logs/a.txt', 'file'], ['logs/empty', 'dir'],
  ]);
  assert.equal(new Set(headers.map((h) => h['x-probex-stage-root'])).size, 1, 'one root per drop');
  assert.deepEqual([...staged], ['/stage/1'], 'only the top-level folder is returned for upload');
});
