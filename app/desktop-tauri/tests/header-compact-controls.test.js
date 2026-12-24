const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const { bootRenderer, appRoot } = require('./helpers/boot-renderer.js');

function control(initialClasses = []) {
  const handlers = new Map();
  const classes = new Set(initialClasses);
  const attributes = {};
  const item = {
    handlers,
    classes,
    stopped: 0,
    textContent: '',
    title: '',
    classList: {
      add(...names) { names.forEach((name) => classes.add(name)); },
      remove(...names) { names.forEach((name) => classes.delete(name)); },
      toggle(name, force) {
        if (force === false) { classes.delete(name); return false; }
        if (force === true) { classes.add(name); return true; }
        if (classes.has(name)) { classes.delete(name); return false; }
        classes.add(name); return true;
      },
      contains(name) { return classes.has(name); },
    },
    setAttribute(name, value) { attributes[name] = String(value); },
    getAttribute(name) { return name in attributes ? attributes[name] : null; },
    addEventListener(event, handler) { handlers.set(event, handler); },
    click() {
      const handler = handlers.get('click');
      if (handler) {
        handler({
          preventDefault() {},
          stopPropagation() { item.stopped += 1; },
        });
      }
    },
  };
  return item;
}

function settle() {
  return new Promise((resolve) => setTimeout(resolve, 60));
}

test('compact header menu items run the same toggles as the folded toolbar buttons', async () => {
  const overflow = control(['hidden']);
  const toggleTimestamps = control();
  const toggleLogShield = control();
  const toggleDecode = control();
  const timestampButton = control();
  const shieldButton = control();
  const decodeButton = control();
  const shieldCount = control();
  const compactShieldCount = control();
  const probe = bootRenderer({
    elements: {
      'header-overflow-menu': () => overflow,
      'header-toggle-timestamps': () => toggleTimestamps,
      'header-toggle-log-shield': () => toggleLogShield,
      'header-toggle-decode': () => toggleDecode,
      'terminal-timestamp-toggle': () => timestampButton,
      'terminal-log-shield-toggle': () => shieldButton,
      'terminal-log-shield-count': () => shieldCount,
      'header-log-shield-compact-count': () => compactShieldCount,
      'decode-toggle': () => decodeButton,
    },
  });
  try {
    await settle();
    assert.deepEqual(probe.failures, []);

    overflow.classList.remove('hidden');
    toggleTimestamps.click();
    assert.equal(probe.read('state.terminalTimestamps'), true);
    assert.equal(toggleTimestamps.getAttribute('aria-checked'), 'true');
    assert.equal(overflow.classList.contains('hidden'), true,
      'using a compact item must close the overflow menu');

    overflow.classList.remove('hidden');
    toggleLogShield.click();
    assert.equal(probe.read('state.terminalLogShield'), false);
    assert.equal(toggleLogShield.getAttribute('aria-checked'), 'false');
    assert.equal(overflow.classList.contains('hidden'), true);

    overflow.classList.remove('hidden');
    toggleDecode.click();
    assert.equal(probe.read('state.decodeEnabled'), true);
    assert.equal(toggleDecode.getAttribute('aria-checked'), 'true');
    assert.equal(overflow.classList.contains('hidden'), true);
  } finally {
    probe.cleanup();
  }
});

test('the compact menu keeps split and agent reachable after their row buttons fold', async () => {
  const overflow = control(['hidden']);
  const moreButton = control();
  const splitItem = control();
  const agentItem = control();
  const splitAnchors = [];
  const agentModes = [];
  const probe = bootRenderer({
    elements: {
      'header-overflow-menu': () => overflow,
      'header-more-btn': () => moreButton,
      'header-split-terminal': () => splitItem,
      'header-launch-agent-menu': () => agentItem,
    },
  });
  try {
    await settle();
    assert.deepEqual(probe.failures, []);
    probe.read('state.sessionId = ""; state.sessionsCache = [];');
    probe.sandbox.showTerminalSplitMenu = (trigger) => { splitAnchors.push(trigger); };
    probe.sandbox.openNewSessionModal = (mode) => { agentModes.push(mode); return Promise.resolve(); };

    overflow.classList.remove('hidden');
    splitItem.click();
    assert.deepEqual(splitAnchors, [moreButton]);
    assert.equal(overflow.classList.contains('hidden'), true);
    assert.equal(splitItem.stopped, 1,
      'the split submenu click must not bubble to the document click closer');

    overflow.classList.remove('hidden');
    agentItem.click();
    assert.deepEqual(agentModes, ['agent']);
    assert.equal(overflow.classList.contains('hidden'), true);
  } finally {
    probe.cleanup();
  }
});

test('the overflow menu ships the compact replacements for the narrow terminal header', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  for (const id of [
    'header-toggle-timestamps',
    'header-toggle-log-shield',
    'header-toggle-decode',
    'header-split-terminal',
    'header-launch-agent-menu',
  ]) {
    assert.match(html, new RegExp(`id="${id}"[^>]*class="[^"]*header-compact-menu-item`));
  }
});
