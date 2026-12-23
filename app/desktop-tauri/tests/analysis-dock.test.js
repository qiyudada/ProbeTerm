const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

test('the dock summary keeps Tab status without redundant Detail or Mode fields', () => {
  const summary = { innerHTML: '' };
  const probe = bootRenderer({
    elements: { 'analysis-summary': () => summary },
  });
  try {
    probe.call('updateSummary', 'Tab', 'terminal', 'No active session');
    assert.match(summary.innerHTML, /Tab/);
    assert.match(summary.innerHTML, /terminal/);
    assert.doesNotMatch(summary.innerHTML, /Detail|Mode|No active session/);
    assert.equal((summary.innerHTML.match(/class="summary-row"/g) || []).length, 1);
  } finally { probe.cleanup(); }
});

/**
 * The Analysis dock is a workspace grid row, not a mode, so its state lives in
 * `state.analysisDock` and every visible consequence of it is chrome:
 * two workspace classes, a custom property, two `hidden` attributes, the rail's
 * third light and the header item's label. These tests drive the real renderer
 * functions against stubs that keep those pieces, because the failure mode here
 * is silent -- a dock whose state says "open" while the grid still has two rows
 * looks exactly like a feature that was never wired.
 */

/** A class set the dock's writers actually toggle, readable afterwards. */
function recordingClassList() {
  const names = new Set();
  return {
    values: names,
    add(...items) { items.forEach((name) => names.add(name)); },
    remove(...items) { items.forEach((name) => names.delete(name)); },
    contains: (name) => names.has(name),
    toggle(name, force) {
      if (force === false) { names.delete(name); return false; }
      names.add(name); return true;
    },
  };
}

/** One element, with the handlers it was given kept for the test to call. */
function fakeElement(extra = {}) {
  const handlers = {};
  return {
    handlers,
    classList: recordingClassList(),
    style: { setProperty(name, value) { this[name] = value; }, removeProperty(name) { delete this[name]; } },
    setAttribute(name, value) { this.attributes = { ...(this.attributes || {}), [name]: value }; },
    getAttribute(name) { return this.attributes?.[name] ?? null; },
    addEventListener(event, handler) { handlers[event] = handler; },
    focus() { this.focused = true; },
    select() { this.selected = true; },
    querySelector() { return { setAttribute: (name, value) => { handlers.icon = { name, value }; } }; },
    ...extra,
  };
}

/**
 * The workspace plus the dock's own controls. Everything else keeps the
 * harness's permissive stub, which is all a function that only reads one
 * element at a time needs.
 */
function dockFixture() {
  const workspace = fakeElement({
    dataset: {},
    getBoundingClientRect: () => ({ width: 1200, height: 900 }),
  });
  const dock = fakeElement({ hidden: true });
  const handle = fakeElement({ hidden: true });
  const maximize = fakeElement();
  const footerMarkers = fakeElement({ textContent: 'Markers 0', title: '' });
  const markerSetting = fakeElement({ checked: true });
  const headerToggle = fakeElement({ textContent: '' });
  const rail = ['sessions', 'terminal', 'explorer', 'analysis'].map((action) => {
    const button = fakeElement();
    button.action = action;
    button.getAttribute = (name) => (name === 'data-rail-action' ? action : null);
    return button;
  });
  const badgeMonitor = fakeElement({ textContent: '' });
  const badgeScan = fakeElement({ textContent: '' });
  return {
    workspace,
    dock,
    handle,
    maximize,
    footerMarkers,
    markerSetting,
    headerToggle,
    rail,
    badgeMonitor,
    badgeScan,
    elements: {
      'analysis-dock': () => dock,
      'analysis-dock-resize': () => handle,
      'analysis-dock-maximize': () => maximize,
      'analysis-dock-close': () => fakeElement(),
      'analysis-badge-markers': () => badgeMonitor,
      'analysis-badge-problems': () => badgeScan,
      'footer-markers': () => footerMarkers,
      'setting-terminal-markers-visible': () => markerSetting,
      'header-toggle-analysis': () => headerToggle,
    },
    querySelector: { '.workspace': () => workspace },
    querySelectorAll: { '[data-rail-action]': () => rail },
  };
}

