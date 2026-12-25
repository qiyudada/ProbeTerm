const assert = require('assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const { bootRenderer, appRoot } = require('./helpers/boot-renderer.js');

/**
 * The iPerf3 run is a state machine (idle → starting → running → stopping →
 * idle). These tests drive the real renderer through a fake SSE stream and
 * check the surfaces a user reads: the Run/Stop buttons, the run status line
 * and the result card. The failure mode they guard is a page left half in one
 * state and half in another after Stop or a peer with no server.
 */

function fakeElement(value = '') {
  const classes = new Set();
  return {
    textContent: '', innerHTML: '', value, disabled: false, checked: false, title: '',
    style: {}, scrollTop: 0, scrollHeight: 0, type: 'text', tagName: 'INPUT', options: [],
    classList: {
      add: (...names) => names.forEach((name) => classes.add(name)),
      remove: (...names) => names.forEach((name) => classes.delete(name)),
      toggle(name, force) {
        const on = force === undefined ? !classes.has(name) : Boolean(force);
        if (on) classes.add(name); else classes.delete(name);
        return on;
      },
      contains: (name) => classes.has(name),
    },
    setAttribute() {}, addEventListener() {}, focus() {},
    querySelector: () => null,
    querySelectorAll: () => [],
  };
}

/** A response body whose SSE frames the test pushes one at a time. */
function controllableStream() {
  const queue = [];
  const waiters = [];
  const encoder = new TextEncoder();
  const deliver = (item) => {
    const waiter = waiters.shift();
    if (waiter) waiter(item); else queue.push(item);
  };
  return {
    body: {
      getReader: () => ({
        read: () => (queue.length ? Promise.resolve(queue.shift()) : new Promise((resolve) => waiters.push(resolve))),
      }),
    },
    emit(event, data) { deliver({ value: encoder.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`), done: false }); },
    end() { deliver({ value: undefined, done: true }); },
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

test('Live output and Result share one stack beside a scrollable Monitor', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const css = fs.readFileSync(path.join(appRoot, 'styles-iperf.css'), 'utf8');
  const live = html.indexOf('id="iperf-live-output-card"');
  const chart = html.indexOf('id="iperf-chart-block"');
  const consoleOutput = html.indexOf('id="iperf-console"');
  const result = html.indexOf('class="iperf-card iperf-result-card"');
  const mainStack = html.indexOf('id="iperf-main-stack"');
  const monitor = html.indexOf('id="iperf-monitor-card"');
  const monitorTable = html.indexOf('id="iperf-monitor-table-wrap"');
  const report = html.indexOf('<summary>Report preview (Markdown)</summary>');
  assert.ok(mainStack >= 0 && live >= 0 && chart >= 0 && consoleOutput >= 0
    && result >= 0 && monitor >= 0 && monitorTable >= 0 && report >= 0,
    'the iPerf output elements must exist');
  assert.ok(mainStack < live && live < chart && chart < consoleOutput,
    'the live console output must sit below the throughput chart');
  assert.ok(consoleOutput < result && result < report,
    'Result must follow Live output and keep its report preview');
  const mainStackMarkup = html.slice(mainStack, monitor);
  assert.match(mainStackMarkup, /id="iperf-live-output-card"/);
  assert.match(mainStackMarkup, /id="iperf-result-card"/);
  assert.doesNotMatch(mainStackMarkup, /id="iperf-monitor-card"/,
    'Monitor must stay outside the Live output / Result stack');
  assert.equal((mainStackMarkup.match(/<div\b/g) || []).length,
    (mainStackMarkup.match(/<\/div>/g) || []).length,
    'the main stack must close before Monitor begins');
  assert.match(html,
    /<div id="iperf-monitor-table-wrap"[^>]*>\s*<table id="iperf-monitor-table"/);
  assert.match(css, /grid-template-areas:\s*"main monitor"\s*"import import"/,
    'wide runs must keep Monitor beside the Live output / Result stack');
  assert.match(css, /\.iperf-chart-table-wrap,\s*\.iperf-monitor-table-wrap\s*\{[^}]*overflow:\s*auto/s,
    'the process table needs its own horizontal scroll area');
  assert.match(css, /\.iperf-setup-column\s*\{[^}]*grid-template-columns:\s*repeat\(2/s,
    'setup cards must form a compact board instead of one tall stack');
  assert.match(css, /@container \(min-width:\s*700px\)/,
    'the output split must follow the workspace width rather than the browser width');
  assert.match(css, /@media \(max-height:\s*820px\)/,
    'short desktop windows need compact chart and log heights');
});

test('a successful iperf3 probe collapses to a compact ready line', () => {
  const { probe, el } = bootIperf();
  try {
    probe.call('renderIperfEnvironment', {
      available: true,
      source: 'managed',
      executable: 'C:\\tools\\iperf3.exe',
      versionInfo: { text: 'iperf 3.22.1 (cJSON 1.7.15)', recommended: true },
      helpers: { ssh: true, sshpass: false, adb: true },
      localAddresses: [],
    });
    assert.equal(el('iperf-env').classList.contains('is-collapsed'), true);
    assert.equal(el('iperf-env-summary').textContent, 'iperf 3.22.1 · Ready · managed');
    assert.equal(el('iperf-env-toggle').classList.contains('hidden'), false);

    probe.call('setIperfEnvExpanded', true, true, true);
    assert.equal(el('iperf-env').classList.contains('is-collapsed'), false);
    assert.equal(el('iperf-env-toggle').textContent, 'Hide details');

    // A warning needs the full explanation; only a clean successful probe folds.
    probe.call('renderIperfEnvironment', {
      available: true,
      source: 'local',
      executable: 'iperf3',
      versionInfo: { text: 'iperf 3.1.3', recommended: false },
      helpers: {},
      localAddresses: [],
    });
    assert.equal(el('iperf-env').classList.contains('is-collapsed'), false);
    assert.equal(el('iperf-env-toggle').classList.contains('hidden'), true);
  } finally { probe.cleanup(); }
});

function bootIperf() {
  const ids = [
    'iperf-run-btn', 'iperf-stop-btn', 'iperf-run-status', 'iperf-result-meta', 'iperf-summary',
    'iperf-result-card', 'iperf-live-summary', 'iperf-chart-title',
    'iperf-env', 'iperf-env-summary', 'iperf-env-detail', 'iperf-env-helpers', 'iperf-env-toggle',
    'iperf-status', 'iperf-head-status', 'iperf-console', 'iperf-console-meta', 'iperf-progress', 'iperf-progress-label',
    'iperf-chart-block', 'iperf-chart', 'iperf-interval-table', 'iperf-stage',
    'iperf-setup-column', 'iperf-output-column', 'iperf-setup-toggle',
    'iperf-runbar-state', 'iperf-runbar-path', 'iperf-runbar-throughput', 'iperf-runbar-cpu',
    'iperf-runbar-watch', 'iperf-runbar-stop', 'iperf-runbar-progress',
    'iperf-runbar-progress-bar', 'iperf-monitor-card', 'iperf-monitor-table',
  ];
  const elements = Object.fromEntries(ids.map((id) => [id, () => fakeElement()]));
  elements['iperf-host'] = () => fakeElement('10.0.0.2');
  elements['iperf-port'] = () => fakeElement('5201');
  elements['iperf-role'] = () => fakeElement('client');
  elements['iperf-duration'] = () => fakeElement('10');
  const streams = [];
  const posts = [];
  const probe = bootRenderer({
    elements,
    fetch: async (url, options = {}) => {
      if (String(url).endsWith('/api/iperf/stream')) {
        const stream = controllableStream();
        streams.push(stream);
        return { ok: true, status: 200, body: stream.body };
      }
      if (String(url).endsWith('/api/iperf/stop')) {
        posts.push(JSON.parse(options.body));
        return { ok: true, json: async () => ({ ok: true, stopped: true }) };
      }
      if (String(url).endsWith('/api/iperf/status')) {
        return { ok: true, json: async () => ({ available: true, executable: 'iperf3', localAddresses: [], helpers: {} }) };
      }
      return { ok: true, json: async () => ({}) };
    },
  });
  const el = (id) => probe.sandbox.document.getElementById(id);
  return { probe, streams, posts, el };
}

test('a peer with no server ends in one consistent Failed state with a next step', async () => {
  const { probe, streams, el } = bootIperf();
  try {
    await probe.call('runIperfTest');
    await settle();
    assert.equal(el('iperf-run-btn').disabled, true);
    const stream = streams[0];
    stream.emit('started', { runId: 'r1', commandText: 'iperf3 -c 10.0.0.2', live: true });
    stream.emit('output', { stream: 'stderr', text: 'iperf3: error - unable to connect to server: Connection refused\n' });
    stream.emit('error', { message: 'iperf3: error - unable to connect to server: Connection refused', exitCode: 1, cancelled: false });
    stream.emit('done', { exitCode: 1, cancelled: false });
    stream.end();
    await settle();
    assert.equal(el('iperf-run-btn').disabled, false);
    assert.equal(el('iperf-stop-btn').classList.contains('hidden'), true);
    assert.match(el('iperf-run-status').textContent, /^Failed/);
    assert.equal(el('iperf-run-status').classList.contains('is-error'), true);
    assert.equal(el('iperf-result-meta').textContent, 'Failed');
    assert.match(el('iperf-summary').innerHTML, /No iperf3 server is listening on 10\.0\.0\.2:5201/);
    // The environment badge says whether iperf3 works, not how the run ended.
    assert.doesNotMatch(el('iperf-head-status').textContent, /refused/i);
  } finally { probe.cleanup(); }
});

test('Stop asks the backend by run id and ends as Stopped, not Failed', async () => {
  const { probe, streams, posts, el } = bootIperf();
  try {
    await probe.call('runIperfTest');
    await settle();
    const stream = streams[0];
    stream.emit('started', { runId: 'r7', commandText: 'iperf3 -c 10.0.0.2', live: true });
    stream.emit('peer', { remoteHost: '10.0.0.2', protocol: 'TCP' });
    await settle();
    assert.equal(el('iperf-run-status').textContent, 'Peer connected · running');
    probe.call('stopIperfTest');
    await settle();
    assert.deepEqual(posts, [{ runId: 'r7' }]);
    assert.equal(el('iperf-stop-btn').disabled, true);
    assert.equal(el('iperf-run-status').textContent, 'Stopping…');
    probe.call('stopIperfTest');
    await settle();
    assert.equal(posts.length, 1, 'a second click while stopping sends nothing');
    stream.emit('error', { message: 'iperf3 exited with code 130 before reporting results.', exitCode: 130, cancelled: true });
    stream.emit('done', { exitCode: 130, cancelled: true });
    stream.end();
    await settle();
    assert.equal(el('iperf-run-status').textContent, 'Stopped');
    assert.equal(el('iperf-run-status').classList.contains('is-error'), false);
    assert.equal(el('iperf-run-btn').disabled, false);
    assert.equal(el('iperf-stop-btn').classList.contains('hidden'), true);
    assert.equal(el('iperf-result-meta').textContent, 'Stopped');
  } finally { probe.cleanup(); }
});

test('events from a finished run cannot repaint the next one', async () => {
  const { probe, streams, el } = bootIperf();
  try {
    await probe.call('runIperfTest');
    await settle();
    streams[0].emit('error', { message: 'boom', exitCode: 1 });
    streams[0].end();
    await settle();
    await probe.call('runIperfTest');
    await settle();
    streams[1].emit('started', { runId: 'r2', live: true });
    streams[1].emit('peer', { remoteHost: '10.0.0.2', protocol: 'TCP' });
    await settle();
    // A straggler from the first run's stream.
    streams[0].emit('result', { analysis: {}, exitCode: 0 });
    await settle();
    assert.equal(el('iperf-run-status').textContent, 'Peer connected · running');
    assert.equal(el('iperf-run-btn').disabled, true);
    streams[1].end();
    await settle();
  } finally { probe.cleanup(); }
});

test('intervals paint the KPIs and a growing live chart while the test runs', async () => {
  const { probe, streams, el } = bootIperf();
  // The harness stubs timers; the live repaint is deferred, so use real ones.
  probe.sandbox.setTimeout = setTimeout;
  probe.sandbox.clearTimeout = clearTimeout;
  try {
    await probe.call('runIperfTest');
    await settle();
    const stream = streams[0];
    stream.emit('started', { runId: 'r3', live: true, mode: 'text-pty' });
    const point = (start, bits) => ({ start, end: start + 1, clientToServer: bits, serverToClient: 0, retransmits: 1 });
    stream.emit('interval', { index: 1, series: point(0, 90e6) });
    stream.emit('interval', { index: 2, series: point(1, 110e6) });
    await new Promise((resolve) => setTimeout(resolve, 350));
    assert.equal(el('iperf-run-status').textContent, 'Running · live');
    const summary = el('iperf-live-summary').innerHTML;
    assert.match(summary, /Now/);
    assert.match(summary, /Average/);
    assert.match(summary, /Peak/);
    assert.match(summary, /2 intervals/);
    assert.equal(el('iperf-summary').textContent, '');
    assert.equal(el('iperf-result-card').classList.contains('is-live'), true);
    assert.equal(el('iperf-chart-block').classList.contains('hidden'), false);
    const chart = el('iperf-chart').innerHTML;
    assert.match(chart, /LIVE/);
    assert.match(chart, /avg 100/);
    // The axis is the planned 10 s, not the 2 s seen so far.
    assert.match(chart, />10s</);
    assert.equal(el('iperf-interval-table').innerHTML, '', 'the hidden table is not rebuilt live');
    stream.end();
    await settle();
  } finally { probe.cleanup(); }
});

test('the duration clock starts only after iperf3 confirms the peer connection', async () => {
  const { probe, streams, el } = bootIperf();
  probe.sandbox.setInterval = () => 101;
  probe.sandbox.clearInterval = () => {};
  try {
    await probe.call('runIperfTest');
    await settle();
    const stream = streams[0];
    stream.emit('started', { runId: 'r-connect', live: true, mode: 'json-stream' });
    await settle();

    // The process exists, but no traffic has crossed the control connection.
    assert.equal(probe.read('state.iperf.progressTimer'), null);
    assert.equal(el('iperf-progress-label').textContent, 'Connecting…');
    assert.match(el('iperf-run-status').textContent, /^Connecting to 10\.0\.0\.2:5201/);

    stream.emit('peer', { remoteHost: '10.0.0.2', protocol: 'TCP' });
    await settle();
    assert.equal(probe.read('state.iperf.progressTimer'), 101);
    assert.equal(el('iperf-run-status').textContent, 'Peer connected · running');
    assert.equal(el('iperf-console-meta').textContent, 'Connected to 10.0.0.2 · TCP');

    stream.end();
    await settle();
  } finally { probe.cleanup(); }
});

test('chart zoom and pan stay inside the measured time range', () => {
  const { probe } = bootIperf();
  try {
    const plain = (value) => JSON.parse(JSON.stringify(value));
    const zoomed = plain(probe.call('zoomIperfChartView', { start: 0, end: 60 }, 30, 0.5, 60));
    assert.deepEqual(zoomed, { start: 15, end: 45, followEnd: false, fullEnd: 60 });

    const right = plain(probe.call('panIperfChartView', zoomed, 20, 60));
    assert.deepEqual(right, { start: 30, end: 60, followEnd: true, fullEnd: 60 });

    const left = plain(probe.call('panIperfChartView', right, -100, 60));
    assert.deepEqual(left, { start: 0, end: 30, followEnd: false, fullEnd: 60 });

    const reset = plain(probe.call('zoomIperfChartView', left, 15, 100, 60));
    assert.deepEqual(reset, { start: 0, end: 60, followEnd: true, fullEnd: 60 });

    const following = plain(probe.call('normalizeIperfChartView',
      { start: 30, end: 60, followEnd: true }, 120));
    assert.deepEqual(following, { start: 90, end: 120, followEnd: true, fullEnd: 120 });
  } finally { probe.cleanup(); }
});

test('a running test collapses setup and keeps throughput and monitor vitals on screen', async () => {
  const { probe, streams, el } = bootIperf();
  probe.sandbox.setTimeout = setTimeout;
  probe.sandbox.clearTimeout = clearTimeout;
  try {
    await probe.call('runIperfTest');
    await settle();
    assert.equal(el('iperf-stage').classList.contains('is-setup-collapsed'), true);
    assert.equal(el('iperf-setup-column').classList.contains('hidden'), true);
    assert.equal(el('iperf-runbar-stop').classList.contains('hidden'), false);
    assert.equal(el('iperf-runbar-progress').classList.contains('hidden'), false);

    const stream = streams[0];
    stream.emit('started', { runId: 'r-vitals', live: true });
    stream.emit('peer', { remoteHost: '10.0.0.2', protocol: 'TCP' });
    stream.emit('interval', {
      index: 1,
      series: { start: 0, end: 1, clientToServer: 200e6, serverToClient: 0, retransmits: 0 },
    });
    const longProcess = 'vendor.wifi.service_extra_long_process_name_with_suffix_1234567890';
    probe.call('appendIperfMonitorSample', {
      ok: true,
      source: 'adb',
      cpuUsed: 42.5,
      watched: [{ name: 'iperf3', found: true, cpu: 12.3, pids: [123], mem: '1.2%' }],
      top: [{ name: longProcess, pid: 9876, cpu: 72.5, mem: '12.4%' }],
    });
    await new Promise((resolve) => setTimeout(resolve, 320));

    assert.equal(el('iperf-runbar-throughput').textContent, '200 Mbps');
    assert.equal(el('iperf-runbar-cpu').textContent, '42.5 %');
    assert.match(el('iperf-runbar-watch').textContent, /iperf3 12\.3 %/);
    assert.equal(el('iperf-output-column').classList.contains('has-live-monitor'), true);
    assert.ok(el('iperf-monitor-table').innerHTML.includes(longProcess),
      'process rows keep their full name now that the table scrolls horizontally');
    assert.match(el('iperf-runbar-path').textContent, /10\.0\.0\.2:5201/);

    stream.end();
    await settle();
    assert.equal(el('iperf-runbar-stop').classList.contains('hidden'), true);
  } finally { probe.cleanup(); }
});

test('the managed iperf3 is downloaded only on request, with progress, then used', async () => {
  const ids = ['iperf-get', 'iperf-get-note', 'iperf-get-progress', 'iperf-get-bar', 'iperf-get-btn',
    'iperf-get-zip', 'iperf-env', 'iperf-env-detail', 'iperf-status', 'iperf-head-status'];
  const elements = Object.fromEntries(ids.map((id) => [id, () => fakeElement()]));
  const managed = (extra) => ({ supported: true, version: '3.22.1', total: 1000, received: 0, phase: 'idle', message: '', ...extra });
  let installed = false;
  const calls = [];
  const installReplies = [
    managed({ phase: 'downloading', received: 500 }),
    managed({ phase: 'done', received: 1000, message: 'iperf3 3.22.1 installed.' }),
  ];
  const probe = bootRenderer({
    elements,
    fetch: async (url, options = {}) => {
      const path = String(url).replace(/^.*\/api\//, '/api/');
      if (/^\/api\/iperf\/(status|install)$/.test(path)) calls.push(`${options.method || 'GET'} ${path}`);
      const reply = (body) => ({ ok: true, json: async () => body });
      if (path === '/api/iperf/status') {
        return reply(installed
          ? { available: true, source: 'managed', executable: 'C:\\data\\tools\\iperf3\\iperf3.exe', versionInfo: { text: 'iperf 3.22.1', major: 3, minor: 22, recommended: true }, managed: managed({ phase: 'done' }), localAddresses: [], helpers: {} }
          : { available: true, source: 'path', executable: 'C:\\tools\\iperf3.exe', versionInfo: { text: 'iperf 3.1.3', major: 3, minor: 1, recommended: false }, managed: managed(), localAddresses: [], helpers: {} });
      }
      if (path === '/api/iperf/install') {
        const next = installReplies.shift();
        if (next.phase === 'done') installed = true;
        return reply(next);
      }
      return reply({});
    },
  });
  probe.sandbox.setTimeout = setTimeout;
  const el = (id) => probe.sandbox.document.getElementById(id);
  try {
    await settle();
    calls.length = 0;
    await probe.call('refreshIperfStatus');
    assert.deepEqual(calls, ['GET /api/iperf/status'], 'nothing is downloaded until the user asks');
    assert.equal(el('iperf-get').classList.contains('hidden'), false);
    assert.match(el('iperf-get-note').textContent, /too old to report results live/);

    const done = probe.call('startIperfInstall', '');
    await settle();
    assert.equal(el('iperf-get-btn').disabled, true);
    assert.equal(el('iperf-get-bar').style.width, '50%');
    assert.equal(el('iperf-get-note').textContent, 'Downloading… 50%');
    await done;
    assert.deepEqual(calls, ['GET /api/iperf/status', 'POST /api/iperf/install', 'GET /api/iperf/install', 'GET /api/iperf/status']);
    assert.equal(el('iperf-get').classList.contains('hidden'), true);
    assert.match(el('iperf-env-detail').textContent, /iperf 3\.22\.1 · managed by ProbeTerm/);
  } finally { probe.cleanup(); }
});

test('a failed managed download says why and offers Retry', async () => {
  const ids = ['iperf-get', 'iperf-get-note', 'iperf-get-progress', 'iperf-get-bar', 'iperf-get-btn', 'iperf-get-zip'];
  const elements = Object.fromEntries(ids.map((id) => [id, () => fakeElement()]));
  const probe = bootRenderer({
    elements,
    fetch: async () => ({ ok: true, json: async () => ({ supported: true, phase: 'error', message: 'Download failed (curl: (6) Could not resolve host).' }) }),
  });
  const el = (id) => probe.sandbox.document.getElementById(id);
  try {
    await probe.call('startIperfInstall', '');
    assert.equal(el('iperf-get').classList.contains('hidden'), false);
    assert.equal(el('iperf-get').classList.contains('is-error'), true);
    assert.match(el('iperf-get-note').textContent, /Could not resolve host/);
    assert.equal(el('iperf-get-btn').textContent, 'Retry');
    assert.equal(el('iperf-get-btn').disabled, false);
  } finally { probe.cleanup(); }
});

test('an unresponsive downloaded iperf3 is named and the working fallback is used', async () => {
  const ids = ['iperf-get', 'iperf-get-note', 'iperf-get-progress', 'iperf-get-bar', 'iperf-get-btn', 'iperf-get-zip'];
  const elements = Object.fromEntries(ids.map((id) => [id, () => fakeElement()]));
  const probe = bootRenderer({ elements, fetch: async () => ({ ok: true, json: async () => ({}) }) });
  const el = (id) => probe.sandbox.document.getElementById(id);
  try {
    probe.call('renderIperfManaged', {
      available: true, source: 'path', executable: 'C:\\tools\\iperf3.exe',
      versionInfo: { major: 3, minor: 1 },
      managed: { supported: true, phase: 'idle' },
      skipped: [{ source: 'managed', executable: 'C:\\data\\iperf3.exe', message: 'C:\\data\\iperf3.exe did not answer --version within 10 s.' }],
    });
    assert.equal(el('iperf-get').classList.contains('hidden'), false);
    assert.equal(el('iperf-get').classList.contains('is-error'), true);
    assert.match(el('iperf-get-note').textContent, /did not respond\. Using C:\\tools\\iperf3\.exe for now\. .*within 10 s/);
    assert.equal(el('iperf-get-btn').textContent, 'Reinstall');
  } finally { probe.cleanup(); }
});
