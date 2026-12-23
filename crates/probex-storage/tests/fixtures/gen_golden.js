// Regenerates golden.json: outputs of the original app-server.js functions on
// tricky inputs, compared byte-for-byte by tests/golden.rs.
//
//   node gen_golden.js /path/to/probex-main
//
// Inputs are kept as JSON *text* so both sides parse the same bytes (JS
// objects reorder integer-like keys on parse).
'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');
const Module = require('module');

const root = path.resolve(process.argv[2] || '/tmp/probex-main');
const serverPath = path.join(root, 'app', 'desktop', 'app-server.js');
const m = new Module(serverPath, module);
m.filename = serverPath;
m.paths = Module._nodeModulePaths(path.dirname(serverPath));
m._compile(
  fs.readFileSync(serverPath, 'utf8') +
    '\nmodule.exports.__t = { sanitizeProfile, defaultProfile, sanitizeEditor, exportConfigBundle, applyConfigBundle,' +
    ' CONFIG_BUNDLE_KINDS, recentSessionKey, sanitizeRecentSessions, deduplicateRecentSessions, isLikelyRemoteEndpoint,' +
    ' readRecentSessions, writeRecentSessions, addRecentSession, updateRecentSession, removeRecentSession,' +
    ' sanitizeFileToken, ensureLogFileName, sanitizeContextKind, expandHomeDir, resolveTrackerReportPath,' +
    ' normalizeOllamaBaseUrl, sanitizeOllamaModelName };',
  serverPath,
);
const t = m.exports.__t;

const pretty = (v) => JSON.stringify(v, null, 2);
// The Rust profile gained a UI-language field after this legacy JS snapshot.
// Keep the original JS output otherwise unchanged when regenerating fixtures.
function withLanguage(text) {
  const value = JSON.parse(text);
  const profile = value.profile && typeof value.profile === 'object' ? value.profile : value;
  if (profile.settings && typeof profile.settings === 'object') {
    const { theme, ...rest } = profile.settings;
    profile.settings = { theme: theme ?? 'default', language: 'en', ...rest };
  }
  return pretty(value);
}
function attempt(fn) {
  try {
    const value = fn();
    return { ok: true, text: value === undefined ? null : pretty(value) };
  } catch (error) {
    return { ok: false, error: String(error && error.message) };
  }
}

