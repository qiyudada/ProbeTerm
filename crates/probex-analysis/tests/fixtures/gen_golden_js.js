// Regenerate JS golden fixtures from the reference desktop app.
// Usage: node gen_golden_js.js /path/to/probex-main
// The scan/detect functions below are copied verbatim from app-server.js.
const fs = require('fs');
const path = require('path');
const root = process.argv[2];
const analysis = require(path.join(root, 'app/desktop/analysis-model.js'));
const { FAILURE_PATTERNS } = analysis;

function scanLogInput(body, contexts) {
  let logText = String(body.logText || '');
  if (!logText && body.contextId) {
    const context = contexts.get(String(body.contextId));
    if (context) {
      logText = String(context.content || '');
    }
  }
  const lines = logText.split(/\r\n|\r|\n/);
  const events = [];
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    for (const pattern of FAILURE_PATTERNS) {
      if (pattern.regex.test(line)) {
        events.push({
          patternId: pattern.patternId,
          name: pattern.name,
          severity: pattern.severity,
          lineNumber: i + 1,
          line,
          hint: pattern.hint,
        });
      }
    }
  }
  return {
    sessionId: body.sessionId ? String(body.sessionId) : '',
    scannedLines: lines.length,
    events,
  };
}

function detectAndBroadcastFailures(session, sessionId, broadcastLog) {
  const tail = (session._uncheckedLogTail || '');
  if (!tail) return;
  if (tail.length < 2048) return;
  const lines = tail.split(/\r\n|\r|\n/);
  session._uncheckedLogTail = '';
  if (!session._seenFailures) session._seenFailures = new Set();
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    for (const pattern of FAILURE_PATTERNS) {
      if (pattern.regex.test(line)) {
        const key = `${sessionId}:${pattern.patternId}`;
        if (session._seenFailures.has(key)) continue;
        session._seenFailures.add(key);
        broadcastLog.push({
          type: 'failure.detected',
          sessionId,
          pattern: {
            patternId: pattern.patternId, name: pattern.name, severity: pattern.severity,
            lineNumber: i + 1, line, hint: pattern.hint,
          },
        });
        break;
      }
    }
  }
}

const sample = [
  'boot ok',
  '[10.123] Kernel panic - not syncing',
  'watchdog: rebooting now',
  '+CREG: 0,2',
  '+CGREG: 1, 3',
  'AT+CSQ timeout',
  'retry 550 times',
  '550 Permission denied',
  'sftp login incorrect',
  'credssp required',
  'password required',
  'rdp connect failed',
  'ssh: Permission denied (publickey).',
  'telnet session timeout',
  'out of memory: kill process',
  'oom-killer invoked',
  'modem crash detected',
  'subsys modem restart',
  'no response from module',
  'Login incorrect',
  'x550y',
  'FATAL error here',
  'Segmentation fault',
  'warning: deprecated api',
  'connection timed out',
  'BUG: soft lockup',
  'U-Boot SPL 2020.01',
  'U-Boot 2020.01 (Jan 01 2020)',
  'DRAM:  512 MiB',
  'Hit any key to stop autoboot:  0',
  '## Booting kernel from Legacy Image',
  'Starting kernel ...',
  'Linux version 5.10.0',
  'Memory: 123456K/262144K available',
  'Run /sbin/init as init process',
  'mdm9607 login: ',
  '',
  'errors-galore',
  'unable to handle kernel paging request',
];
const text = sample.join('\r\n') + '\n';
const out = {};
out.scan = scanLogInput({ sessionId: 's1', logText: text }, new Map());
out.scanContext = scanLogInput({ contextId: 'c1' }, new Map([['c1', { content: 'a\nwatchdog\n' }]]));
out.scanEmpty = scanLogInput({}, new Map());
out.problems = sample.map((line) => analysis.matchProblems(line));
out.markers = sample.map((line) => analysis.matchMarkers(line));

const session = {};
const events = [];
const chunks = [];
let filler = '';
for (let i = 0; i < 60; i += 1) { filler += `filler line ${i} with some padding text\n`; }
chunks.push('watchdog reset\n');
chunks.push(filler);
chunks.push(text);
chunks.push(filler + 'Kernel panic again\nwatchdog again\nout of memory\n');
chunks.push('short\n');
const perChunk = [];
for (const chunk of chunks) {
  session._uncheckedLogTail = (session._uncheckedLogTail || '') + chunk;
  const log = [];
  detectAndBroadcastFailures(session, 'sess-1', log);
  perChunk.push(log);
  events.push(...log);
}
out.live = { chunks, perChunk, pending: session._uncheckedLogTail };

fs.writeFileSync(path.join(__dirname, 'golden_js.json'), JSON.stringify(out, null, 1));
console.log('ok');
