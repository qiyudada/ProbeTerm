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

test('Test uses a compact dashboard with chart and monitor side by side', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const css = fs.readFileSync(path.join(appRoot, 'styles-iperf.css'), 'utf8');
  const tabs = html.indexOf('class="iperf-page-tabs"');
  const testPage = html.indexOf('id="iperf-page-test"');
  const analysisPage = html.indexOf('id="iperf-page-analysis"');
  const historyPage = html.indexOf('id="iperf-page-history"');
  const runbar = html.indexOf('id="iperf-runbar"');
  const mainStack = html.indexOf('id="iperf-main-stack"');
  const metric = html.indexOf('id="iperf-live-summary"');
  const live = html.indexOf('id="iperf-live-output-card"');
  const chart = html.indexOf('id="iperf-chart-block"');
  const monitor = html.indexOf('id="iperf-monitor-card"');
  const monitorTable = html.indexOf('id="iperf-monitor-table-wrap"');
  const result = html.indexOf('id="iperf-result-card"');
  const consolePanel = html.indexOf('id="iperf-console-panel"');
  const consoleOutput = html.indexOf('id="iperf-console"');
  const report = html.indexOf('Report preview (Markdown)');
  assert.ok(tabs >= 0 && testPage > tabs && analysisPage > testPage && historyPage > analysisPage,
    'all three iPerf3 pages and their tabs must exist');
  assert.ok(runbar > testPage && runbar < mainStack, 'the unified status bar leads the Test page');
  assert.ok(mainStack < metric && metric < live && live < chart && chart < monitor
    && monitor < monitorTable && monitorTable < result && result < report && report < consolePanel
    && consolePanel < consoleOutput,
    'metrics, chart, monitor, result and console must follow the dashboard hierarchy');
  assert.match(html, /<details id="iperf-advanced-settings" class="iperf-advanced">/,
    'Advanced Settings is folded by default');
  assert.match(html, /<details id="iperf-console-panel" class="iperf-panel iperf-console-panel">/,
    'Console Output is folded by default');
  assert.match(html, /<section id="iperf-monitor-card" class="iperf-panel iperf-monitor-panel"/,
    'System Monitor is an always-visible dashboard column');
  assert.match(html, /<section id="iperf-monitor-process-details"[^>]*>[\s\S]*?id="iperf-monitor-process-toggle"[^>]*aria-expanded="true"[\s\S]*?<span>Process Details<\/span>/,
    'Process Details starts expanded with an explicit toggle');
  assert.match(html, /id="iperf-monitor-watched"[\s\S]*iperf3[\s\S]*wpa_supplicant[\s\S]*hostapd/,
    'the monitor names the key watched processes');
  assert.match(html, /id="iperf-page-analysis"[\s\S]*id="iperf-json-input"/,
    'JSON import lives on the Analysis page');
  assert.match(html, /id="iperf-page-history"[\s\S]*id="iperf-history-list"/,
    'History owns the saved-record list');
  assert.match(html, /<div id="iperf-monitor-table-wrap"[^>]*>\s*<table id="iperf-monitor-table"/);
  assert.match(css, /\.iperf-test-layout\s*\{[^}]*display:\s*flex;[^}]*flex-direction:\s*column/s,
    'the Test page stacks its collapsible setup above the measurement deck');
  assert.match(css, /\.iperf-main-stack\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1\.65fr\)\s+minmax\(290px,\s*1fr\)[^}]*"metrics metrics"[\s\S]*?"chart monitor"[\s\S]*?"result result"[\s\S]*?"console console"/s,
    'chart and monitor share the main dashboard row');
  assert.match(css, /\.iperf-setup-column\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)\s+minmax\(0,\s*1fr\)[^}]*"connection parameters"/s,
    'Connection and Test Parameters form two compact configuration columns');
  assert.match(css, /\.iperf-metric-strip\s*\{[^}]*grid-template-columns:\s*minmax\(132px,\s*1\.1fr\)\s+repeat\(4/s,
    'the throughput strip keeps all five metrics in one horizontal row');
  assert.match(css, /\.iperf-hero-value\s+strong\s*\{[^}]*font-size:\s*clamp\(17px/s,
    'throughput is compact rather than dominating the dashboard');
  assert.match(css, /\.iperf-chart-panel\s*\{[^}]*grid-area:\s*chart/s,
    'the chart owns the wide dashboard column');
  assert.match(css, /\.iperf-monitor-panel\s*\{[^}]*grid-area:\s*monitor/s,
    'the monitor owns the narrow dashboard column');
  assert.match(css, /\.iperf-console\s*\{[^}]*height:\s*clamp\(96px,\s*14vh,\s*168px\);[^}]*max-height:\s*180px/s,
    'the expanded console is capped and scrolls internally');
  assert.match(css, /\.iperf-console-panel:not\(\[open\]\) \.iperf-console-head-actions\s*\{[^}]*display:\s*none/s,
    'console actions do not consume the collapsed console row');
  assert.match(css, /\.iperf-console-head-actions\s*\{[^}]*display:\s*inline-flex/s,
    'Follow, Copy and Clear sit inline in the expanded console header');
  assert.match(html, /id="iperf-console-clear"[^>]*aria-label="Clear output"[\s\S]*?<use href="#i-trash"\/>/,
    'Clear stays available as a compact icon action');
  assert.match(css, /\.iperf-result-body\s*\{[^}]*display:\s*grid;[^}]*grid-template-columns:\s*minmax\(150px,\s*0\.55fr\)\s+minmax\(0,\s*1\.45fr\)/s,
    'Final Result keeps its flow summary and findings side by side to preserve dashboard height');
  assert.match(css, /\.iperf-monitor-body\s*\{[^}]*min-height:\s*0;[^}]*display:\s*flex;[^}]*overflow:\s*hidden/s,
    'the monitor body never scrolls or grows the dashboard row');
  assert.match(css, /\.iperf-monitor-process-details\s*\{[^}]*flex:\s*1 1 auto;[^}]*min-height:\s*0;[^}]*overflow:\s*hidden/s,
    'Process Details consumes only the remaining monitor height');
  assert.match(css, /\.iperf-monitor-process-details \.iperf-monitor-table-wrap\s*\{[^}]*flex:\s*1 1 auto;[^}]*min-height:\s*0;[^}]*overflow:\s*auto/s,
    'the process table owns its own scrollbar');
  assert.match(css, /\.iperf-chart-table-wrap,\s*\.iperf-monitor-table-wrap\s*\{[^}]*overflow:\s*auto/s,
    'data tables keep their own horizontal scroll area');
  assert.match(css, /\.iperf-stage \.iperf-history-search input\s*\{[^}]*padding-left:\s*32px;[^}]*-webkit-appearance:\s*none;[^}]*appearance:\s*none;/s,
    'the search box clears its icon even under WebKit search-field appearance');
  assert.match(css, /@container \(max-width:\s*860px\)/,
    'the dashboard stacks from its own width rather than the browser width');
  assert.match(css, /@media \(max-height:\s*820px\)/,
    'short desktop windows need compact chart and monitor heights');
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

