const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer');

function fakeElement({ hidden = false } = {}) {
  const classes = new Set(hidden ? ['hidden'] : []);
  return {
    textContent: '',
    disabled: false,
    addEventListener() {},
    classList: {
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
      toggle(name, force) {
        if (force === undefined ? !classes.has(name) : force) classes.add(name);
        else classes.delete(name);
        return classes.has(name);
      },
      contains(name) { return classes.has(name); },
    },
  };
}

function fakeStorage() {
  const values = new Map();
  return {
    getItem(key) { return values.has(key) ? values.get(key) : null; },
    setItem(key, value) { values.set(key, String(value)); },
    removeItem(key) { values.delete(key); },
  };
}

function updateProbe() {
  const initiallyHidden = new Set([
    'about-update-install', 'about-update-open',
    'update-notice', 'update-notice-install',
  ]);
  const elements = Object.fromEntries([
    'about-update-status', 'about-update-check', 'about-update-install', 'about-update-open',
    'update-notice', 'update-notice-title', 'update-notice-text',
    'update-notice-install', 'update-notice-open', 'update-notice-dismiss',
  ].map((id) => [id, () => fakeElement({ hidden: initiallyHidden.has(id) })]));
  const storage = fakeStorage();
  const probe = bootRenderer({ elements, localStorage: storage });
  return { probe, storage };
}

test('a manual update check reports and displays a newer release', async () => {
  const { probe } = updateProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.probexDesktop.checkForUpdates = async () => ({
      currentVersion: '0.5.3',
      latestVersion: '0.6.0',
      available: true,
      releaseUrl: 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0',
      title: 'ProbeTerm v0.6.0',
    });
    const result = await probe.call('checkForUpdates', { manual: true });
    assert.equal(result.latestVersion, '0.6.0');
    assert.equal(probe.read("state.update.info.latestVersion"), '0.6.0');
    assert.equal(probe.element('about-update-status').textContent,
      'ProbeTerm v0.6.0 is available. You are using v0.5.3.');
    assert.equal(probe.element('update-notice').classList.contains('hidden'), false);
    assert.equal(probe.element('update-notice-text').textContent,
      'ProbeTerm v0.6.0 is available. You are using v0.5.3.');
  } finally {
    probe.cleanup();
  }
});

test('Later suppresses only the release that was dismissed', async () => {
  const { probe, storage } = updateProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.probexDesktop.checkForUpdates = async () => ({
      currentVersion: '0.5.3',
      latestVersion: '0.6.0',
      available: true,
      releaseUrl: 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0',
    });
    await probe.call('checkForUpdates');
    probe.call('dismissUpdateNotice');
    assert.equal(storage.getItem('probex.update.dismissedVersion'), '0.6.0');
    assert.equal(probe.element('update-notice').classList.contains('hidden'), true);

    probe.sandbox.probexDesktop.checkForUpdates = async () => ({
      currentVersion: '0.5.3',
      latestVersion: '0.7.0',
      available: true,
      releaseUrl: 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.7.0',
    });
    await probe.call('checkForUpdates');
    assert.equal(probe.element('update-notice').classList.contains('hidden'), false);
  } finally {
    probe.cleanup();
  }
});

test('an offline manual check keeps the error in About', async () => {
  const { probe } = updateProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.probexDesktop.checkForUpdates = async () => {
      throw new Error('network offline');
    };
    const result = await probe.call('checkForUpdates', { manual: true });
    assert.equal(result, null);
    assert.equal(probe.element('about-update-status').textContent,
      'Could not check for updates: network offline');
    assert.equal(probe.element('about-update-check').textContent, 'Try again');
  } finally {
    probe.cleanup();
  }
});


test('a signed update reports progress and uses the in-app installer', async () => {
  const { probe } = updateProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    let confirmMessage = '';
    probe.sandbox.confirm = (message) => { confirmMessage = message; return true; };
    probe.sandbox.probexDesktop.checkForAppUpdate = async () => ({
      currentVersion: '0.5.6',
      latestVersion: '0.6.0',
      available: true,
      installable: true,
      releaseUrl: 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0',
    });
    probe.sandbox.probexDesktop.installAppUpdate = async (onProgress) => {
      onProgress({ phase: 'downloading', downloaded: 40, contentLength: 100 });
      onProgress({ phase: 'installing', downloaded: 100, contentLength: 100 });
      return { installed: true, version: '0.6.0' };
    };

    await probe.call('checkForUpdates', { manual: true });
    assert.equal(probe.element('update-notice-install').classList.contains('hidden'), false);
    const installed = await probe.call('installUpdate');
    assert.equal(installed, true);
    assert.match(confirmMessage,
      /^Install ProbeTerm v0\.6\.0 now\? Open sessions and recordings will stop/);
    assert.equal(probe.read('state.update.phase'), 'installed');
    assert.equal(probe.element('update-notice-text').textContent,
      'ProbeTerm v0.6.0 was installed. Restarting…');
    assert.equal(probe.element('about-update-status').textContent,
      'ProbeTerm v0.6.0 was installed. Restarting…');
  } finally {
    probe.cleanup();
  }
});

test('the signed updater falls back to a release notification when its manifest is unavailable', async () => {
  const { probe } = updateProbe();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    let releaseChecks = 0;
    probe.sandbox.probexDesktop.checkForAppUpdate = async () => {
      throw new Error('manifest unavailable');
    };
    probe.sandbox.probexDesktop.checkForUpdates = async () => {
      releaseChecks += 1;
      return {
        currentVersion: '0.5.6',
        latestVersion: '0.6.0',
        available: true,
        releaseUrl: 'https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0',
      };
    };
    await probe.call('checkForUpdates', { manual: true });
    assert.equal(releaseChecks, 1);
    assert.equal(probe.read("state.update.info.installable"), false);
    assert.equal(probe.element('update-notice-install').classList.contains('hidden'), true);
    assert.equal(probe.element('update-notice-open').classList.contains('hidden'), false);
  } finally {
    probe.cleanup();
  }
});