const dockLit = (rail) => rail
  .filter((button) => button.classList.contains('is-dock-active'))
  .map((button) => button.action);

test('the dock height clamps to the profile range and to the workspace it shares', () => {
  const probe = bootRenderer();
  try {
    // The profile's own range: anything outside it is a bad profile value, not
    // an instruction to lay the panel out at 5000px.
    assert.equal(probe.call('clampAnalysisDockHeight', 'not-a-number'), 280);
    assert.equal(probe.call('clampAnalysisDockHeight', 10), 140);
    assert.equal(probe.call('clampAnalysisDockHeight', 5000), 900);
    assert.equal(probe.call('clampAnalysisDockHeight', 280.6), 281);

    // Ceiling: the mode above keeps ~150px, plus the fixed 30 + 5 rows and the
    // three 4px gaps between four tracks.
    assert.equal(probe.call('analysisDockCeiling', 1000), 803);
    // In a window too short for even the minimum, the minimum wins and CSS
    // scrolls the workspace rather than letting the dock vanish.
    assert.equal(probe.call('analysisDockCeiling', 200), 140);
    // Nothing measured yet (boot, or a hidden window) is not a zero-height one.
    assert.equal(probe.call('analysisDockCeiling', 0), 900);
    assert.equal(probe.call('analysisDockCeiling', undefined), 900);

    // Up is bigger: the handle is the dock's top edge.
    assert.equal(probe.call('resolveAnalysisDockHeight', 280, -40, 1000), 240);
    assert.equal(probe.call('resolveAnalysisDockHeight', 280, 40, 1000), 320);
    // A downward drag stops at the minimum...
    assert.equal(probe.call('resolveAnalysisDockHeight', 160, -100, 1000), 140);
    // The dock remains open at its visible floor, then snaps closed if the
    // pointer continues down past the sidebar-style close threshold.
    const atFloor = probe.call('resolveAnalysisDockResize', 280, -149, 1000);
    assert.equal(atFloor.closed, false);
    assert.equal(atFloor.height, 140);
    assert.equal(probe.call('resolveAnalysisDockResize', 280, -150, 1000).closed, true);
    // ...and an upward one at what the workspace can spare, not at 900.
    assert.equal(probe.call('resolveAnalysisDockHeight', 700, 300, 1000), 803);
    assert.equal(probe.call('resolveAnalysisDockHeight', 280, NaN, 1000), 280);
  } finally {
    probe.cleanup();
  }
});