test('Test, Analysis and History switch in place beneath the shared header', () => {
  const { probe, el } = bootIperf();
  try {
    assert.equal(probe.read('state.iperf.activePage'), 'test');
    probe.call('setIperfPage', 'analysis');
    assert.equal(probe.read('state.iperf.activePage'), 'analysis');
    assert.equal(el('iperf-page-analysis').classList.contains('hidden'), false);
    assert.equal(el('iperf-page-test').classList.contains('hidden'), true);
    assert.equal(el('iperf-page-tab-analysis').classList.contains('is-active'), true);

    probe.call('setIperfPage', 'history');
    assert.equal(probe.read('state.iperf.activePage'), 'history');
    assert.equal(el('iperf-page-history').classList.contains('hidden'), false);
    assert.equal(el('iperf-page-analysis').classList.contains('hidden'), true);

    probe.call('setIperfPage', 'test');
    assert.equal(el('iperf-page-test').classList.contains('hidden'), false);
    assert.equal(el('iperf-runbar').classList.contains('hidden'), false,
      'the shared run status bar remains mounted on the Test page');
  } finally { probe.cleanup(); }
});

test('DSCP and extra arguments flow into the request and command preview', () => {
  const { probe } = bootIperf({
    values: {
      'iperf-dscp': 'EF',
      'iperf-extra-args': '--no-delay --title "quoted value" --get-server-output',
    },
  });
  try {
    const body = JSON.parse(JSON.stringify(probe.call('iperfRequestBody')));
    assert.equal(body.dscp, 'EF');
    assert.equal(body.extraArgs, '--no-delay --title "quoted value" --get-server-output');
    const command = probe.call('iperfPreviewCommand', probe.call('iperfRequestBody'));
    assert.match(command, /--dscp EF/);
    assert.match(command, /--no-delay/);
    assert.match(command, /--title 'quoted value'/);
    assert.match(command, /--get-server-output/);
    assert.deepEqual(
      JSON.parse(JSON.stringify(probe.call('iperfExtraArgTokens', '--title "two words" --flag'))),
      ['--title', 'two words', '--flag'],
    );
  } finally { probe.cleanup(); }
});

