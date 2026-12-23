const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function bootTerminalTabs() {
  const tabs = {
    innerHTML: '',
    addEventListener() {},
    contains() { return true; },
  };
  const probe = bootRenderer({
    elements: {
      'terminal-session-tabs': () => tabs,
    },
  });
  return { probe, tabs };
}

function bootTerminalTabsWithLayout({ scrollWidth, availableWidth }) {
  const actions = {
    getBoundingClientRect() {
      return { left: 100 + availableWidth + 6, right: 130 + availableWidth + 6, width: 30 };
    },
  };
  const context = {
    getBoundingClientRect() {
      return { left: 0, right: 1000, width: 1000 };
    },
  };
  const tabs = {
    innerHTML: '',
    scrollWidth,
    addEventListener() {},
    contains() { return true; },
    getBoundingClientRect() {
      return { left: 100, right: 300, width: 200 };
    },
    parentElement: {
      parentElement: context,
      querySelector(selector) {
        return selector === '.terminal-head-actions' ? actions : null;
      },
    },
  };
  const probe = bootRenderer({
    elements: {
      'terminal-session-tabs': () => tabs,
    },
  });
  return { probe, tabs };
}

function sessionTabs(html) {
  return html.match(/data-session-tab="[^"]+"/g) || [];
}

test('the terminal header stacks every open session when there are three or fewer', async () => {
  const { probe, tabs } = bootTerminalTabs();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'serial-b';
      state.sessionsCache = [
        { sessionId: 'serial-a', type: 'serial', port: '/dev/ttyUSB0', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-b', type: 'serial', port: '/dev/ttyUSB1', baudrate: 921600, state: 'connected' },
      ];
    `);
    probe.call('updateTerminalSessionBadge');

    assert.equal(sessionTabs(tabs.innerHTML).length, 2);
    assert.match(tabs.innerHTML, /ttyUSB0 @ 115200/);
    assert.match(tabs.innerHTML, /ttyUSB1 @ 921600/);
    assert.match(tabs.innerHTML, /data-session-tab="serial-b" role="tab"[^>]*aria-selected="true"/);
    assert.doesNotMatch(tabs.innerHTML, /data-session-overflow/);
  } finally {
    probe.cleanup();
  }
});

test('open port pills all fold away when the header cannot fit them', async () => {
  const { probe, tabs } = bootTerminalTabsWithLayout({ scrollWidth: 360, availableWidth: 300 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'serial-b';
      state.sessionsCache = [
        { sessionId: 'serial-a', type: 'serial', port: '/dev/ttyUSB0', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-b', type: 'serial', port: '/dev/ttyUSB1', baudrate: 921600, state: 'connected' },
      ];
    `);
    probe.call('updateTerminalSessionBadge');

    assert.equal(sessionTabs(tabs.innerHTML).length, 0, 'no individual port pill should remain clipped in the header');
    assert.match(tabs.innerHTML, /data-session-overflow-all/);
    assert.match(tabs.innerHTML, /terminal-session-all-count">2</);
    assert.match(tabs.innerHTML, /All sessions/);
  } finally {
    probe.cleanup();
  }
});

test('open port pills stay expanded while they still fit', async () => {
  const { probe, tabs } = bootTerminalTabsWithLayout({ scrollWidth: 280, availableWidth: 300 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'serial-b';
      state.sessionsCache = [
        { sessionId: 'serial-a', type: 'serial', port: '/dev/ttyUSB0', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-b', type: 'serial', port: '/dev/ttyUSB1', baudrate: 921600, state: 'connected' },
      ];
    `);
    probe.call('updateTerminalSessionBadge');

    assert.equal(sessionTabs(tabs.innerHTML).length, 2);
    assert.doesNotMatch(tabs.innerHTML, /data-session-overflow-all/);
  } finally {
    probe.cleanup();
  }
});

test('a fourth open session folds the remainder into +N and keeps the active tab visible', async () => {
  const { probe, tabs } = bootTerminalTabs();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'serial-e';
      state.sessionsCache = [
        { sessionId: 'serial-a', type: 'serial', port: '/dev/ttyUSB0', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-b', type: 'serial', port: '/dev/ttyUSB1', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-c', type: 'serial', port: '/dev/ttyUSB2', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-d', type: 'serial', port: '/dev/ttyUSB3', baudrate: 115200, state: 'connected' },
        { sessionId: 'serial-e', type: 'serial', port: '/dev/ttyUSB4', baudrate: 115200, state: 'connected' },
      ];
    `);
    probe.call('updateTerminalSessionBadge');

    assert.equal(sessionTabs(tabs.innerHTML).length, 3);
    assert.match(tabs.innerHTML, /data-session-tab="serial-e" role="tab"[^>]*aria-selected="true"/,
      'the active terminal must stay in the visible strip after overflowing');
    assert.doesNotMatch(tabs.innerHTML, /data-session-tab="serial-c"/);
    assert.doesNotMatch(tabs.innerHTML, /data-session-tab="serial-d"/);
    assert.match(tabs.innerHTML, /data-session-overflow[^>]*>\s*\+2\s*<svg/);
  } finally {
    probe.cleanup();
  }
});

test('the terminal header returns to a single no-session pill when all sessions close', async () => {
  const { probe, tabs } = bootTerminalTabs();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read('state.sessionId = ""; state.sessionsCache = []');
    probe.call('updateTerminalSessionBadge');
    assert.match(tabs.innerHTML, /terminal-session-badge no-session/);
    assert.match(tabs.innerHTML, /No session/);
    assert.equal(sessionTabs(tabs.innerHTML).length, 0);
  } finally {
    probe.cleanup();
  }
});