test('opening and closing the dock moves the grid, the handle and the rail light together', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  const { workspace, dock, handle, maximize, headerToggle, rail } = fixture;
  try {
    // Let boot reach applyAppSettings so the assertions are about our calls,
    // not about the profile response landing underneath them.
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(dock.hidden, true, 'a fresh profile must not open the dock');
    assert.equal(workspace.classList.contains('is-dock-open'), false);

    probe.call('openAnalysisDock');
    assert.equal(dock.hidden, false);
    assert.equal(handle.hidden, false, 'the grab track must exist while the dock does');
    assert.equal(workspace.classList.contains('is-dock-open'), true,
      'the workspace needs its extra rows or the dock has nowhere to lay out');
    assert.equal(workspace.style['--analysis-dock-h'], '280px');
    assert.deepEqual(dockLit(rail), ['analysis'], 'the open dock lights its own dot');
    assert.equal(headerToggle.textContent, 'Hide Analysis Panel');
    // Home is what boot lands on; opening the dock must leave it there, which
    // is the assertion -- the dock is not a mode and moves no tab.
    assert.equal(probe.read('state.activeTab'), 'home', 'the dock is not a mode');

    // Maximized: the dock takes the workspace and the grab track steps out.
    probe.call('setAnalysisDockMaximized', true);
    assert.equal(workspace.classList.contains('is-dock-max'), true);
    assert.equal(handle.hidden, true, 'a maximized dock has no height to drag');
    assert.equal(maximize.attributes['aria-pressed'], 'true');

    // Closing clears maximized too, so reopening starts at the remembered
    // height rather than at full height with a hidden handle.
    probe.call('closeAnalysisDock', { persist: false });
    assert.equal(dock.hidden, true);
    assert.equal(handle.hidden, true);
    assert.equal(workspace.classList.contains('is-dock-open'), false);
    assert.equal(workspace.classList.contains('is-dock-max'), false);
    assert.equal(probe.read('state.analysisDock.maximized'), false);
    assert.deepEqual(dockLit(rail), []);
    assert.equal(headerToggle.textContent, 'Show Analysis Panel');

    probe.call('openAnalysisDock');
    assert.equal(probe.read('state.analysisDock.maximized'), false,
      'reopening must not restore the maximized layout the user closed');
  } finally {
    probe.cleanup();
  }
});

test('setActiveTab treats the old analysis and logs names as "open the dock"', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    // Every caller written before the dock -- the VS Code bridge, the palette,
    // the app menu -- still says setActiveTab('analysis'). Those calls have to
    // keep working without yanking the mode out from under the panel.
    probe.read("state.activeTab = 'usb-tree'");
    probe.call('setActiveTab', 'analysis');
    assert.equal(probe.read('state.analysisDock.open'), true);
    assert.equal(probe.read('state.activeTab'), 'usb-tree',
      'opening the dock must leave the workspace on the mode it was showing');

    probe.call('setActiveTab', 'iperf');
    assert.equal(probe.read('state.analysisDock.open'), true, 'the dock survives a mode switch');
    probe.call('setActiveTab', 'logs');
    assert.equal(probe.read('state.activeTab'), 'iperf', 'the logs alias is the dock too');
  } finally {
    probe.cleanup();
  }
});

test('the dock remembers its own settings without writing the profile it just read', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  let saves = 0;
  probe.sandbox.saveProfile = () => { saves += 1; return Promise.resolve(); };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    // Boot itself reads the profile and applies it. Echoing that back would be
    // a write on every launch, which is what the persist:false path prevents.
    assert.equal(saves, 0, 'applying server settings must not save them back');

    probe.call('applyAppSettings', { analysisPanelOpen: true, analysisPanelHeight: 500 });
    assert.equal(probe.read('state.analysisDock.open'), true);
    assert.equal(probe.read('state.analysisDock.height'), 500);
    assert.equal(saves, 0);

    // The renderer's copy is what saveProfile() sends.
    const settings = probe.call('readAppSettings');
    assert.equal(settings.analysisPanelOpen, true);
    assert.equal(settings.analysisPanelHeight, 500);

    // A user action does persist.
    probe.call('toggleAnalysisDock');
    assert.equal(probe.read('state.analysisDock.open'), false);
    assert.equal(saves, 1, 'closing the dock is a profile write');
  } finally {
    probe.cleanup();
  }
});

