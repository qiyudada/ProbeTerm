// Regenerates golden.json from the JS reference implementation.
//   node gen-golden.js /path/to/app/desktop/iperf-model.js
'use strict';
const fs = require('fs');
const path = require('path');
const m = require(process.argv[2] || '/tmp/probex-main/app/desktop/iperf-model.js');

const dir = __dirname;
const read = (name) => fs.readFileSync(path.join(dir, name), 'utf8');
const cases = [];
const docTable = {};
const ref = (name, doc) => { docTable[name] = doc; return { $doc: name }; };
const add = (kind, args, output) => cases.push({ kind, args, expected: JSON.stringify(output === undefined ? null : output) });
const GENERATED = /^Generated: .*$/m;
const report = (analysis, raw, metadata) => m.buildIperfReport({ analysis, raw, metadata }).replace(GENERATED, 'Generated: <GENERATED>');

// ── argv ──
const argBodies = [
  { host: '192.168.8.1', port: 5201, duration: 10, interval: 1 },
  { host: '10.0.0.2', reverse: true, bidir: true },
  { host: '10.0.0.2', reverse: true },
  { host: '10.0.0.2', jsonStream: true, forceflush: true },
  { host: ' 10.0.0.2 ', protocol: 'udp', bitrate: '50M', length: '1400', window: '2.5m', parallel: '4', omit: 2, connectTimeoutMs: 3000 },
  { host: 'h', protocol: 'sctp', zerocopy: true, noDelay: true, getServerOutput: true, bind: '192.168.1.2', title: 'my run', extraData: "it's" },
  { mode: 'server', port: 5201, interval: 1, duration: 10, parallel: 4, reverse: true },
  { mode: 'SERVER', oneOff: false, port: '5202', interval: 0.5 },
  { host: 'h', interval: '0.25', duration: '1e1', port: '0x50' },
  { host: 'h', port: '', duration: null, bitrate: '' },
  { host: 'h', interval: 0 },
  { host: '10.0.0.2', bitrate: '10M;rm' },
  { host: '10.0.0.2', duration: -1 },
  { host: '10.0.0.2', duration: 'abc' },
  { host: '10.0.0.2', title: 'bad\u0000title' },
  { host: '10.0.0.2', title: 'x'.repeat(257) },
  { host: '10.0.0.2', port: 70000 },
  { host: '10.0.0.2', port: 52.5 },
  { host: '10.0.0.2', parallel: 0 },
  { host: '10.0.0.2', connectTimeoutMs: 600001 },
  { host: '10.0.0.2', omit: 3601 },
  { host: '10.0.0.2', interval: 3601 },
  { host: '10.0.0.2', length: '1.5.5K' },
  {},
  { host: '   ' },
  { host: 0 },
  { host: 12 },
];
for (const body of argBodies) {
  let out;
  try { out = { ok: m.iperfArgs(body) }; } catch (e) { out = { error: e.message }; }
  add('args', [body], out);
}
const timeoutBodies = [{}, { duration: 30 }, { duration: 5, omit: 2 }, { duration: 1000 }, { duration: 'abc' }, { duration: 0.4 },
  { mode: 'server' }, { mode: 'server', waitTimeoutMs: 60000 }, { mode: 'server', waitTimeoutMs: 5000000 }, { mode: 'server', waitTimeoutMs: 300000 }];
for (const body of timeoutBodies) add('timeouts', [body], [m.iperfTimeoutMs(body), m.iperfStreamTimeoutMs(body)]);
for (const argv of [['-c', '10.0.0.1', '-J'], ['-T', 'my run', '--extra-data', "it's"], ['-c', 'host;rm', '-b', '1M'], []]) {
  add('commandText', ['/usr/bin/iperf3', argv], m.buildCommandText('/usr/bin/iperf3', argv));
}

