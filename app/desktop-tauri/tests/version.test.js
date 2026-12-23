// The window shows package.json's version (via tauri.conf.json) and the core
// reports the Cargo workspace version; a release must not disagree with itself.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

test('desktop package and Rust workspace share one version', () => {
  const pkg = require('../package.json');
  const cargo = fs.readFileSync(path.join(__dirname, '..', '..', '..', 'Cargo.toml'), 'utf8');
  const match = cargo.match(/\[workspace\.package\][^[]*?\nversion\s*=\s*"([^"]+)"/);
  assert.ok(match, 'workspace.package.version missing');
  assert.equal(pkg.version, match[1]);
  const conf = require('../src-tauri/tauri.conf.json');
  assert.equal(conf.version, '../package.json');
});
