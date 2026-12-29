const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function classList() {
  const values = new Set();
  return {
    add: (name) => values.add(name),
    remove: (name) => values.delete(name),
    toggle(name, force) {
      if (force === undefined ? !values.has(name) : force) values.add(name);
      else values.delete(name);
    },
    contains: (name) => values.has(name),
  };
}

function style() {
  return { setProperty() {}, removeProperty() {}, getPropertyValue() { return ''; } };
}

test('the assistant panel folds the sidebar when the workspace becomes too narrow', async () => {
  let width = 300;
  const appShell = { classList: classList(), style: style() };
  const workspace = {
    classList: classList(),
    style: style(),
    dataset: {},
    getBoundingClientRect: () => ({ width }),
  };
  const probe = bootRenderer({ querySelector: {
    '.app-shell': () => appShell,
    '.workspace': () => workspace,
  } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(probe.failures, []);

    probe.read('state.aiPanelCollapsed = false; state.sidebarCollapsed = false;');
    assert.equal(probe.call('fitAssistantPanelToViewport'), true);
    assert.equal(probe.read('state.sidebarCollapsed'), true);
    assert.equal(appShell.classList.contains('sidebar-collapsed'), true);

    width = 700;
    probe.read('state.sidebarCollapsed = false;');
    assert.equal(probe.call('fitAssistantPanelToViewport'), false);
    assert.equal(probe.read('state.sidebarCollapsed'), false);

    width = 120;
    probe.read('state.aiPanelCollapsed = true; state.sidebarCollapsed = false;');
    assert.equal(probe.call('fitAssistantPanelToViewport'), false, 'a closed panel never folds the sidebar');
  } finally {
    probe.cleanup();
  }
});