// ── Profiles ────────────────────────────────────────────────────────────
const profileInputs = [
  'null', '{}', '"str"', '[]', '42', 'true',
  '{"serial":null}', '{"exports":null}', '{"settings":null}', '{"serial":[],"exports":"x","settings":5}',
  '{"serial":{"port":42,"baudrate":"9600","bytesize":"7","parity":"e","stopbits":"1.5","lineEnding":"LF","dtr":"true","rts":1,"xonxoff":true,"autoReconnect":0,"reconnectDelayMs":"100","reconnectMaxAttempts":99.5,"recentPorts":[" COM3 ","",null,5,{},[1,2],"a","b","c","d","e","f","g","h","i","j"]}}',
  '{"serial":{"parity":["n"],"stopbits":2,"bytesize":9,"lineEnding":"none","autoReconnect":false,"port":"  /dev/ttyUSB0 "}}',
  '{"serial":{"parity":"x","stopbits":[1.5],"bytesize":[],"lineEnding":["cr"],"recentPorts":"COM1"}}',
  '{"serial":{"baudrate":1,"baudrate":9600}}',
  '{"settings":{"__proto__":{"theme":"red"},"theme":"violet"}}',
  '{"settings":{"theme":"pink","rawInputEnabled":0,"autoOpenAtPanel":false,"atPanelVisible":"true","highlightRulesCollapsed":null,"terminalMarkersVisible":false,"useOllamaByDefault":true,"analysisPanelOpen":1,"autoReplyEnabled":true,"sidebarCollapsedBlocks":[0,"a","",null,{},[]],"sessionOrder":"s1","trackReportDir":"  ~/reports  "},"exports":{"logDir":5}}',
  '{"settings":{"highlightRules":[null,"x",{"text":"  "},{"text":5},{"text":" err ","style":"danger","foreground":" #f00 ","background":"","bold":"true","caseSensitive":false,"wholeWord":true,"extra":1},{"text":"w","style":"bogus","bold":true,"foreground":5},[1]]}}',
  '{"settings":{"highlightRules":"nope"}}',
  '{"settings":{"autoReplyRules":[null,{"pattern":"  "},{"pattern":" login: ","response":"root\\\\n","isRegex":"true","caseSensitive":true,"delayMs":"250","enabled":false,"autoSend":true},{"pattern":5,"response":5},{"pattern":"p","delayMs":-5},{"pattern":"q","delayMs":1e9},{"pattern":"r","delayMs":"x"}]}}',
  '{"settings":{"logMonitorKeywords":[{"text":"err"},{"patterns":["a","a"," b ",5,""]},{"id":"dup","text":"x"},{"id":"dup","text":"y"},{"color":"#ABCDEF","text":"z"},{"color":"#abcdef","text":"zz"},"str",null,{"patterns":[]},{"text":"t9"},{"text":"t10","name":0},{"text":"t11","isRegex":true,"caseSensitive":"yes","name":"' + 'n'.repeat(99) + '😀tail"},{"id":"group-1","text":"clash"},{"text":"t14"},{"text":"t15"}]}}',
  '{"settings":{"logMonitorKeywords":[{"text":"a","color":["#ffffff"]}]}}',
  '{"settings":{"logMonitorKeywords":{"text":"a"}}}',
  '{"quickCommands":[null,"","  ls  ",5,true,false,0,{"id":1,"name":null,"category":"AT","command":"AT","tags":[" a ","",null,1,2,3,4,5,6,7,8,9,10],"favorite":"yes","lastUsed":0},{"category":"linux","lastUsed":"2024","favorite":true,"description":{}},[1,2],{"lastUsed":{"b":1,"2":2,"1":3}},{"lastUsed":12345678901234567890},{"lastUsed":1e21}]}',
  '{"quickCommands":"notarray"}',
  '{"editor":{"default":" vim ","customPath":5,"fallbackChain":[],"lastUsed":[" a ","b","c","d"],"available":{"vim":" /usr/bin/vim ","foo":"/x","nano":"  ","code":5,"kate":"/k"},"detectedAt":"123"}}',
  '{"editor":{"fallbackChain":[" ",""],"lastUsed":"x","available":["a"],"detectedAt":-1}}',
  '{"editor":"x"}', '{"editor":null}', '{"editor":[]}',
  '{"serial":{"port":"\\u0001\\"\\\\\\u2028\\u007f\\b\\f\\t\\r\\n\\u001f é"}}',
];
for (const v of ['null', '""', '"  "', '999', '200001', '"5000.9"', 'true', 'false', '[]', '[5000]', '[1,2]', '"0x2710"', '"Infinity"', '-1', '-0.5', '1e300', '7.9', '32.5', '"12px"', '0', '500.9', '501', '512.7', '140.5', '139.5', '900.5', '1.5', '2', '"1e3"', '{}', '0.1']) {
  profileInputs.push(
    `{"serial":{"baudrate":${v},"bytesize":${v},"stopbits":${v},"reconnectDelayMs":${v},"reconnectMaxAttempts":${v}},` +
      `"settings":{"scrollback":${v},"fontSize":${v},"trackWindowSize":${v},"explorerDragStageMb":${v},"analysisPanelHeight":${v},"autoReplyRules":[{"pattern":"x","delayMs":${v}}]},` +
      `"editor":{"detectedAt":${v}}}`,
  );
}
for (const v of ['"http://localhost:11434"', '"http://LOCALHOST:11434/"', '"http://127.1:8080"', '"https://localhost"', '"http://[::1]:11434"', '"http://user@localhost"', '"http://:@localhost"', '"http://localhost/api"', '"http://localhost?x"', '"http://localhost/?"', '"http://localhost#"', '"http://example.com"', '"not a url"', '""', 'null', '5', '"http://127.0.0.1:80"', '"  http://127.0.0.2:1/  "', '"http://localhost.:1"', '"http://0x7f.1:5"']) {
  profileInputs.push(`{"settings":{"localModelBaseUrl":${v}}}`);
}
for (const v of ['"qwen2.5:7b"', '" llama3 "', '"-bad"', `"${'a'.repeat(201)}"`, `"${'a'.repeat(200)}"`, '"x/y:z"', '5', '"a b"']) {
  profileInputs.push(`{"settings":{"localModelName":${v}}}`);
}
const profiles = profileInputs.map((inputText) => {
  const result = attempt(() => t.sanitizeProfile(JSON.parse(inputText)));
  if (result.ok) result.text = withLanguage(result.text);
  return { inputText, ...result };
});

// ── Config bundles ──────────────────────────────────────────────────────
const rich = t.sanitizeProfile(JSON.parse(profileInputs[10]));
rich.settings.highlightRules = [{ text: 'ERROR', style: 'danger' }];
rich.settings.sidebarCollapsedBlocks = ['a'];
rich.settings.sessionOrder = ['s1'];
rich.settings.highlightRulesCollapsed = false;
rich.quickCommands = [{ id: 'q1', name: '', category: 'at', command: 'AT' }, 'plain', { id: 'q2', name: 'ls', category: '', command: 'ls -la' }];
const richText = JSON.stringify(rich);

