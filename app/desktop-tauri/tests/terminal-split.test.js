const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

// Five open sessions, each with a terminal whose slot records what the layout
// does to it, and serial-a active in the single view.
async function bootWithSessions() {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.read(`
    globalThis.fakeEntry = (key) => {
      const classes = new Set();
      const slot = {
        style: { display: 'none' },
        classList: {
          toggle(name, on) { if (on) classes.add(name); else classes.delete(name); },
          contains: (name) => classes.has(name),
          add: (name) => classes.add(name),
          remove: (name) => classes.delete(name),
        },
        remove() {},
        appendChild() {},
        addEventListener() {},
        querySelector() { return null; },
      };
      return { key, slot, text: '', xterm: { focus() {}, write() {}, writeln() {} }, xtermFit: null };
    };
    terminalMap.clear();
    for (const id of ['', 'serial-a', 'serial-b', 'serial-c', 'serial-d', 'serial-e']) terminalMap.set(id, fakeEntry(id));
    state.sessionsCache = ['a', 'b', 'c', 'd', 'e'].map((s, i) => ({
      sessionId: 'serial-' + s, type: 'serial', port: '/dev/ttyUSB' + i, baudrate: 115200, state: 'connected',
    }));
    state.terminalSplit = { enabled: false, orientation: 'row', panes: [], sizes: [] };
    state.sessionId = 'serial-a';
    activateSessionTerminal('serial-a');
  `);
  return probe;
}

function visibleSlots(probe) {
  return JSON.parse(probe.read(`JSON.stringify([...terminalMap].filter(([, e]) => e.slot.style.display !== 'none').map(([k]) => k))`));
}

// The renderer runs in its own realm, so its arrays are copied out as JSON.
function panes(probe) {
  return JSON.parse(probe.read('JSON.stringify(state.terminalSplit.panes)'));
}

test('splitting shows the active session beside the next open one and closing it restores one terminal', async () => {
  const probe = await bootWithSessions();
  try {
    assert.deepEqual(visibleSlots(probe), ['serial-a']);

    assert.equal(probe.call('setTerminalSplit', 'row'), true);
    assert.deepEqual(panes(probe), ['serial-a', 'serial-b']);
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-b']);
    assert.equal(probe.read(`terminalMap.get('serial-a').slot.style.order`), '0');
    assert.equal(probe.read(`terminalMap.get('serial-b').slot.style.order`), '2');
    assert.equal(probe.read(`terminalMap.get('serial-a').slot.classList.contains('is-split-active')`), true);

    probe.call('setTerminalSplit', 'column');
    assert.equal(probe.read('state.terminalSplit.orientation'), 'column');
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-b']);

    probe.call('setTerminalSplit', '');
    assert.equal(probe.read('state.terminalSplit.enabled'), false);
    assert.deepEqual(visibleSlots(probe), ['serial-a']);
    assert.equal(probe.read(`terminalMap.get('serial-b').slot.style.flex`), '');
  } finally {
    probe.cleanup();
  }
});

test('focusing the other pane activates it, and a session picked from the tabs replaces the focused pane', async () => {
  const probe = await bootWithSessions();
  try {
    probe.call('setTerminalSplit', 'row');

    probe.read(`state.sessionId = 'serial-b'; activateSessionTerminal('serial-b')`);
    assert.deepEqual(panes(probe), ['serial-a', 'serial-b']);
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-b']);
    assert.equal(probe.read(`terminalMap.get('serial-b').slot.classList.contains('is-split-active')`), true);
    assert.equal(probe.read(`terminalMap.get('serial-a').slot.classList.contains('is-split-active')`), false);

    probe.read(`state.sessionId = 'serial-c'; activateSessionTerminal('serial-c')`);
    assert.deepEqual(panes(probe), ['serial-a', 'serial-c']);
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-c']);
  } finally {
    probe.cleanup();
  }
});

test('closing a split pane session leaves a single terminal on screen', async () => {
  const probe = await bootWithSessions();
  try {
    probe.call('setTerminalSplit', 'row');
    probe.call('destroySessionTerminal', 'serial-b');
    assert.equal(probe.read('state.terminalSplit.enabled'), false);
    assert.deepEqual(visibleSlots(probe), ['serial-a']);
  } finally {
    probe.cleanup();
  }
});

test('split needs a second open session', async () => {
  const probe = await bootWithSessions();
  try {
    probe.read(`state.sessionsCache = state.sessionsCache.slice(0, 1)`);
    assert.equal(probe.call('addTerminalSplitPane'), false);
    assert.equal(probe.call('setTerminalSplit', 'row'), false);
    assert.equal(probe.read('state.terminalSplit.enabled'), false);
    assert.deepEqual(visibleSlots(probe), ['serial-a']);
  } finally {
    probe.cleanup();
  }
});

test('panes can be added up to four, and grid fills from the open sessions', async () => {
  const probe = await bootWithSessions();
  try {
    assert.equal(probe.call('addTerminalSplitPane'), true, 'adding a pane starts a split');
    assert.equal(probe.call('addTerminalSplitPane'), true);
    assert.deepEqual(panes(probe), ['serial-a', 'serial-b', 'serial-c']);
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-b', 'serial-c']);
    assert.equal(probe.read(`terminalSplitHandles.filter((h) => h.style.display !== 'none').length`), 2,
      'a handle sits between each pair of neighbouring panes');

    probe.call('setTerminalSplit', 'grid');
    assert.deepEqual(panes(probe), ['serial-a', 'serial-b', 'serial-c', 'serial-d']);
    assert.equal(probe.read(`terminalSplitHandles.filter((h) => h.style.display !== 'none').length`), 0);
    assert.equal(probe.call('addTerminalSplitPane', 'serial-e'), false, 'a fifth pane is refused');
    assert.deepEqual(visibleSlots(probe), ['serial-a', 'serial-b', 'serial-c', 'serial-d']);
  } finally {
    probe.cleanup();
  }
});

test('a fresh grid split shows the active session and up to three more', async () => {
  const probe = await bootWithSessions();
  try {
    assert.equal(probe.call('setTerminalSplit', 'grid'), true);
    assert.deepEqual(panes(probe), ['serial-a', 'serial-b', 'serial-c', 'serial-d']);
  } finally {
    probe.cleanup();
  }
});

test('removing the focused pane hands focus to a remaining pane and keeps the others on screen', async () => {
  const probe = await bootWithSessions();
  try {
    probe.call('setTerminalSplit', 'grid');
    probe.sandbox.selectSessionForView = (id) => {
      probe.read(`state.sessionId = ${JSON.stringify(id)}; activateSessionTerminal(${JSON.stringify(id)})`);
    };
    probe.call('removeTerminalSplitPane', 'serial-a');
    assert.deepEqual(panes(probe), ['serial-b', 'serial-c', 'serial-d']);
    assert.equal(probe.read('state.activeTerminalKey'), 'serial-b');
    assert.deepEqual(visibleSlots(probe), ['serial-b', 'serial-c', 'serial-d']);
  } finally {
    probe.cleanup();
  }
});

test('disconnecting the active pane keeps the other ports split and makes one of them active', async () => {
  const probe = await bootWithSessions();
  try {
    probe.call('setTerminalSplit', 'grid');
    const successor = probe.call('destroySessionTerminal', 'serial-a');
    assert.equal(successor, 'serial-b');
    assert.equal(probe.read('state.sessionId'), 'serial-b');
    assert.equal(probe.read('state.terminalSplit.enabled'), true);
    assert.deepEqual(visibleSlots(probe), ['serial-b', 'serial-c', 'serial-d']);
  } finally {
    probe.cleanup();
  }
});