// ── capabilities / version / install / peer ──
for (const help of [read('help.txt'), '  -J, --json   output\n  --json-stream\n  --forceflush\n  --bidir', '', 'usage: --jsonx -Jx']) {
  add('caps', [help], m.iperfCapabilitiesFromHelp(help));
}
for (const text of ['iperf 3.9 (cJSON 1.7.13)\nLinux host', 'iperf 3.6', 'iperf 3.7', 'iperf 3.17.1', 'not a version', '', 'iperf 4.0\r\nfoo', '  iperf 10.2.3  ']) {
  add('version', [text], m.iperfVersionInfo(text));
}
const commandSets = [[], ['apt-get'], ['apt-get', 'dnf', 'pacman', 'zypper'], ['winget', 'choco'], ['choco'], ['brew']];
for (const platform of ['linux', 'win32', 'darwin', 'freebsd']) {
  for (const set of commandSets) {
    add('install', [platform, set], m.iperfInstallPlan({ platform, hasCommand: (name) => set.includes(name) }));
  }
}
const peerBodies = [
  [{ mode: 'client', port: 5201 }, ''],
  [{}, ''],
  [{ mode: 'client', protocol: 'SCTP', bind: ' 10.0.0.5 ', port: 'abc' }, ''],
  [{ mode: 'server', port: 5201, duration: 30, protocol: 'udp', bitrate: '50M', direction: 'reverse' }, '192.168.8.20'],
  [{ mode: 'server', duration: 2.5, parallel: 3.5, direction: 'bidir' }, ''],
  [{ mode: 'server', protocol: 'sctp', parallel: 1, duration: -1 }, '10.1.1.1'],
  [{ mode: 'server', protocol: 'udp', direction: 'BIDIR' }, '10.1.1.1'],
];
for (const [body, localAddress] of peerBodies) add('peer', [body, localAddress], m.iperfPeerCommand(body, { localAddress }));

