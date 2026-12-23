const assert = require('node:assert/strict');
const test = require('node:test');
const analysis = require('../src/analysis-model.js');

test('the packaged app includes the shared analysis model', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  // Tauri bundles the whole frontendDist directory; the page must load it.
  const html = fs.readFileSync(path.join(__dirname, '..', 'src', 'index.html'), 'utf8');
  assert.match(html, /<script src="\.\/analysis-model\.js"><\/script>/);
});

test('named failures take precedence over generic levels and retain actionable hints', () => {
  const problems = analysis.matchProblems('[ 1.2] Kernel panic: fatal error');
  assert.equal(problems.length, 1);
  assert.equal(problems[0].patternId, 'kernel_panic');
  assert.equal(problems[0].severity, 'Critical');
  assert.ok(problems[0].hint);
  assert.equal(analysis.matchProblems('ERROR: sensor failed')[0].kind, 'error');
  assert.equal(analysis.matchProblems('WARNING: sensor missing')[0].kind, 'warning');
  assert.equal(analysis.matchProblems('BUG: unable to handle page fault')[0].severity, 'Critical');
  assert.equal(analysis.matchProblems('configuration required').length, 0);
  assert.equal(analysis.matchProblems('CredSSP required')[0].patternId, 'rdp_connection_failed');
  assert.equal(analysis.matchProblems('device ready').length, 0);
});

test('boot markers identify stages instead of filing arbitrary keyword matches', () => {
  for (const [line, phase] of [
    ['U-Boot SPL 2024.01', 'spl'],
    ['U-Boot 2024.01 (board)', 'uboot'],
    ['Starting kernel ...', 'kernel'],
    ['Linux version 6.6.1', 'kernel'],
    ['Run /sbin/init as init process', 'userspace'],
    ['board login:', 'userspace'],
  ]) {
    assert.ok(analysis.matchMarkers(line).some((marker) => marker.phase === phase), line);
    assert.ok(analysis.phaseLabel(phase));
  }
  assert.deepEqual(analysis.matchMarkers('normal application output'), []);
});

test('filter terms support phrases, both exclusion prefixes and AND includes', () => {
  const filter = analysis.compileFilter({ query: 'sensor "not ready" -debug ⊇"core dumped"' });
  assert.equal(filter.error, '');
  assert.equal(filter.test('SENSOR is not ready'), true);
  assert.equal(filter.test('sensor ready'), false);
  assert.equal(filter.test('sensor not ready debug'), false);
  assert.equal(filter.test('sensor not ready core dumped'), false);
  assert.equal(analysis.compileFilter({ query: '-debug' }).test('normal line'), true);
  assert.equal(analysis.compileFilter({ query: '' }).test('normal line'), false);
});

test('filter case and regex modes validate errors and do not retain regex state', () => {
  const exact = analysis.compileFilter({ query: 'ERROR', caseSensitive: true });
  assert.equal(exact.test('error'), false);
  assert.equal(exact.test('ERROR'), true);
  const regex = analysis.compileFilter({ query: '^error\\d+$', regex: true });
  assert.equal(regex.test('ERROR42'), true);
  assert.equal(regex.test('ERROR42'), true);
  assert.equal(regex.test('prefix ERROR42'), false);
  const invalid = analysis.compileFilter({ query: '[', regex: true });
  assert.match(invalid.error, /Invalid regular expression/);
  assert.equal(invalid.test('anything'), false);
});