test('the resize handle answers the keyboard, because a separator is not draggable by keyboard', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  const { handle } = fixture;
  let saves = 0;
  probe.sandbox.saveProfile = () => { saves += 1; return Promise.resolve(); };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    assert.equal(handle.attributes.tabindex, '0', 'the handle must be focusable');
    const keydown = handle.handlers.keydown;
    assert.equal(typeof keydown, 'function', 'the handle was never bound');

    let prevented = false;
    const press = (key, shiftKey = false) => keydown({
      key, shiftKey, preventDefault() { prevented = true; },
    });

    press('ArrowUp');
    assert.equal(probe.read('state.analysisDock.height'), 296);
    assert.equal(prevented, true, 'an arrow key that resizes must not scroll the page');

    prevented = false;
    press('ArrowDown', true);
    assert.equal(probe.read('state.analysisDock.height'), 248, 'Shift takes the bigger step');
    assert.equal(saves, 2, 'a resize is a profile write');

    press('Enter');
    assert.equal(probe.read('state.analysisDock.maximized'), true, 'Enter maximizes');
    press('Enter');
    assert.equal(probe.read('state.analysisDock.maximized'), false);

    // Anything else belongs to the page, not to the handle.
    prevented = false;
    press('PageDown');
    assert.equal(prevented, false);
    assert.equal(probe.read('state.analysisDock.height'), 248);
  } finally {
    probe.cleanup();
  }
});

test('dragging the resize handle past the floor closes the dock and remembers its height', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  const { handle, dock } = fixture;
  let saves = 0;
  probe.sandbox.saveProfile = () => { saves += 1; return Promise.resolve(); };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    probe.read('state.analysisDock.height = 360');
    probe.call('applyAnalysisDockChrome');

    const dispatchDocumentEvent = (event, value) => {
      for (const handler of probe.documentHandlers.get(event) || []) { handler(value); }
    };

    handle.handlers.mousedown({
      button: 0,
      clientY: 100,
      preventDefault() {},
    });
    dispatchDocumentEvent('mousemove', { clientY: 320 });
    assert.equal(probe.read('state.analysisDock.height'), 140,
      'the dock stays visible at its minimum before the close threshold');
    assert.equal(dock.hidden, false);

    dispatchDocumentEvent('mousemove', { clientY: 330 });
    assert.equal(dock.hidden, false, 'the dock closes on release, not mid-drag');
    dispatchDocumentEvent('mouseup');

    assert.equal(probe.read('state.analysisDock.open'), false);
    assert.equal(dock.hidden, true);
    assert.equal(probe.read('state.analysisDock.height'), 360,
      'reopening restores the height from before the close drag');
    assert.equal(saves, 1, 'the close drag persists once');
  } finally {
    probe.cleanup();
  }
});

test('the status bar Markers item toggles the rail without opening Analysis or stopping monitoring', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  const { footerMarkers, dock } = fixture;
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(typeof footerMarkers.handlers.click, 'function', 'the Markers item was never bound');
    probe.read("state.activeConsoleTab = 'output'");
    probe.read('state.logMonitor.enabled = true');

    footerMarkers.handlers.click();
    assert.equal(dock.hidden, true);
    assert.equal(probe.read('state.activeConsoleTab'), 'output');
    assert.equal(probe.read('state.logMonitor.markersVisible'), false);
    assert.equal(probe.read('state.logMonitor.enabled'), true);
    assert.equal(footerMarkers.attributes['aria-pressed'], 'false');
    assert.equal(fixture.markerSetting.checked, false);
    assert.equal(probe.call('readAppSettings').terminalMarkersVisible, false);
    footerMarkers.handlers.click();
    assert.equal(probe.read('state.logMonitor.markersVisible'), true);
    assert.equal(footerMarkers.attributes['aria-pressed'], 'true');
    assert.equal(fixture.markerSetting.checked, true);
    fixture.markerSetting.checked = false;
    fixture.markerSetting.handlers.change();
    assert.equal(probe.read('state.logMonitor.markersVisible'), false);
    assert.equal(footerMarkers.attributes['aria-pressed'], 'false');
    assert.equal(probe.call('readAppSettings').terminalMarkersVisible, false);
    probe.call('applyAppSettings', { terminalMarkersVisible: false });
    assert.equal(probe.read('state.logMonitor.markersVisible'), false);
    assert.equal(footerMarkers.attributes['aria-pressed'], 'false');
    assert.equal(fixture.markerSetting.checked, false);
  } finally {
    probe.cleanup();
  }
});