const exportInputs = [JSON.stringify(t.defaultProfile()), richText, '{"serial":null,"settings":{"highlightRules":null}}', '{"quickCommands":[null,{"name":0,"command":"x","category":null}]}'];
const exports_ = exportInputs.map((inputText) => {
  const r = attempt(() => {
    const bundle = t.exportConfigBundle(JSON.parse(inputText));
    bundle.exportedAt = 'EXPORTED_AT';
    return bundle;
  });
  return { inputText, ...r };
});

const bundleCases = [
  { current: '{}', bundle: JSON.stringify({ kind: 'ai-serial-config', version: 1, settings: { defaultBaudrate: 921600, defaultParity: 'e', defaultStopbits: '2', webviewScrollback: 50, webviewFontSize: null, trackReportDir: ' ~/rep ', unknownKey: 1 }, quickCommands: [{ name: 'CSQ', command: ' AT+CSQ ', group: 'AT' }, { command: '' }, { command: 'ls', group: ' Linux ', id: 'keep', description: ' list ' }, null, 'str', { command: 5, name: 0 }], webviewHighlightRules: [{ text: 'ERROR', style: 'danger' }, { text: '' }] }) },
  { current: richText, bundle: JSON.stringify(t.exportConfigBundle(rich)) },
  { current: richText, bundle: JSON.stringify({ kind: 'probex-config', desktop: { serial: { baudrate: 57600, recentPorts: ['X'], port: 'COM9' }, exports: { logDir: ' /logs ' }, settings: { theme: 'red', sidebarCollapsedBlocks: ['zzz'], sessionOrder: ['zzz'], highlightRulesCollapsed: true, scrollback: 3000 } }, settings: { defaultBaudrate: 1 } }) },
  { current: richText, bundle: JSON.stringify({ kind: 'probex-config', desktop: [], settings: { defaultBaudrate: 1 } }) },
  { current: richText, bundle: JSON.stringify({ kind: 'probex-config', desktop: { serial: 'x', settings: null } }) },
  { current: richText, bundle: JSON.stringify({ kind: 'probex-config', settings: null, quickCommands: 'x', webviewHighlightRules: 'y' }) },
  { current: richText, bundle: JSON.stringify({ kind: 'probex-config', webviewHighlightRules: [] , quickCommands: [] }) },
  { current: '{}', bundle: 'null' },
  { current: 'null', bundle: '{}' },
];
const applies = bundleCases.map(({ current, bundle }) => {
  const r = attempt(() => {
    const cur = current === '{}' ? t.sanitizeProfile({}) : JSON.parse(current);
    const out = t.applyConfigBundle(cur, JSON.parse(bundle));
    return JSON.parse(JSON.stringify(out).replace(/imported-[0-9a-f]{8}/g, 'imported-ID'));
  });
  if (r.ok) r.text = withLanguage(r.text);
  return { currentText: current, bundleText: bundle, ...r };
});
const kinds = ['{"kind":"probex-config"}', '{"kind":"ai-serial-config"}', '{"kind":"other"}', '{}', '[]', 'null', '"probex-config"', '{"kind":["probex-config"]}'].map((inputText) => {
  const body = JSON.parse(inputText);
  return { inputText, value: !(!body || typeof body !== 'object' || !t.CONFIG_BUNDLE_KINDS.includes(body.kind)) };
});

// ── Recent sessions ─────────────────────────────────────────────────────
const entries = [
  { type: 'serial', port: 'COM3' }, { type: 'serial', port: ' COM3 ', baudrate: 9600 }, { type: 'serial', port: 'COM3', baudrate: '9600' },
  { type: 'serial', port: 'COM3', baudrate: 0 }, { type: 'serial', port: '' }, { type: 'serial', port: 5, baudrate: 1.5 },
  { type: 'ssh', host: 'h' }, { type: 'ssh', host: ' h ', sshPort: 2222, username: ' u ' }, { type: 'ssh', username: 'u' },
  { type: 'telnet', host: 'h', telnetPort: '2323' }, { type: 'telnet' }, { type: 'other', host: 'h' }, {}, [], { type: 'serial', port: ['a', 'b'] },
];
const keys = entries.map((e) => ({ inputText: JSON.stringify(e), value: t.recentSessionKey(e) }));
const endpoints = ['"tcp://1.2.3.4:23"', '"host.example.com:2323"', '"1.2.3.4:23"', '"[::1]:23"', '"COM3"', '"/dev/ttyUSB0"', '"localhost:23"', '""', 'null', '"  a.b:1  "', '"a.b:123456"', '"rfc2217://x"', '"1a://x"'].map((inputText) => ({ inputText, value: t.isLikelyRemoteEndpoint(JSON.parse(inputText)) }));
const listText = JSON.stringify([null, 'x', { type: 'serial', port: 'COM3' }, { type: 'serial', port: 'tcp://h:1' }, { type: 'serial', port: 'COM3', note: 'dup' }, { type: 'ssh', host: 'h' }, { type: 'nokey' }, [], { type: 'serial', port: 'h.example:23' }]);
const recentLists = {
  inputText: listText,
  sanitized: t.sanitizeRecentSessions(JSON.parse(listText)),
  deduped: t.deduplicateRecentSessions(t.sanitizeRecentSessions(JSON.parse(listText))),
};