// ── JSON documents ──
function forwardJson(overrides = {}) {
  return {
    start: {
      version: 'iperf 3.17.1',
      timestamp: { time: 'Tue, 01 Dec 2026 10:00:00 GMT' },
      test_start: { protocol: 'TCP', remote_host: '192.168.8.1', server_port: 5201, duration: 5, num_streams: 1 },
    },
    intervals: [
      { sum: { start: 0, end: 1, seconds: 1, bytes: 11500000, bits_per_second: 92000000, retransmits: 0 } },
      { sum: { start: 1, end: 2, seconds: 1, bytes: 11400000, bits_per_second: 91200000, retransmits: 1 } },
      { sum: { start: 2, end: 3, seconds: 1, bytes: 11600000, bits_per_second: 92800000, retransmits: 0 } },
    ],
    end: {
      sum_received: { seconds: 3, bytes: 34500000, bits_per_second: 92000000, receiver: true },
      sum_sent: { seconds: 3, bytes: 34600000, bits_per_second: 92266666, retransmits: 1, sender: true },
    },
    ...overrides,
  };
}
const docs = {};
for (const name of ['tcp-forward', 'tcp-reverse', 'tcp-bidir', 'tcp-parallel', 'udp-forward', 'udp-reverse-server-output', 'refused']) {
  docs[name] = JSON.parse(read(`${name}.json`));
}
docs['synthetic-forward'] = forwardJson();
docs['synthetic-reverse'] = forwardJson({ start: { test_start: { protocol: 'TCP', remote_host: '192.168.8.1', duration: 5, reverse: 1 } } });
docs['synthetic-bidir'] = forwardJson({
  start: { test_start: { protocol: 'TCP', duration: 5, bidir: 1 } },
  end: {
    sum_bidir_forward: { seconds: 5, bytes: 50000000, bits_per_second: 80000000, sender: true },
    sum_bidir_reverse: { seconds: 5, bytes: 25000000, bits_per_second: 40000000, receiver: true },
  },
});
docs['synthetic-bidir-combined'] = forwardJson({ start: { test_start: { bidir: true } }, end: { sum: { seconds: 3, bytes: 9000, bits_per_second: 24000 } } });
docs['synthetic-udp-loss'] = forwardJson({
  start: { test_start: { protocol: 'UDP', remote_host: '192.168.8.1', duration: 5 } },
  end: { sum: { seconds: 5, bytes: 6000000, bits_per_second: 9600000, jitter_ms: 41.8, lost_packets: 120, packets: 2000, lost_percent: 6 } },
});
docs['synthetic-udp-warn'] = forwardJson({
  start: { test_start: {} },
  end: { sum: { seconds: 5, bytes: 6000000, bits_per_second: 9600000, jitter_ms: 1.25, lost_packets: 30, packets: 2000, lost_percent: 1.5 } },
});
docs['synthetic-dip-cpu'] = {
  start: { test_start: { title: 'from raw title', num_streams: '2', port: 5999 }, cpu_utilization_percent: { host_total: 3 } },
  intervals: [
    { sum: { start: 0, end: 1, seconds: 1, bytes: 1e6, bits_per_second: 8e6 } },
    { sum: { start: 1, end: 2, seconds: 1, bytes: 1e6, bits_per_second: 8e6, omitted: true } },
    { sum: { start: 2, end: 3, seconds: 1, bytes: 1e5, bits_per_second: 8e5 } },
    { sum: { start: 3, end: 4, seconds: 1, bytes: 1e6, bits_per_second: 8.5e6 } },
    { streams: [{ start: 4, end: 5, seconds: 1, bytes: 5e5, bits_per_second: 4e6, sender: true }, { start: 4, end: 5, seconds: 1, bytes: '5e5', bits_per_second: '4e6', retransmits: 2 }] },
    { streams: [{ start: 5, end: 6, omitted: true, bits_per_second: 1 }] },
    null, 7, { sum: null },
  ],
  end: { sum_sent: { seconds: 5, bytes: 4.6e6, bits_per_second: 7.36e6, retransmits: 'x', sender: true }, cpu_utilization_percent: { host_total: 91.5, remote_total: '12.25', host_user: null } },
  server_output_text: '\n  server said hi  \n',
  error: 'interrupt - the client has terminated',
};
docs['synthetic-many-intervals'] = {
  start: { test_start: { protocol: 'tcp' } },
  intervals: Array.from({ length: 125 }, (_, i) => ({ sum: { start: i, end: i + 1, seconds: 1, bytes: 1000 + i, bits_per_second: 8000 + i * 8, packets: i % 3, lost_packets: i % 2, lost_percent: 33.333, jitter_ms: i % 4 ? 0.0125 * i : 0 } })),
  end: { sum_received: { seconds: 125, bytes: 1e5, bits_per_second: 1.5e12, receiver: true }, sum_sent: { seconds: 125, bytes: 1e5, bits_per_second: 1.6e12, sender: true } },
};
docs['synthetic-empty-object'] = {};
docs['synthetic-array'] = [];
const optionSets = [
  { role: 'client' },
  { role: 'server' },
  { role: 'client', reverse: true },
  { role: 'client', bidirectional: true },
  {},
];
const metadataSets = [
  {},
  {
    title: 'wifi-dl',
    command: 'iperf3 -c 192.168.8.1 -J -p 5201',
    path: {
      localLabel: 'This machine', localAddress: '192.168.8.20', remoteLabel: 'module eth0', remoteAddress: '192.168.8.1',
      link: 'PC ─eth→ module ─WiFi→ phone', directionText: 'This machine → peer: this machine (client) sends, the peer (server) receives.',
    },
  },
  { title: '   ', command: 42, path: { local: { label: 'This machine' }, link: '', directionText: 'Peer → this machine: x.' } },
  { path: { remoteAddress: '10.0.0.9' } },
];
for (const [name, doc] of Object.entries(docs)) {
  (name === 'synthetic-many-intervals' ? optionSets.slice(0, 2) : optionSets).forEach((options, o) => {
    const analysis = m.analyzeIperfJson(doc, options);
    add('analyze', [ref(name, doc), options], analysis);
    // Each option set is paired with one metadata variant (rotating) to keep
    // the fixture small while still covering every combination across docs.
    const i = o % metadataSets.length;
    const metadata = metadataSets[i];
    add('report', [ref(name, doc), options, ref(`metadata-${i}`, metadata)], report(analysis, doc, metadata));
  });
}
for (const raw of [null, 5, 'text', 0]) {
  for (const options of [{ role: 'server' }, {}, { role: 'weird' }]) {
    const analysis = m.analyzeIperfJson(raw, options);
    add('analyze', [raw, options], analysis);
    add('report', [raw, options, {}], report(analysis, raw, {}));
  }
}

