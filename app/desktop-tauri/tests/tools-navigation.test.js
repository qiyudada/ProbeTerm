const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function memoryStorage(initial = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem(key) { return values.has(key) ? values.get(key) : null; },
    setItem(key, value) { values.set(key, String(value)); },
    removeItem(key) { values.delete(key); },
  };
}

function fakeDrawer(initialClass = '') {
  const classes = new Set(initialClass ? [initialClass] : []);
  return {
    classes,
    classList: {
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
      contains(name) { return classes.has(name); },
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
  };
}

function fakeRailButton(action) {
  const classes = new Set();
  return {
    action,
    classes,
    getAttribute(name) { return name === 'data-rail-action' ? action : null; },
    classList: {
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
      contains(name) { return classes.has(name); },
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
    addEventListener(event, handler) { if (event === 'click') this.click = handler; },
  };
}

function harness({ storage = memoryStorage() } = {}) {
  const drawer = fakeDrawer('hidden');
  const railButtons = ['home', 'terminal', 'tools', 'iperf', 'sms-pdu', 'file-xfer', 'usb-tree'].map(fakeRailButton);
  const probe = bootRenderer({
    localStorage: storage,
    elements: {
      'tools-drawer': () => drawer,
    },
    querySelectorAll: { '[data-rail-action]': () => railButtons },
  });
  return { probe, drawer, railButtons, storage };
}

test('Tools shows the picker beside the last tool', async () => {
  const { probe, drawer, railButtons, storage } = harness();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    // With no remembered tool, the first visit still needs the picker.
    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.activeTab'), 'home');
    assert.equal(drawer.classes.has('hidden'), false, 'the first visit opens the tool picker');

    // Choosing a tool changes the workspace and leaves the picker available.
    await probe.call('runRailAction', 'iperf');
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.equal(drawer.classes.has('hidden'), false, 'the tool picker stays beside the tool');
    assert.equal(probe.read('state.lastTool'), 'iperf');
    assert.equal(storage.getItem('probex.tools.last'), 'iperf');

    // Leaving closes the picker. Clicking Tools brings both pieces back: the
    // picker on the left and iPerf3 in the workspace.
    await probe.call('runRailAction', 'terminal');
    assert.equal(drawer.classes.has('hidden'), true, 'switching to Terminal closes the tool picker');
    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.activeTab'), 'iperf', 'Tools must restore the last tool');
    assert.equal(drawer.classes.has('hidden'), false, 'Tools must also keep the picker visible');

    // Clicking Tools again folds the picker while the workspace stays put.
    await probe.call('runRailAction', 'tools');
    assert.equal(drawer.classes.has('hidden'), true);
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.ok(railButtons.find((button) => button.action === 'tools').classes.has('is-active'),
      'the Tools rail light still follows the active tool');

    // Reopening the drawer is the way back to the card list.
    await probe.call('runRailAction', 'tools');
    assert.equal(drawer.classes.has('hidden'), false);
    assert.equal(probe.read('state.activeTab'), 'iperf');

    // Picking another card updates the remembered destination.
    await probe.call('runRailAction', 'sms-pdu');
    assert.equal(probe.read('state.activeTab'), 'sms-pdu');
    assert.equal(drawer.classes.has('hidden'), false);
    assert.equal(probe.read('state.lastTool'), 'sms-pdu');
    assert.equal(storage.getItem('probex.tools.last'), 'sms-pdu');
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('a direct tool route leaves the picker closed until Tools is clicked', async () => {
  const { probe, drawer } = harness();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    await probe.call('setActiveTab', 'iperf');
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.equal(drawer.classes.has('hidden'), true,
      'opening a tool directly must not open the toolkit picker');

    // Opening the sidebar remains the explicit action that shows the picker.
    await probe.call('runRailAction', 'tools');
    assert.equal(drawer.classes.has('hidden'), false);
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('the remembered tool is restored on the next app start', async () => {
  const storage = memoryStorage({ 'probex.tools.last': 'sms-pdu' });
  const { probe, drawer } = harness({ storage });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(probe.read('state.lastTool'), 'sms-pdu');

    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.activeTab'), 'sms-pdu');
    assert.equal(drawer.classes.has('hidden'), false);
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});