test('the console keeps updating while the dock covers a mode it does not belong to', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  let renders = 0;
  probe.sandbox.scheduleConsoleRender = () => { renders += 1; };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    // Before the dock, this guard was `state.activeTab === 'analysis'`: a panel
    // over another mode would silently stop refreshing. The guard now asks the
    // dock and its active tab instead.
    probe.read("state.activeTab = 'usb-tree'");
    probe.call('openAnalysisDock');
    assert.equal(probe.read('state.activeConsoleTab'), 'output');

    renders = 0;
    probe.call('setTerminal', 'boot: line');
    assert.equal(renders, 0, 'raw output must not refresh application Events');
    probe.call('appendTerminal', '[app] connected');
    assert.equal(renders, 1, 'application notices refresh Events whatever mode is behind it');

    probe.call('setConsoleTab', 'monitor');
    renders = 0;
    probe.call('setTerminal', 'boot: line 2');
    assert.equal(renders, 0, 'the monitor view does not render the text console');

    probe.call('setConsoleTab', 'ai');
    probe.call('closeAnalysisDock', { persist: false });
    renders = 0;
    probe.call('setTerminal', 'boot: line 3');
    assert.equal(renders, 0, 'a closed dock does no work');
  } finally {
    probe.cleanup();
  }
});

test('Ctrl+F follows the focus: the console text, a detail view, or the terminal', async () => {
  const fixture = dockFixture();
  const consoleView = fakeElement({ focused: false });
  const eventsSearch = fakeElement({ value: '', focused: false });
  const findBar = fakeElement();
  findBar.classList.add('hidden');
  const findInput = fakeElement({ value: '', focused: false });
  const terminalPane = fakeElement();
  fixture.elements['analysis-console'] = () => consoleView;
  fixture.elements['events-search'] = () => eventsSearch;
  fixture.elements['find-bar'] = () => findBar;
  fixture.elements['find-input'] = () => findInput;
  const probe = bootRenderer(fixture);
  const { dock } = fixture;
  // Where the caret is, and whether that place is the dock. The renderer's
  // whole test for "the key came from inside the panel" is
  // analysisDock.contains(activeElement), so the fixture answers that question
  // directly instead of simulating a real containment walk.
  let caret = null;
  let caretInDock = false;
  dock.contains = (element) => caretInDock && element === caret;
  const putCaret = (element, { inDock = false } = {}) => {
    caret = element;
    caretInDock = inDock;
    probe.sandbox.document.activeElement = element;
  };
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    probe.call('setConsoleTab', 'output');
    assert.equal(probe.call('analysisConsoleShowsText'), true);

    // Events has its own search, independent of the terminal's find bar.
    putCaret(consoleView, { inDock: true });
    assert.equal(probe.call('runAppShortcut', 'find'), true);
    assert.equal(eventsSearch.focused, true);
    assert.equal(consoleView.focused, false);
    assert.equal(findBar.classList.contains('hidden'), true, 'the console is not the terminal');

    // Scan is a detail view: its <pre> is .hidden, so focus() there goes
    // nowhere. The key must still do something -- the old code called focus()
    // on the hidden console and reported success, which is how Ctrl+F became a
    // dead key on this tab.
    probe.call('setConsoleTab', 'scan');
    assert.equal(probe.call('analysisConsoleShowsText'), false);
    consoleView.focused = false;
    putCaret(consoleView, { inDock: true });
    assert.equal(probe.call('runAppShortcut', 'find'), true);
    assert.equal(consoleView.focused, false, 'a hidden console must not take the caret');
    assert.equal(findBar.classList.contains('hidden'), false, 'the key has to land somewhere');
    assert.equal(findInput.focused, true);

    // Monitor is the same case, and was the only one the old condition named.
    probe.call('setConsoleTab', 'monitor');
    findBar.classList.add('hidden');
    putCaret(consoleView, { inDock: true });
    assert.equal(probe.call('runAppShortcut', 'find'), true);
    assert.equal(findBar.classList.contains('hidden'), false);

    // Focus in the terminal wins over the dock merely being open: the panel on
    // screen is not where the caret is, so Ctrl+F is still the terminal's find.
    probe.call('setConsoleTab', 'output');
    findBar.classList.add('hidden');
    consoleView.focused = false;
    putCaret(terminalPane);
    assert.equal(probe.call('runAppShortcut', 'find'), true);
    assert.equal(findBar.classList.contains('hidden'), false);
    assert.equal(consoleView.focused, false, 'the dock being open must not divert the key');
  } finally {
    probe.cleanup();
  }
});