// ── normalized intervals / series ──
const intervalSamples = [
  ...docs['tcp-bidir'].intervals, ...docs['tcp-parallel'].intervals.slice(0, 2), ...docs['udp-forward'].intervals.slice(0, 1),
  ...docs['synthetic-dip-cpu'].intervals,
  { sum: { start: '1', end: '2', bitsPerSecond: 5, jitterMs: 2, lostPackets: 1, lostPercent: 3, sender: true, receiver: 1 } },
  { streams: [] },
  { streams: [{ start: 'x', bits_per_second: 1 }, { start: 2, bits_per_second: 2, jitter_ms: 4 }] },
];
for (const interval of intervalSamples) {
  const point = m.normalizeIperfInterval(interval);
  add('normalize', [interval], point);
  if (point) {
    for (const opts of [{}, { reverse: true }, { bidirectional: true }]) {
      add('intervalSeries', [interval, opts], m.intervalSeries(point, opts));
    }
  }
}

// ── text output ──
const texts = ['tcp-forward', 'tcp-reverse', 'tcp-bidir', 'tcp-parallel', 'udp-forward', 'refused'];
const extraTexts = {
  'js-forward': [
    'Connecting to host 192.168.8.1, port 5201',
    '[  5] local 192.168.8.20 port 53012 connected to 192.168.8.1 port 5201',
    '[ ID] Interval           Transfer     Bitrate         Retr  Cwnd',
    '[  5]   0.00-1.00   sec  11.2 MBytes  93.8 Mbits/sec    0    137 KBytes',
    '[  5]   1.00-2.00   sec  11.1 MBytes  93.4 Mbits/sec    1    131 KBytes',
    '[  5]   2.00-3.00   sec  11.3 MBytes  94.5 Mbits/sec    0    142 KBytes',
    '- - - - - - - - - - - - - - - - - - - - - - - - -',
    '[ ID] Interval           Transfer     Bitrate         Retr',
    '[  5]   0.00-3.00   sec  33.6 MBytes  93.6 Mbits/sec    1             sender',
    '[  5]   0.00-3.00   sec  33.4 MBytes  93.2 Mbits/sec                  receiver',
  ].join('\n'),
  'js-sum': [
    '[  5]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec    0',
    '[  7]   0.00-1.00   sec  5.00 MBytes  41.9 Mbits/sec    0',
    '[SUM]   0.00-1.00   sec  10.0 MBytes  83.9 Mbits/sec    0',
    '[  5]   1.00-2.00   sec  5.00 MBytes  41.9 Mbits/sec    0',
    '[  7]   1.00-2.00   sec  5.00 MBytes  41.9 Mbits/sec    0',
    '[SUM]   1.00-2.00   sec  10.0 MBytes  83.9 Mbits/sec    0',
    '- - - - - - - - - - - - - - - - - - - - - - - - -',
    '[SUM]   0.00-2.00   sec  20.0 MBytes  83.9 Mbits/sec    0             sender',
  ].join('\r\n'),
  'udp-loss-server-report': [
    '[  5]   1.00-0.00   sec  1,024 KBytes  8,000 Kbits/sec  2.5 ms  3/100 (3%)',
    '[  5]   0.00-1.00   sec  512 Bytes  4000 bits/sec  0.5 ms  1/10 (10%)',
    'Server Report:',
    '[  5]   0.00-2.00   sec  1.5 MBytes  6.00 Mbits/s  1.25 ms  4/110 (3.6%)',
    '[  5][weird]   0.00-2.00   sec  1.5 MBytes  6.00 Mbits/s',
  ].join('\n'),
  'only-sender': '[  5]   0.00-3.00   sec  33.6 MBytes  93.6 Mbits/sec    1             sender\n',
  'bidir-no-role': '[  5]   0.00-1.00   sec  1 MBytes  8 Mbits/sec\n- - - - - -\n[  5]   0.00-1.00   sec  1 MBytes  8 Mbits/sec  receiver\n[  5]   0.00-1.00   sec  2 MBytes  9 Mbits/sec\n',
};
const textBodies = {};
for (const name of texts) textBodies[name] = read(`${name}.txt`);
Object.assign(textBodies, extraTexts);
for (const [name, text] of Object.entries(textBodies)) {
  for (const direction of [undefined, 'forward', 'reverse', 'bidir', 'other']) {
    const parsed = m.parseIperf3TextOutput(text, { direction });
    add('textParse', [ref(`text-${name}`, text), direction === undefined ? null : direction], parsed);
    if (parsed.document) {
      const options = { role: 'client', reverse: direction === 'reverse', bidirectional: direction === 'bidir' };
      const analysis = m.analyzeIperfJson(parsed.document, options);
      const docName = `text-${name}-${direction}`;
      add('analyze', [ref(docName, parsed.document), options], analysis);
      add('report', [ref(docName, parsed.document), options, ref('metadata-1', metadataSets[1])], report(analysis, parsed.document, metadataSets[1]));
    }
  }
  for (const line of text.split(/\r?\n/)) {
    const row = m.parseIperfTextRow(line);
    add('textRow', [line], row);
    if (row) {
      for (const opts of [{}, { reverse: true }, { bidirectional: true }]) add('textRowSeries', [line, opts], m.intervalSeries(row, opts));
    }
  }
}
add('textParse', ['x', null], m.parseIperf3TextOutput('x', { direction: null, version: 'iperf 3.9' }));
add('textParse', [ref('text-js-forward', textBodies['js-forward']), 'forward', 'iperf 3.9'], m.parseIperf3TextOutput(textBodies['js-forward'], { direction: 'forward', version: 'iperf 3.9' }));