function sampleIperfAnalysis() {
  return {
    protocol: 'TCP',
    role: 'client',
    durationSeconds: 10,
    remoteHost: '10.0.0.2',
    port: 5201,
    reverse: false,
    bidirectional: false,
    parallel: 1,
    primary: {
      name: 'sum_received',
      bitsPerSecond: 200e6,
      bytes: 250e6,
      seconds: 10,
      retransmits: 3,
    },
    directions: {
      clientToServer: {
        bitsPerSecond: 200e6,
        bytes: 250e6,
        retransmits: 3,
        senderMeasured: true,
      },
    },
    series: [
      { start: 0, end: 1, clientToServer: 190e6, serverToClient: 0, retransmits: 1 },
      { start: 1, end: 2, clientToServer: 210e6, serverToClient: 0, retransmits: 2 },
    ],
    intervalStats: { count: 2, max: 210e6, avg: 200e6, min: 190e6 },
    findings: [{ level: 'ok', text: 'No loss, retransmit or stability anomaly found in the iperf3 summary.' }],
  };
}

function memoryHistoryStorage() {
  const values = new Map();
  return {
    getItem(key) { return values.has(key) ? values.get(key) : null; },
    setItem(key, value) { values.set(key, String(value)); },
    removeItem(key) { values.delete(key); },
  };
}