test('the tab strip keeps its three pieces of ARIA state in step with the view', async () => {
  const fixture = dockFixture();
  const tabs = ['output', 'problems', 'ai', 'monitor', 'scan'].map((name) => {
    const tab = fakeElement();
    tab.dataset = { consoleTab: name };
    tab.id = `console-tab-${name}`;
    return tab;
  });
  const body = fakeElement();
  fixture.querySelectorAll['[data-console-tab]'] = () => tabs;
  fixture.elements['analysis-dock-body'] = () => body;
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const state = () => ({
      selected: tabs.filter((tab) => tab.getAttribute('aria-selected') === 'true')
        .map((tab) => tab.dataset.consoleTab),
      stops: tabs.filter((tab) => tab.getAttribute('tabindex') === '0')
        .map((tab) => tab.dataset.consoleTab),
      labelledby: body.getAttribute('aria-labelledby'),
    });

    // Two of the three describe one thing: which view is showing. A role that
    // says "tab" without them tells a screen reader nothing about the panel.
    probe.call('setConsoleTab', 'problems');
    assert.deepEqual(state(), {
      selected: ['problems'], stops: ['problems'], labelledby: 'console-tab-problems',
    });

    probe.call('setConsoleTab', 'scan');
    assert.deepEqual(state(), {
      selected: ['scan'], stops: ['scan'], labelledby: 'console-tab-scan',
    });
    assert.equal(tabs[0].classList.contains('is-active'), false,
      'the visual selection moves with the announced one');

    // ArrowRight on the last tab wraps, and the key that moved the selection
    // also carries the caret: with roving tabindex, the tab the caret is on is
    // the selected one.
    const keydown = tabs[4].handlers.keydown;
    assert.equal(typeof keydown, 'function', 'the tab strip was never bound');
    let prevented = false;
    keydown({ key: 'ArrowRight', preventDefault() { prevented = true; } });
    assert.equal(prevented, true, 'an arrow key that moves the tab must not scroll the page');
    assert.equal(probe.read('state.activeConsoleTab'), 'output');
    assert.equal(tabs[0].focused, true, 'the caret follows the selection');
    assert.deepEqual(state(), {
      selected: ['output'], stops: ['output'], labelledby: 'console-tab-output',
    });

    // A key the strip does not own changes nothing.
    prevented = false;
    keydown({ key: 'PageDown', preventDefault() { prevented = true; } });
    assert.equal(prevented, false);
    assert.equal(probe.read('state.activeConsoleTab'), 'output');
  } finally {
    probe.cleanup();
  }
});