// ── --json-stream (synthesized from real -J documents) ──
function toStream(doc) {
  const events = [{ event: 'start', data: doc.start }];
  for (const interval of doc.intervals) events.push({ event: 'interval', data: interval });
  events.push({ event: 'end', data: doc.end });
  return events.map((event) => JSON.stringify(event)).join('\n') + '\n';
}
const streams = {
  'tcp-forward.jsonstream': toStream(docs['tcp-forward']),
  'tcp-bidir.jsonstream': toStream(docs['tcp-bidir']),
  'odd.jsonstream': '{"event":"start","data":{"test_start":{"protocol":"UDP"}}}{"event":"interval","data":{"foo":1}}garbage{"event":"interval","data":{"sum":{"start":0,"end":1,"bits_per_second":5,"note":"has } brace and \\" quote"}}}\n{"intervals":[1]}{"end":{"sum":{"bytes":3}}}{"event":"error","data":"x"}{"event":"end","data":null}{"partial":',
};
for (const [name, text] of Object.entries(streams)) fs.writeFileSync(path.join(dir, name), text);
// Mirrors app-server's pumpIperfJsonStream + findJsonObjectEnd.
function findJsonObjectEnd(text) {
  let depth = 0; let inString = false; let escaped = false;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (inString) { if (escaped) { escaped = false; continue; } if (ch === '\\') { escaped = true; continue; } if (ch === '"') inString = false; continue; }
    if (ch === '"') { inString = true; continue; }
    if (ch === '{') { depth += 1; continue; }
    if (ch === '}') { depth -= 1; if (depth === 0) return i; }
  }
  return -1;
}
function pump(text, chunkSize) {
  let buffer = '';
  const events = [];
  for (let i = 0; i < text.length; i += chunkSize) {
    buffer += text.slice(i, i + chunkSize);
    for (;;) {
      const start = buffer.indexOf('{');
      if (start < 0) { buffer = ''; break; }
      if (start > 0) buffer = buffer.slice(start);
      const end = findJsonObjectEnd(buffer);
      if (end < 0) break;
      const t = buffer.slice(0, end + 1);
      buffer = buffer.slice(end + 1);
      let payload;
      try { payload = JSON.parse(t); } catch { continue; }
      if (!payload || typeof payload !== 'object') continue;
      events.push([String(payload.event || (payload.end ? 'end' : payload.intervals ? 'interval' : 'start')), payload]);
    }
  }
  return events;
}
for (const name of Object.keys(streams)) {
  const text = read(name);
  const events = pump(text, 7);
  add('pump', [name, 7], events);
  const assembler = m.createJsonStreamAssembler();
  const accepted = events.map(([event, payload]) => assembler.push(event, payload));
  const doc = assembler.document();
  add('assemble', [name], { accepted, document: doc, last: assembler.lastInterval() });
  if (doc) {
    const bidir = name.includes('bidir');
    const analysis = m.analyzeIperfJson(doc, { role: 'client', bidirectional: bidir });
    add('analyze', [ref(`stream-${name}`, doc), { role: 'client', bidirectional: bidir }], analysis);
  }
}
const asm = m.createJsonStreamAssembler();
add('assemble', ['<empty>'], { accepted: [], document: asm.document(), last: asm.lastInterval() });

