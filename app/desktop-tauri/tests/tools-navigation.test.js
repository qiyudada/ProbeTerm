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

function fakeButton() {
  const classes = new Set();
  return {
    classes,
    handlers: {},
    classList: {
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
      contains(name) { return classes.has(name); },
      toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
    },
    addEventListener(event, handler) { this.handlers[event] = handler; },
  };
}

function harness({ storage = memoryStorage() } = {}) {
  const drawer = fakeDrawer('hidden');
  const back = fakeButton();
  const railButtons = ['home', 'terminal', 'tools', 'iperf', 'sms-pdu', 'file-xfer', 'usb-tree'].map(fakeRailButton);
  const probe = bootRenderer({
    localStorage: storage,
    elements: {
      'tools-drawer': () => drawer,
      'toolset-back-btn': () => back,
    },
    querySelectorAll: { '[data-rail-action]': () => railButtons },
  });
  return { probe, drawer, back, railButtons, storage };
}

test('Tools shows the picker beside the last tool', async () => {
  const { probe, drawer, back, railButtons, storage } = harness();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    // With no remembered tool, the first visit still needs the picker.
    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.activeTab'), 'home');
    assert.equal(back.classes.has('hidden'), true,
      'the All tools button stays out of the Home header');
    assert.equal(probe.read('state.toolsetBackVisible'), false,
      'there is no tool workspace to return from yet');
    assert.equal(drawer.classes.has('hidden'), false, 'the first visit opens the tool picker');

    // Choosing a tool changes the workspace and leaves the picker available.
    await probe.call('runRailAction', 'iperf');
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.equal(back.classes.has('hidden'), false,
      'the All tools button appears beside the selected tool');
    assert.equal(probe.read('state.toolsetBackVisible'), true,
      'a tool picked from the tools drawer keeps the in-view button available');
    assert.equal(drawer.classes.has('hidden'), false, 'the tool picker stays beside the tool');
    assert.equal(probe.read('state.lastTool'), 'iperf');
    assert.equal(storage.getItem('probex.tools.last'), 'iperf');

    // Leaving closes the picker. Clicking Tools brings both pieces back: the
    // picker on the left and iPerf3 in the workspace.
    await probe.call('runRailAction', 'terminal');
    assert.equal(drawer.classes.has('hidden'), true, 'switching to Terminal closes the tool picker');
    assert.equal(back.classes.has('hidden'), true,
      'the All tools button is removed from the Terminal header');
    assert.equal(probe.read('state.toolsetBackVisible'), false,
      'leaving the tool workspace resets the in-view button');
    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.activeTab'), 'iperf', 'Tools must restore the last tool');
    assert.equal(probe.read('state.toolsetBackVisible'), true);
    assert.equal(drawer.classes.has('hidden'), false, 'Tools must also keep the picker visible');

    // Clicking Tools again folds the picker while the workspace stays put.
    await probe.call('runRailAction', 'tools');
    assert.equal(drawer.classes.has('hidden'), true);
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.equal(back.classes.has('hidden'), true,
      'closing the Tools drawer also hides the in-view button');
    assert.equal(probe.read('state.toolsetBackVisible'), false,
      'closing the Tools drawer also hides the in-view button');

    // Reopening the drawer brings the button back in the active tool header.
    await probe.call('runRailAction', 'tools');
    assert.equal(drawer.classes.has('hidden'), false);
    assert.equal(probe.read('state.toolsetBackVisible'), true);
    assert.equal(back.classes.has('hidden'), false);

    // The in-view button is another explicit route to the picker.
    assert.equal(typeof back.handlers.click, 'function', 'All tools was never bound');
    back.handlers.click();
    assert.equal(drawer.classes.has('hidden'), false, 'All tools opens the picker');
    assert.equal(probe.read('state.activeTab'), 'iperf', 'opening the picker leaves the tool on screen');
    assert.ok(railButtons.find((button) => button.action === 'tools').classes.has('is-active'),
      'the Tools rail light follows the open picker');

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

test('All tools stays hidden when a tool is opened outside the sidebar', async () => {
  const { probe, drawer, back } = harness();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    await probe.call('setActiveTab', 'iperf');
    assert.equal(probe.read('state.activeTab'), 'iperf');
    assert.equal(probe.read('state.toolsetBackVisible'), false,
      'a direct tool route must not show a way back to the picker');
    assert.equal(back.classes.has('hidden'), true);
    assert.equal(drawer.classes.has('hidden'), true);

    // Opening the sidebar remains the explicit action that enables the button.
    await probe.call('runRailAction', 'tools');
    assert.equal(probe.read('state.toolsetBackVisible'), true);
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