test('iperf form settings restore from local storage, including the local address', async () => {
  const localStorage = memoryHistoryStorage();
  localStorage.setItem('probex.iperf.form', JSON.stringify({
    iperfRole: 'server',
    iperfBind: '192.168.1.25',
    iperfHost: '10.0.0.8',
    iperfPort: '5301',
    iperfRemoteLabel: 'peer-a',
    iperfLink: 'PC → peer',
    iperfDirection: 'reverse',
    iperfProtocol: 'udp',
    iperfDuration: '30',
    iperfInterval: '0.5',
    iperfParallel: '4',
    iperfBitrate: '50M',
    iperfDscp: 'EF',
    iperfOmit: '2',
    iperfTitle: 'saved-run',
    iperfExtraArgs: '--no-delay',
    iperfMonitorSource: 'local',
    iperfMonitorInterval: '5',
    iperfMonitorProcesses: 'iperf3, hostapd',
    iperfMonitorCommand: '',
    monitorSerial: 'adb-serial',
  }));
  const { probe, el } = bootIperf({
    localStorage,
    fetch: async (url) => {
      if (String(url).endsWith('/api/iperf/status')) {
        return { ok: true, json: async () => ({
          available: true,
          executable: 'iperf3',
          localAddresses: [{ name: 'eth0', address: '192.168.1.25' }],
          helpers: {},
        }) };
      }
      return { ok: true, json: async () => ({}) };
    },
  });
  try {
    await settle();
    assert.equal(el('iperf-role').value, 'server');
    assert.equal(el('iperf-bind').value, '192.168.1.25');
    assert.equal(el('iperf-host').value, '10.0.0.8');
    assert.equal(el('iperf-duration').value, '30');
    assert.equal(el('iperf-protocol').value, 'udp');
    assert.equal(el('iperf-monitor-processes').value, 'iperf3, hostapd');
    assert.equal(probe.read('state.iperf.monitorSerial'), 'adb-serial');

    probe.call('saveIperfForm');
    const stored = JSON.parse(localStorage.getItem('probex.iperf.form'));
    assert.equal(stored.iperfBind, '192.168.1.25');
    assert.equal(stored.iperfDuration, '30');
  } finally { probe.cleanup(); }
});

test('saved history renders during boot without temporal-dead-zone failures', () => {
  const localStorage = memoryHistoryStorage();
  localStorage.setItem('probex.iperf.history', JSON.stringify([{
    id: 'seed-1',
    createdAt: '2026-12-29T15:00:00.000Z',
    source: 'test',
    title: 'Seeded run',
    protocol: 'TCP',
    direction: 'client → server',
    host: '10.0.0.2',
    port: 5201,
    role: 'client',
    throughput: 500e6,
    peak: 520e6,
    retransmits: 3,
    durationSeconds: 10,
    report: '# Seeded run',
    path: { link: 'PC → module' },
    analysis: sampleIperfAnalysis(),
  }]));
  const { probe, el } = bootIperf({ localStorage });
  try {
    assert.deepEqual(probe.failures, []);
    assert.equal(el('iperf-history-count').textContent, '1');
    assert.equal(el('iperf-history-detail').classList.contains('hidden'), false);
    assert.match(el('iperf-history-list').innerHTML, /Seeded run/);
    assert.match(el('iperf-history-flows').innerHTML, /200 Mbps/);
  } finally { probe.cleanup(); }
});

test('final result falls back to summary throughput when intervals are absent', () => {
  const { probe, el } = bootIperf();
  try {
    const analysis = sampleIperfAnalysis();
    analysis.primary.bitsPerSecond = 500e6;
    analysis.intervalStats = { count: 0, min: 0, max: 0, avg: 0 };
    analysis.series = [];
    probe.call('renderIperfResult', { analysis, report: '# No intervals', exitCode: 0 });
    const summary = el('iperf-live-summary').innerHTML;
    assert.match(summary, /Final Throughput/);
    assert.match(summary, /500 Mbps/);
    assert.doesNotMatch(summary, />0\.00 bps</,
      'Average and Peak must fall back to the summary throughput, not zero');
  } finally { probe.cleanup(); }
});