// ── app-server.js helpers (extracted verbatim and evaluated with stubs) ──
const serverPath = process.argv[3] || path.join(path.dirname(require.resolve(process.argv[2] || '/tmp/probex-main/app/desktop/iperf-model.js')), 'app-server.js');
const serverSource = fs.readFileSync(serverPath, 'utf8');
const extract = (name) => {
  const start = serverSource.indexOf(`function ${name}(`);
  const end = serverSource.indexOf('\n}\n', start);
  return serverSource.slice(start, end + 3);
};
const helpers = new Function('iperfPeerCommand', 'localAddressList', 'beginSse',
  `${extract('iperfDataPath')}\n${extract('iperfDirectionText')}\n${extract('stripAnsi')}\n${extract('beginSse')}\n` +
  'return { iperfDataPath, iperfDirectionText, stripAnsi, beginSse };');
const firstAddress = '192.168.8.20';
const h = helpers(m.iperfPeerCommand, () => [{ name: 'eth0', address: firstAddress, netmask: '255.255.255.0' }]);
const dataPathBodies = [
  {}, { mode: 'server' }, { mode: 'Server', bind: ' 10.0.0.1 ', direction: 'bidir', protocol: 'UDP', port: '5202' },
  { host: ' 192.168.8.1 ', remoteLabel: '  ', link: ' PC → module ', direction: 'reverse', protocol: 'udp' },
  { host: 'h', protocol: 'udp' }, { mode: 'server', protocol: 'udp', direction: 'x', duration: 10, bitrate: '5M', remoteLabel: 'phone' },
];
for (const body of dataPathBodies) add('dataPath', [body, firstAddress], h.iperfDataPath(body));
for (const text of ['\x1b[31mred\x1b[0m plain', '\x1b]0;title\x07after', 'iperf3: error - \x1b[1mbold', '']) add('stripAnsi', [text], h.stripAnsi(text));
{
  const frames = [];
  const res = { writableEnded: false, writeHead() {}, write(chunk) { frames.push(chunk); } };
  const emit = h.beginSse(res);
  const events = [['started', { args: ['-c', 'h'], live: true, n: 1.5, u: 'ü\n"q"' }], ['done', { exitCode: 130, cancelled: true }], ['interval', { index: 1, series: { clientToServer: 93800000, x: 1e21, y: 1e-7 } }]];
  for (const [event, data] of events) {
    emit(event, data);
    add('sseFrame', [event, data], frames[frames.length - 1]);
  }
}

// ── formatting ──
const numbers = [0, 1, 0.125, 0.005, 1.005, 2.5, 9.995, 9.999, 10, 99.95, 100, 999.5, 999.4999, 1000, 1023, 1024, 1536, 92000000, 93200000, 1e12, 1.5e15, 9.99e15, -5, -1500, NaN, 12.345, 33.333];
add('format', [numbers], numbers.map((n) => [m.formatBits(n), m.formatBytes(n), m.formatPercent(n), m.formatSeconds(n), m.formatMs(n)]));

fs.writeFileSync(path.join(dir, 'golden.json'), `${JSON.stringify({ docs: docTable, cases }, null, 0)}\n`);
console.log(`wrote ${cases.length} cases`);