const scratch = path.resolve(__dirname, '..', '..', '..', '..', 'target', 'probex-storage-golden');
fs.rmSync(scratch, { recursive: true, force: true });
fs.mkdirSync(scratch, { recursive: true });
const RealDate = Date;
global.Date = class extends RealDate {
  toISOString() { return 'NOW'; }
};
const readFile = () => { try { return fs.readFileSync(path.join(scratch, 'recent-sessions.json'), 'utf8'); } catch { return null; } };
const ops = [
  ['write', [JSON.parse(listText)]],
  ['add', [{ type: 'serial', port: 'COM4', baudrate: 115200, lastSessionId: 's1' }]],
  ['add', [{ type: 'serial', port: 'COM3', baudrate: 115200, label: 'again' }]],
  ['add', [{ type: 'ssh', host: 'h', connectionCount: 7 }]],
  ['add', [{ type: 'nokey' }]],
  ['update', ['serial:COM4:115200', { port: 'COM5', label: 'renamed' }]],
  ['update', ['serial:COM5:115200', { port: 'COM3' }]],
  ['update', ['serial:COM3:115200', { port: '' }]],
  ['update', ['missing', { port: 'x' }]],
  ['update', ['serial:COM3:115200', null]],
  ['update', ['serial:COM3:115200', ['z']]],
  ['remove', [{ type: 'ssh', host: 'h' }]],
  ['remove', [{ type: 'telnet', host: 'none' }]],
];
for (let i = 0; i < 25; i += 1) ops.push(['add', [{ type: 'telnet', host: `h${i}` }]]);
ops.push(['write', [[{ type: 'serial', port: 'C', connectionCount: '3' }, { type: 'serial', port: 'D', connectionCount: true }]]]);
ops.push(['add', [{ type: 'serial', port: 'C' }]]);
ops.push(['add', [{ type: 'serial', port: 'D' }]]);
const recentOps = ops.map(([op, args]) => {
  const fn = { write: t.writeRecentSessions, add: t.addRecentSession, update: t.updateRecentSession, remove: t.removeRecentSession }[op];
  const r = fn(scratch, ...args);
  return { op, argsText: JSON.stringify(args), returned: r === undefined ? null : r, file: readFile() };
});
global.Date = RealDate;
fs.rmSync(scratch, { recursive: true, force: true });

// ── Small helpers ───────────────────────────────────────────────────────
const tokens = ['a/b\\c d__.log', '--.x.--', '串口😀1', '/dev/ttyUSB0', 'COM3', '...', '', 'a--b', '_x_'].map((v) => ({ input: v, value: t.sanitizeFileToken(v) }));
const logNames = ['my capture.txt', '  .hidden ', 'a.b.c', '', 'x.', '.', 'name', 'a b/c.d'].map((v) => ({ input: v, value: t.ensureLogFileName(v) }));
const contextKinds = [' Sess#1 ', '', 'ABC_def.-9', '串口'].map((v) => ({ input: v, value: t.sanitizeContextKind(v) }));
const home = os.homedir();
const expand = ['~', '~/x', '~\\x', '  ~/a/../b  ', '/abs', 'rel', '', '~x'].map((v) => ({ input: v, value: t.expandHomeDir(v) }));
const reportPaths = [['~/r', 'a.md'], ['/abs', '../../etc/passwd'], ['rel/dir', ' x.md '], ['/abs', 'sub/'], ['/abs', 'a/../b.md']].map(([dir, file]) => ({ dir, file, value: t.resolveTrackerReportPath(dir, file) }));

fs.writeFileSync(
  path.join(__dirname, 'golden.json'),
  pretty({ home, repoRoot: root, profiles, exports: exports_, applies, kinds, keys, endpoints, recentLists, recentOps, tokens, logNames, contextKinds, expand, reportPaths, defaultProfileText: withLanguage(pretty(t.defaultProfile())) }) + '\n',
);
console.log('profiles', profiles.length, 'applies', applies.length, 'recentOps', recentOps.length);