test('the keyboard resizes from what is on screen, not from a remembered height the window cannot fit', async () => {
  const fixture = dockFixture();
  // A workspace 500px tall: its ceiling is 500 - 197 = 303, well under the
  // 900px the profile remembers.
  fixture.workspace.getBoundingClientRect = () => ({ width: 1200, height: 500 });
  const probe = bootRenderer(fixture);
  const { handle } = fixture;
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    probe.read('state.analysisDock.height = 900');
    // The panel on screen is at the ceiling, whatever the profile says.
    assert.equal(probe.call('analysisDockLaidOutHeight'), 303);

    const keydown = handle.handlers.keydown;
    const press = (key) => keydown({ key, shiftKey: false, preventDefault() {} });

    // Before the fix this stepped 900 -> 884 while the panel stayed pinned:
    // ~19 presses before anything moved on screen.
    press('ArrowDown');
    assert.equal(probe.read('state.analysisDock.height'), 287,
      'ArrowDown has to move a clamped panel on the first press, not the nineteenth');
    press('ArrowDown');
    assert.equal(probe.read('state.analysisDock.height'), 271);

    // A window measured as unavailable (boot, a hidden window) is not a
    // zero-height one: the remembered height must not be crushed to 140.
    fixture.workspace.getBoundingClientRect = () => ({ width: 1200, height: 0 });
    probe.read('state.analysisDock.height = 400');
    assert.equal(probe.call('analysisDockLaidOutHeight'), 400);
  } finally {
    probe.cleanup();
  }
});

test('the separator announces the height and the range the arrows can reach', async () => {
  const fixture = dockFixture();
  fixture.workspace.getBoundingClientRect = () => ({ width: 1200, height: 1000 });
  const probe = bootRenderer(fixture);
  const { handle } = fixture;
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    probe.read('state.analysisDock.height = 900');
    // The profile value alone changes nothing on screen; the chrome pass is
    // what lays it out and what fills in the announced numbers.
    probe.call('applyAnalysisDockChrome');
    // Laid out at the ceiling, announced at the ceiling -- not at 900, which
    // the arrow keys could not reach, and not at the profile's 140..900.
    assert.equal(handle.attributes['aria-valuenow'], '803');
    assert.equal(handle.attributes['aria-valuemax'], '803');
    assert.equal(handle.attributes['aria-valuemin'], '140');
    assert.equal(handle.attributes['aria-controls'], 'analysis-dock');
  } finally {
    probe.cleanup();
  }
});

test('closing the dock with the caret inside hands it to the rail button that reopens it', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  const { dock, rail } = fixture;
  const analysisButton = rail.find((button) => button.action === 'analysis');
  const consoleView = fakeElement({ focused: false });
  fixture.elements['analysis-console'] = () => consoleView;
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('openAnalysisDock');
    // The close button lives inside the panel, so the caret is inside when the
    // panel becomes display:none -- and a hidden element cannot hold it.
    probe.sandbox.document.activeElement = consoleView;
    dock.contains = (element) => element === consoleView;

    probe.call('closeAnalysisDock', { persist: false });
    assert.equal(analysisButton.focused, true,
      'a keyboard user must not be dropped on <body> by closing the panel');

    // A close from elsewhere leaves the caret where it was.
    analysisButton.focused = false;
    probe.call('openAnalysisDock');
    probe.sandbox.document.activeElement = fakeElement();
    probe.call('closeAnalysisDock', { persist: false });
    assert.equal(analysisButton.focused, false, 'no focus was inside, so none is moved');
  } finally {
    probe.cleanup();
  }
});

test('a badge disappears at zero so a quiet log stays quiet', async () => {
  const fixture = dockFixture();
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read("state.analysis.problems = [{}, {}]");
    probe.read('state.analysis.markers = [{row: 0}, {row: 1}, {row: 2}]');
    probe.call('updateAnalysisBadges');
    assert.equal(fixture.badgeMonitor.textContent, '3');
    assert.equal(fixture.badgeMonitor.classList.contains('hidden'), false);
    assert.equal(fixture.badgeScan.textContent, '2');
    assert.equal(fixture.badgeScan.classList.contains('hidden'), false);

    probe.read("state.analysis.problems = []");
    probe.read('state.analysis.markers = []');
    probe.call('updateAnalysisBadges');
    assert.equal(fixture.badgeScan.classList.contains('hidden'), true,
      'a tab with nothing behind it must not carry a 0 pill');
    assert.equal(fixture.badgeMonitor.classList.contains('hidden'), true);

    // Scan results must not replace the Log Monitor marker count.
    probe.read("state.latestScan = { events: [{}, {}] }");
    probe.read('state.logMonitor.matches = [{}, {}, {}]');
    probe.call('updateFooterStatus');
    assert.equal(fixture.footerMarkers.textContent, 'Markers 3');
    assert.equal(fixture.footerMarkers.classList.contains('is-flagged'), true);
    assert.match(fixture.footerMarkers.title, /3 Log Monitor hits/);

    probe.read('state.latestScan = { events: [] }');
    probe.read('state.logMonitor.matches = []');
    probe.call('updateFooterStatus');
    assert.equal(fixture.footerMarkers.textContent, 'Markers 0');
    assert.equal(fixture.footerMarkers.classList.contains('is-flagged'), false);
    assert.equal(fixture.footerMarkers.title, 'Hide terminal markers (0 Log Monitor hits)');
  } finally {
    probe.cleanup();
  }
});