test('a completed run is recorded in History and can be reopened in Analysis', async () => {
  const localStorage = memoryHistoryStorage();
  const { probe, streams, el } = bootIperf({
    localStorage,
    values: { 'iperf-title': 'wifi-dl' },
  });
  probe.sandbox.setTimeout = setTimeout;
  probe.sandbox.clearTimeout = clearTimeout;
  try {
    await probe.call('runIperfTest');
    await settle();
    const stream = streams[0];
    stream.emit('started', { runId: 'r-history', commandText: 'iperf3 -c 10.0.0.2', live: true });
    stream.emit('peer', { remoteHost: '10.0.0.2', protocol: 'TCP' });
    stream.emit('result', {
      analysis: sampleIperfAnalysis(),
      report: '# wifi-dl\n\n## Result\n\n200 Mbps',
      path: { link: 'PC → module', remote: { label: 'module eth0', address: '10.0.0.2' } },
      exitCode: 0,
    });
    stream.emit('done', { exitCode: 0 });
    stream.end();
    await settle();

    const finalStrip = el('iperf-live-summary').innerHTML;
    assert.match(finalStrip, /Final Throughput/);
    assert.match(finalStrip, /Average/);
    assert.match(finalStrip, /Peak/);
    assert.match(finalStrip, /Retransmits/);
    assert.match(finalStrip, /Transfer/);
    assert.equal(el('iperf-summary').textContent, '',
      'Final Result must not repeat the metric cards already shown in the Final Throughput strip');
    assert.equal(probe.read('state.iperf.history.length'), 1);
    assert.equal(el('iperf-history-count').textContent, '1');
    assert.match(el('iperf-history-list').innerHTML, /wifi-dl/);
    assert.match(el('iperf-history-list').innerHTML, /200 Mbps/);
    assert.equal(el('iperf-history-detail').classList.contains('hidden'), false);
    assert.match(el('iperf-history-report').textContent, /# wifi-dl/);
    const stored = JSON.parse(localStorage.getItem('probex.iperf.history'));
    assert.equal(stored.length, 1);
    assert.equal(stored[0].title, 'wifi-dl');

    probe.call('openActiveIperfHistoryInAnalysis');
    assert.equal(probe.read('state.iperf.activePage'), 'analysis');
    assert.equal(el('iperf-analysis-content').classList.contains('hidden'), false);
    assert.match(el('iperf-analysis-summary').innerHTML, /200 Mbps/);
    assert.match(el('iperf-analysis-report').textContent, /# wifi-dl/);
  } finally { probe.cleanup(); }
});

test('analysis meta uses the data path port when the JSON omits it', () => {
  const { probe, el } = bootIperf();
  try {
    const analysis = sampleIperfAnalysis();
    analysis.port = 0;
    probe.call('renderIperfAnalysis', {
      analysis,
      report: '# report',
      path: { port: 5299 },
    }, { source: 'history' });
    assert.match(el('iperf-analysis-meta').textContent, /10\.0\.0\.2:5299/);
    assert.doesNotMatch(el('iperf-analysis-meta').textContent, /:5201/);
  } finally { probe.cleanup(); }
});

test('JSON import analyzes on the Analysis page and adds a history record', async () => {
  const localStorage = memoryHistoryStorage();
  const payload = {
    analysis: sampleIperfAnalysis(),
    report: '# Imported test\n\n200 Mbps',
    path: {},
  };
  const { probe, el } = bootIperf({
    localStorage,
    fetch: async (url) => {
      if (String(url).endsWith('/api/iperf/status')) {
        return { ok: true, json: async () => ({ available: true, executable: 'iperf3', localAddresses: [], helpers: {} }) };
      }
      if (String(url).endsWith('/api/iperf/report')) {
        return { ok: true, json: async () => payload };
      }
      return { ok: true, json: async () => ({}) };
    },
  });
  try {
    el('iperf-json-input').value = '{"start":{"test_start":{"protocol":"TCP"}}}';
    await probe.call('parseIperfJsonReport');
    await settle();

    assert.equal(probe.read('state.iperf.activePage'), 'analysis');
    assert.equal(el('iperf-page-analysis').classList.contains('hidden'), false);
    assert.equal(el('iperf-page-test').classList.contains('hidden'), true);
    assert.equal(el('iperf-analysis-content').classList.contains('hidden'), false);
    assert.match(el('iperf-analysis-summary').innerHTML, /200 Mbps/);
    assert.match(el('iperf-analysis-report').textContent, /# Imported test/);
    assert.equal(probe.read('state.iperf.history.length'), 1);
    const stored = JSON.parse(localStorage.getItem('probex.iperf.history'));
    assert.equal(stored[0].source, 'import');
  } finally { probe.cleanup(); }
});

function bootIperf(options = {}) {
  const ids = [
    'iperf-page-tab-test', 'iperf-page-tab-analysis', 'iperf-page-tab-history',
    'iperf-page-test', 'iperf-page-analysis', 'iperf-page-history',
    'iperf-run-btn', 'iperf-stop-btn', 'iperf-run-status', 'iperf-result-meta', 'iperf-summary',
    'iperf-result-card', 'iperf-live-summary', 'iperf-chart-title', 'iperf-main-stack', 'iperf-console-panel',
    'iperf-env', 'iperf-env-summary', 'iperf-env-detail', 'iperf-env-helpers', 'iperf-env-toggle',
    'iperf-status', 'iperf-head-status', 'iperf-console', 'iperf-console-meta', 'iperf-progress', 'iperf-progress-label',
    'iperf-chart-empty', 'iperf-chart-block', 'iperf-chart', 'iperf-interval-table', 'iperf-stage',
    'iperf-setup-column', 'iperf-output-column', 'iperf-setup-toggle',
    'iperf-runbar', 'iperf-runbar-state', 'iperf-runbar-direction', 'iperf-runbar-path', 'iperf-runbar-remaining',
    'iperf-runbar-throughput', 'iperf-runbar-cpu', 'iperf-runbar-watch', 'iperf-runbar-stop',
    'iperf-runbar-progress', 'iperf-runbar-progress-bar', 'iperf-monitor-card', 'iperf-monitor-table',
    'iperf-monitor-status', 'iperf-monitor-meta', 'iperf-monitor-process-details',
    'iperf-monitor-process-toggle', 'iperf-monitor-process-meta',
    'iperf-monitor-kpis', 'iperf-monitor-watched', 'iperf-monitor-chart', 'iperf-monitor-legend',
    'iperf-monitor-custom', 'iperf-probe-btn', 'iperf-probe-status',
    'iperf-analysis-status', 'iperf-analysis-clear', 'iperf-analysis-empty', 'iperf-analysis-content',
    'iperf-analysis-meta', 'iperf-analysis-summary', 'iperf-analysis-flows', 'iperf-analysis-chart-wrap',
    'iperf-analysis-chart', 'iperf-analysis-table', 'iperf-analysis-findings', 'iperf-analysis-report',
    'iperf-analysis-copy-report', 'iperf-analysis-download-report', 'iperf-analysis-save-report',
    'iperf-analysis-open-exports', 'iperf-json-input', 'iperf-parse-json', 'iperf-clear',
    'iperf-history-count', 'iperf-history-status', 'iperf-history-search', 'iperf-history-clear',
    'iperf-history-empty', 'iperf-history-list', 'iperf-history-detail-empty', 'iperf-history-detail',
    'iperf-history-detail-title', 'iperf-history-detail-meta', 'iperf-history-summary',
    'iperf-history-flows', 'iperf-history-report', 'iperf-history-analyze',
    'iperf-history-copy-report', 'iperf-history-download-report', 'iperf-history-save-report',
    'iperf-history-delete', 'iperf-report', 'iperf-copy-report', 'iperf-download-report',
    'iperf-save-report', 'iperf-open-exports', 'iperf-flows', 'iperf-findings',
  ];
  const elements = Object.fromEntries(ids.map((id) => [id, () => fakeElement()]));
  const defaults = {
    'iperf-host': '10.0.0.2',
    'iperf-port': '5201',
    'iperf-role': 'client',
    'iperf-bind': '',
    'iperf-direction': 'forward',
    'iperf-protocol': 'tcp',
    'iperf-duration': '10',
    'iperf-interval': '1',
    'iperf-parallel': '1',
    'iperf-bitrate': '',
    'iperf-dscp': '',
    'iperf-omit': '0',
    'iperf-title': '',
    'iperf-extra-args': '',
    'iperf-remote-label': '',
    'iperf-link': '',
    'iperf-monitor-source': 'adb',
    'iperf-monitor-interval': '2',
    'iperf-monitor-processes': 'iperf3, wpa_supplicant, hostapd',
    'iperf-monitor-command': '',
    'iperf-monitor-serial': '',
    ...(options.values || {}),
  };
  for (const [id, value] of Object.entries(defaults)) {
    elements[id] = () => fakeElement(String(value));
  }
  const streams = [];
  const posts = [];
  const defaultFetch = async (url, fetchOptions = {}) => {
    if (String(url).endsWith('/api/iperf/stream')) {
      const stream = controllableStream();
      streams.push(stream);
      return { ok: true, status: 200, body: stream.body };
    }
    if (String(url).endsWith('/api/iperf/stop')) {
      posts.push(JSON.parse(fetchOptions.body));
      return { ok: true, json: async () => ({ ok: true, stopped: true }) };
    }
    if (String(url).endsWith('/api/iperf/status')) {
      return { ok: true, json: async () => ({ available: true, executable: 'iperf3', localAddresses: [], helpers: {} }) };
    }
    return { ok: true, json: async () => ({}) };
  };
  const probe = bootRenderer({
    elements,
    localStorage: options.localStorage,
    fetch: options.fetch || defaultFetch,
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

test('a new failed run clears the previous result and report actions', async () => {
  const { probe, streams, el } = bootIperf();
  try {
    await probe.call('runIperfTest');
    await settle();
    const first = streams[0];
    first.emit('started', { runId: 'r-old', commandText: 'iperf3 -c 10.0.0.2', live: true });
    first.emit('result', {
      analysis: sampleIperfAnalysis(),
      report: '# old result',
      exitCode: 0,
    });
    first.emit('done', { exitCode: 0 });
    first.end();
    await settle();
    assert.equal(el('iperf-copy-report').disabled, false);
    assert.match(el('iperf-report').textContent, /# old result/);

    await probe.call('runIperfTest');
    await settle();
    const second = streams[1];
    second.emit('started', { runId: 'r-new', commandText: 'iperf3 -c 10.0.0.2', live: true });
    second.emit('error', { message: 'iperf3: error - unable to connect to server: Connection refused', exitCode: 1 });
    second.emit('done', { exitCode: 1 });
    second.end();
    await settle();

    assert.equal(el('iperf-copy-report').disabled, true);
    assert.equal(el('iperf-report').classList.contains('hidden'), true);
    assert.equal(el('iperf-report').textContent, '');
    assert.match(el('iperf-summary').innerHTML, /No iperf3 server is listening/);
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
    stream.emit('interval', { index: 1, series: point(0, 90e6), raw: { bytes: 1048576 } });
    stream.emit('interval', { index: 2, series: point(1, 110e6), raw: { sum: { bytes: 1048576 } } });
    await new Promise((resolve) => setTimeout(resolve, 350));
    assert.equal(el('iperf-run-status').textContent, 'Running · live');
    const summary = el('iperf-live-summary').innerHTML;
    assert.match(summary, /Now/);
    assert.match(summary, /Average/);
    assert.match(summary, /Peak/);
    assert.match(summary, /Retransmits/);
    assert.match(summary, /Transfer/);
    assert.match(summary, /2\.00 MiB/, 'the live Transfer KPI sums interval bytes');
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
    assert.match(el('iperf-monitor-watched').innerHTML, /iperf3/);
    assert.match(el('iperf-monitor-watched').innerHTML, /12\.3 %/);
    assert.match(el('iperf-monitor-process-meta').textContent, /1 watched/);
    assert.equal(el('iperf-monitor-process-details').classList.contains('is-collapsed'), false);
    probe.call('toggleIperfMonitorProcesses');
    assert.equal(el('iperf-monitor-process-details').classList.contains('is-collapsed'), true);
    probe.call('toggleIperfMonitorProcesses');
    assert.equal(el('iperf-monitor-process-details').classList.contains('is-collapsed'), false);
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