test('a second SSH instance at its login prompt gets its own tagged, active tab beside connected ones', async () => {
  const { probe, tabs } = bootTerminalTabs();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'ssh_aaaaaa';
      state.sessionsCache = [
        { sessionId: 'ssh_aaaaaa', type: 'ssh', host: '10.0.0.1', port: '10.0.0.1:22', state: 'connected' },
        { sessionId: 'ssh_bbbbbb', type: 'ssh', host: '10.0.0.1', port: '10.0.0.1:22', state: 'connected' },
        { sessionId: 'ssh_cccccc', type: 'ssh', host: '10.0.0.1', port: '10.0.0.1:22', state: 'connected' },
      ];
    `);
    probe.call('adoptOpenedSession', {
      sessionId: 'ssh_dddddd', type: 'ssh', host: '10.0.0.1', port: '10.0.0.1:22', state: 'connecting',
    });

    assert.equal(probe.read('state.sessionId'), 'ssh_dddddd');
    assert.equal(sessionTabs(tabs.innerHTML).length, 3);
    assert.match(tabs.innerHTML,
      /data-session-tab="ssh_dddddd" role="tab"[^>]*aria-selected="true"[\s\S]*?10\.0\.0\.1:22 connecting<\/span><span class="terminal-session-instance">#dddddd</,
      'the new instance is the visible active tab, still connecting, and tellable from its twins');
    assert.match(tabs.innerHTML, /terminal-session-instance">#aaaaaa</);
    assert.match(tabs.innerHTML, /data-session-overflow[^>]*>\s*\+1\s*<svg/);
  } finally {
    probe.cleanup();
  }
});

test('only dead sessions are collapsed per endpoint; every live instance is kept', async () => {
  const { probe } = bootTerminalTabs();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const kept = probe.call('deduplicateSessions', [
      { sessionId: 'ssh_1', port: 'h:22', state: 'connected' },
      { sessionId: 'ssh_2', port: 'h:22', state: 'connecting' },
      { sessionId: 'ssh_3', port: 'h:22', state: 'closed' },
      { sessionId: 'sess_1', port: '/dev/ttyUSB0', state: 'failed' },
      { sessionId: 'sess_2', port: '/dev/ttyUSB0', state: 'closed' },
    ]).map((session) => session.sessionId);
    assert.deepEqual(Array.from(kept), ['ssh_1', 'ssh_2', 'sess_2']);
  } finally {
    probe.cleanup();
  }
});

test('clicking a terminal pill selects that session in Session Controls', async () => {
  const handlers = {};
  const tabs = {
    innerHTML: '',
    addEventListener(event, handler) { handlers[event] = handler; },
    contains() { return true; },
  };
  const classes = new Map([
    ['serial-a', new Set(['is-active'])],
    ['serial-b', new Set()],
  ]);
  const cards = {
    innerHTML: '',
    addEventListener() {},
    querySelectorAll(selector) {
      if (selector !== '.device-card') return [];
      return Array.from(classes, ([sid, set]) => ({
        getAttribute(name) { return name === 'data-device-sid' ? sid : ''; },
        classList: {
          toggle(name, enabled) { enabled ? set.add(name) : set.delete(name); },
        },
      }));
    },
  };
  const probe = bootRenderer({
    elements: {
      'terminal-session-tabs': () => tabs,
      'session-ctrl-cards': () => cards,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.sessionId = 'serial-a';
      state.activeTerminalKey = 'serial-a';
      state.activeTab = 'terminal';
      state.sessionsCache = [
        { sessionId: 'serial-a', type: 'serial', port: 'COM229', baudrate: 921600, state: 'connected' },
        { sessionId: 'serial-b', type: 'serial', port: 'COM299', baudrate: 921600, state: 'connected' },
      ];
      terminalMap.set('serial-a', { xterm: { focus() {} }, slot: { style: {} }, text: '' });
      terminalMap.set('serial-b', { xterm: { focus() {} }, slot: { style: {} }, text: '' });
      xterm = terminalMap.get('serial-a').xterm;
      activateSessionTerminal = (sessionId) => {
        state.activeTerminalKey = sessionId;
        xterm = terminalMap.get(sessionId).xterm;
      };
    `);

    handlers.click({
      target: {
        closest(selector) {
          return selector === '[data-session-tab]'
            ? { getAttribute: () => 'serial-b' }
            : null;
        },
      },
    });

    assert.equal(probe.read('state.sessionId'), 'serial-b');
    assert.equal(classes.get('serial-a').has('is-active'), false);
    assert.equal(classes.get('serial-b').has('is-active'), true);
    assert.match(cards.innerHTML, /class="device-card is-active" data-device-sid="serial-b"/);
  } finally {
    probe.cleanup();
  }
});