test('a scan event with missing detail fields still paints the rest of the dock', async () => {
  const fixture = dockFixture();
  const detail = fakeElement({ innerHTML: '' });
  fixture.elements['analysis-detail'] = () => detail;
  fixture.elements['analysis-console'] = () => fakeElement();
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`state.latestScan = {
      scannedLines: 2,
      events: [
        { name: 'Reboot Loop', severity: 'High', lineNumber: 2, line: 'watchdog reset' },
        { name: 'Partial event', severity: 'High', lineNumber: 2 }
      ]
    }`);
    probe.call('renderScanTab');
    assert.match(detail.innerHTML, /Reboot Loop/);
    assert.match(detail.innerHTML, /Partial event/);
    assert.match(detail.innerHTML, /@L2/);
  } finally {
    probe.cleanup();
  }
});

test('a malformed events payload does not leave the scan body empty', async () => {
  const fixture = dockFixture();
  const detail = fakeElement({ innerHTML: '' });
  fixture.elements['analysis-detail'] = () => detail;
  fixture.elements['analysis-console'] = () => fakeElement();
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read("state.latestScan = { scannedLines: 2, events: { unexpected: true } }");
    probe.call('renderScanTab');
    assert.match(detail.innerHTML, /No known failure patterns detected/);
  } finally {
    probe.cleanup();
  }
});


test('a completed scan paints its detail immediately even when the next frame is delayed', async () => {
  const fixture = dockFixture();
  const detail = fakeElement({ innerHTML: '' });
  fixture.elements['analysis-detail'] = () => detail;
  fixture.elements['analysis-console'] = () => fakeElement();
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.requestAnimationFrame = () => 1;
    probe.sandbox.getEffectiveTerminalContext = () => ({ text: 'watchdog reset', range: null, ranges: [] });
    probe.sandbox.requestJson = async () => ({
      scannedLines: 1,
      events: [{ name: 'Reboot Loop', severity: 'High', lineNumber: 2, line: 'watchdog reset' }],
    });

    await probe.call('scanCurrentLog');
    assert.equal(probe.read('state.analysisDock.open'), true);
    assert.match(detail.innerHTML, /Reboot Loop/,
      'the scan body must not wait for a frame that may arrive late or never');
  } finally {
    probe.cleanup();
  }
});


test('the terminal header carries no scan summary while the dock keeps the count', async () => {
  const fixture = dockFixture();
  const summary = fakeElement({ innerHTML: '' });
  fixture.elements['analysis-summary'] = () => summary;
  const probe = bootRenderer(fixture);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.call('renderScanResult', {
      scannedLines: 120,
      events: Array.from({ length: 11 }, (_, i) => ({
        name: 'Reboot Loop',
        lineNumber: i + 1,
      })),
    });
    assert.match(summary.innerHTML, /Scan/);
    assert.match(summary.innerHTML, /11 events/);
    assert.equal(probe.read('els.scanResult'), undefined,
      'the terminal header no longer owns a scan-result slot');
  } finally {
    probe.cleanup();
  }
});
