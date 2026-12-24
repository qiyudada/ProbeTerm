const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer');

function fakeElement() {
  const classes = new Set();
  const children = [];
  let ownText = '';
  return {
    get textContent() {
      return children.length ? ownText + children.map((child) => child.textContent).join('') : ownText;
    },
    set textContent(value) {
      ownText = String(value ?? '');
      children.length = 0;
    },
    appendChild(child) { children.push(child); return child; },
    disabled: false,
    style: {},
    dataset: {},
    className: '',
    getAttribute() { return null; },
    setAttribute() {},
    addEventListener() {},
    removeEventListener() {},
    remove() {},
    append(...nodes) { nodes.forEach((node) => children.push(node)); },
    querySelector() { return null; },
    querySelectorAll() { return []; },
    focus() {},
    blur() {},
    select() {},
    getBoundingClientRect() { return { width: 0, height: 0, left: 0, top: 0 }; },
    classList: {
      add(...names) { names.forEach((name) => classes.add(name)); },
      remove(...names) { names.forEach((name) => classes.delete(name)); },
      toggle(name, enabled) {
        if (enabled === undefined) {
          if (classes.has(name)) { classes.delete(name); return false; }
          classes.add(name);
          return true;
        }
        if (enabled) classes.add(name); else classes.delete(name);
        return Boolean(enabled);
      },
      contains(name) { return classes.has(name); },
    },
  };
}

function storageProbe() {
  const elements = Object.fromEntries([
    'storage-usage-summary',
    'storage-usage-breakdown',
    'storage-status',
    'storage-refresh-btn',
    'storage-cleanup-btn',
    'open-storage-captures-btn',
  ].map((id) => [id, () => fakeElement()]));
  return bootRenderer({ elements, createElement: () => fakeElement() });
}

const REPORT = {
  totalBytes: 1610612736,
  managedBytes: 1610612736,
  retentionDays: 30,
  runtimeMaxBytes: 1073741824,
  backupFiles: 10,
  tempMaxAgeHours: 24,
  portable: true,
  categories: [
    { key: 'logs', bytes: 1073741824, files: 2, autoManaged: true },
    { key: 'captures', bytes: 536870912, files: 1, autoManaged: true },
    { key: 'exports', bytes: 0, files: 0, autoManaged: false },
  ],
};

test('storage status renders the total, policy and non-empty categories', async () => {
  const probe = storageProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const calls = [];
    probe.sandbox.requestJson = async (url, options) => {
      calls.push({ url, options });
      return REPORT;
    };
    const result = await probe.call('loadStorageStatus');
    assert.equal(result.totalBytes, REPORT.totalBytes);
    assert.deepEqual(calls.map((call) => call.url), ['/api/storage/status']);
    assert.equal(probe.element('storage-usage-summary').textContent,
      'Storage used: 1.50 GB · portable mode · automatic cleanup: 30 days / 1.00 GB');
    assert.equal(probe.element('storage-usage-breakdown').textContent,
      'Logs 1.00 GB · Captures 512.0 MB');
  } finally {
    probe.cleanup();
  }
});

test('storage status and cleanup messages follow the selected language', async () => {
  const probe = storageProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read("window.probexI18n.apply('zh')");
    probe.call('renderStorageStatus', REPORT);
    probe.read(`state.storage = ${JSON.stringify(REPORT)}`);
    assert.equal(probe.element('storage-usage-summary').textContent,
      '已用存储：1.50 GB · 便携模式 · 自动清理：30 天 / 1.00 GB');
    assert.equal(probe.element('storage-usage-breakdown').textContent,
      '日志 1.00 GB · 捕获 512.0 MB');
    assert.equal(
      probe.read("window.probexI18n.t('Cleaned up 2 items and reclaimed 1.00 MB.')"),
      '已清理 2 项，回收 1.00 MB。',
    );
    probe.call('setAppLanguage', 'en', { persist: false });
    assert.equal(probe.element('storage-usage-summary').textContent,
      'Storage used: 1.50 GB · portable mode · automatic cleanup: 30 days / 1.00 GB');
    assert.equal(probe.element('storage-usage-breakdown').textContent,
      'Logs 1.00 GB · Captures 512.0 MB');
  } finally {
    probe.cleanup();
  }
});

test('cleanup confirms, posts, reports reclaimed bytes and refreshes the summary', async () => {
  const probe = storageProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    let confirmMessage = '';
    const calls = [];
    probe.sandbox.confirm = (message) => { confirmMessage = message; return true; };
    probe.sandbox.requestJson = async (url, options) => {
      calls.push({ url, options });
      return {
        removedEntries: 2,
        reclaimedBytes: 1048576,
        portable: true,
        storage: { ...REPORT, totalBytes: 536870912 },
      };
    };
    const result = await probe.call('runStorageCleanup');
    assert.equal(result.reclaimedBytes, 1048576);
    assert.match(confirmMessage, /^Clean up old logs, captures, recordings, backups and temporary files now\?/);
    assert.deepEqual(calls.map((call) => call.url), ['/api/storage/cleanup']);
    assert.equal(calls[0].options.method, 'POST');
    assert.equal(probe.element('storage-status').textContent,
      'Cleaned up 2 items and reclaimed 1.00 MB.');
    assert.equal(probe.element('storage-status').classList.contains('ok'), true);
    assert.equal(probe.element('storage-usage-summary').textContent.includes('512.0 MB'), true);
    assert.equal(probe.element('storage-cleanup-btn').disabled, false);
  } finally {
    probe.cleanup();
  }
});
