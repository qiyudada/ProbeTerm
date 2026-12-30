const assert = require('assert/strict');
const fs = require('fs');
const path = require('path');
const test = require('node:test');

const { bootRenderer, appRoot } = require('./helpers/boot-renderer.js');


test('boot lands on the quick-navigation home view, not on a bare terminal', async () => {
  // The start view is the app's front door: markup ships it is-active and
  // state.activeTab starts there, so a regression to either half would boot
  // straight past the view into an empty terminal.
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(probe.read('state.activeTab'), 'home', 'boot must land on the home view');
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('dark-mode hover surfaces use the dark surface token instead of light gray', () => {
  const css = fs.readFileSync(path.join(appRoot, 'styles.css'), 'utf8');
  const darkRoot = css.match(/:root\[data-appearance="dark"\] \{([\s\S]*?)\n\}/)?.[1] || '';
  assert.match(darkRoot, /--surface-hover-rgb:\s*32, 42, 53;/);
  assert.match(css, /background:\s*rgba\(var\(--surface-hover-rgb\), 0\.98\)/);
  assert.doesNotMatch(css, /background:\s*rgba\(241,\s*245,\s*249/,
    'hover backgrounds must follow the active appearance');
  assert.match(darkRoot, /--modal-scrim:\s*rgba\(2, 5, 8, 0\.68\);/);
  assert.doesNotMatch(css, /background:\s*rgba\(var\(--ink-rgb\), 0\.34\)/,
    'dialog scrims must darken the page instead of following light text color');
  assert.match(darkRoot, /--switch-off-bg:\s*#2a3644;/);
  assert.doesNotMatch(css, /background:\s*#cbd5e1/,
    'switch tracks must not stay pale white in dark mode');
});

test('renderer boots without reference errors on the synchronous boot path', async () => {
  const probe = bootRenderer();
  try {
    // Give the async portion of boot() a tick to reject.
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('terminal header actions are icon-only buttons named by tooltip and aria-label', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const toolbar = html.match(/<div class="header-toolbar"[\s\S]*?<\/header>/)?.[0] || '';
  assert.ok(toolbar, 'the terminal header toolbar is present');
  for (const id of [
    'at-status-pill', 'terminal-timestamp-toggle', 'terminal-log-shield-toggle',
    'decode-toggle', 'header-more-btn', 'header-ai-panel-btn',
  ]) {
    const button = toolbar.match(new RegExp(`<button[^>]*id="${id}"[^>]*>`))?.[0] || '';
    assert.ok(button, `${id} is a button in the compact toolbar`);
    assert.doesNotMatch(button, /\bhas-label\b/, `${id} must not reserve text width`);
    assert.match(button, /\btitle="[^"]+"/, `${id} needs a hover tooltip`);
    assert.match(button, /\baria-label="[^"]+"/, `${id} needs an accessible name`);
  }
  for (const id of ['clear-line-selection-head', 'copy-terminal-log', 'export-terminal-log']) {
    const button = html.match(new RegExp(`<button[^>]*id="${id}"[^>]*>([\\s\\S]*?)</button>`));
    assert.ok(button, `${id} is present in the terminal header`);
    assert.doesNotMatch(button[1], /[>]\s*(?:Clear|Copy|Export)\s*</, `${id} must be icon-only`);
    assert.match(button[0], /\btitle="[^"]+"/);
    assert.match(button[0], /\baria-label="[^"]+"/);
  }
});

test('background appearance switches independently from the accent theme and persists', async () => {
  const probe = bootRenderer({ initialAppearance: 'dark', initialTheme: 'default' });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(probe.read('document.documentElement.dataset.appearance'), 'dark');
    assert.equal(probe.read('appTerminalTheme().background'), '#080c0f');

    const savedProfiles = [];
    probe.sandbox.requestJson = async (url, options) => {
      if (url === '/api/profile' && options?.method === 'POST') {
        savedProfiles.push(structuredClone(options.body));
        return options.body;
      }
      return { ok: true };
    };
    probe.call('setAppAppearance', 'light', { persist: false });
    assert.equal(probe.read('document.documentElement.dataset.appearance'), 'light');
    assert.equal(probe.read('state.profile.settings.appearance'), 'light');
    assert.equal(probe.read('state.profile.settings.theme'), 'default');
    assert.equal(probe.read('appTerminalTheme().background'), '#ffffff');
    await probe.call('saveProfile');
    assert.equal(savedProfiles.at(-1).settings.appearance, 'light');

    probe.call('setAppAppearance', 'dark', { persist: false });
    assert.equal(probe.read('document.documentElement.dataset.appearance'), 'dark');
    assert.equal(probe.read('appTerminalTheme().background'), '#080c0f');
    assert.deepEqual(probe.failures, [], `appearance switch reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('highlight rules survive saves before the lazy editor opens and after profile replacement', async () => {
  const list = { innerHTML: '', querySelectorAll: () => [] };
  const probe = bootRenderer({ elements: { 'highlight-rules-list': () => list } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const savedProfiles = [];
    probe.sandbox.requestJson = async (url, options) => {
      assert.equal(url, '/api/profile');
      savedProfiles.push(structuredClone(options.body));
      return options.body;
    };
    const rules = [{ text: 'PANIC', style: 'danger', wholeWord: false }];
    probe.call('applyAppSettings', { highlightRules: rules });
    assert.equal(list.innerHTML, '', 'the rule editor has not rendered yet');
    await probe.call('saveProfile');
    assert.deepEqual(savedProfiles.at(-1).settings.highlightRules, rules);
    assert.equal(probe.read('state.highlightRules.length'), 1);

    probe.call('openSettingsModal');
    assert.match(list.innerHTML, /PANIC/);
    const imported = [{ text: 'IMPORTED', style: 'info', caseSensitive: true }];
    probe.call('applyAppSettings', { highlightRules: imported });
    assert.match(list.innerHTML, /PANIC/, 'the DOM can still contain the previous profile');
    await probe.call('saveProfile');
    assert.deepEqual(savedProfiles.at(-1).settings.highlightRules, imported);
    probe.call('openSettingsModal');
    assert.match(list.innerHTML, /IMPORTED/);

    probe.call('removeHighlightRule', 0);
    assert.deepEqual(savedProfiles.at(-1).settings.highlightRules, []);
    assert.equal(probe.read('state.highlightRules.length'), 0);
    probe.call('openSettingsModal');
    assert.match(list.innerHTML, /No custom highlight rules/);
    assert.equal(probe.read('state.rawHighlightRules.length'), 0);
    probe.call('applyAppSettings', { highlightRules: [] });
    probe.call('openSettingsModal');
    assert.equal(probe.read('state.highlightRules.length'), 0, 'reload must not restore defaults');

    probe.call('applyAppSettings', {});
    await probe.call('saveProfile');
    assert.deepEqual(savedProfiles.at(-1).settings.highlightRules,
      structuredClone(probe.read('DEFAULT_HIGHLIGHT_RULES')));
  } finally {
    probe.cleanup();
  }
});

test('highlight editor events save text, style and unchecked matching flags', async () => {
  function input(value = '', checked = false) {
    return {
      value, checked, handlers: {},
      addEventListener(event, handler) { this.handlers[event] = handler; },
    };
  }
  const text = input('CUSTOM');
  const style = input('warning');
  const fg = input('#112233');
  const bg = input('#445566');
  const bold = input('', true);
  const caseSensitive = input();
  const wholeWord = input();
  const fields = {
    'input[name="hr-text"]': text,
    'select[name="hr-style"]': style,
    'input[name="hr-fg"]': fg,
    'input[name="hr-bg"]': bg,
    'input[name="hr-bold"]': bold,
    'input[name="hr-case"]': caseSensitive,
    'input[name="hr-word"]': wholeWord,
  };
  const list = {
    innerHTML: '',
    querySelectorAll(selector) {
      if (selector === '.highlight-rule-row') return [{ querySelector: name => fields[name] }];
      if (selector === 'input[name="hr-text"]') return [text];
      if (selector === 'select, input[type="color"], input[type="checkbox"]') {
        return [style, fg, bg, bold, caseSensitive, wholeWord];
      }
      return [];
    },
  };
  const probe = bootRenderer({ elements: { 'highlight-rules-list': () => list } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const saves = [];
    probe.sandbox.requestJson = async (url, options) => {
      saves.push(structuredClone(options.body));
      return options.body;
    };
    probe.call('applyAppSettings', { highlightRules: [{ text: 'CUSTOM', style: 'warning' }] });
    probe.call('renderHighlightRules');
    text.value = 'EDITED';
    text.handlers.input();
    assert.equal(probe.read('state.highlightRules[0].pattern.test("EDITED")'), true);
    assert.equal(saves.length, 0, 'typing previews without saving each keystroke');
    text.handlers.blur();
    assert.deepEqual(saves.at(-1).settings.highlightRules, [{
      text: 'EDITED', style: 'warning', bold: true, caseSensitive: false, wholeWord: false,
    }]);
    style.value = 'custom';
    style.handlers.change();
    assert.deepEqual(saves.at(-1).settings.highlightRules, [{
      text: 'EDITED', foreground: '#112233', background: '#445566',
      bold: true, caseSensitive: false, wholeWord: false,
    }]);
    text.value = '';
    text.handlers.input();
    text.handlers.blur();
    assert.deepEqual(saves.at(-1).settings.highlightRules, []);
    assert.equal(probe.read('state.highlightRules.length'), 0);
  } finally {
    probe.cleanup();
  }
});

test('editing a preset highlight color persists the override as a custom style', async () => {
  function input(value = '', checked = false) {
    return {
      value, checked, handlers: {},
      addEventListener(event, handler) { this.handlers[event] = handler; },
    };
  }
  const text = input('PRESET');
  const style = input('warning');
  const foreground = input('#ffcc66');
  const background = input('');
  foreground.name = 'hr-fg';
  background.name = 'hr-bg';
  const bold = input('', true);
  const caseSensitive = input();
  const wholeWord = input();
  const fields = {
    'input[name="hr-text"]': text,
    'select[name="hr-style"]': style,
    'input[name="hr-fg"]': foreground,
    'input[name="hr-bg"]': background,
    'input[name="hr-bold"]': bold,
    'input[name="hr-case"]': caseSensitive,
    'input[name="hr-word"]': wholeWord,
  };
  let row;
  row = {
    querySelector: name => fields[name],
  };
  foreground.closest = selector => selector === '.highlight-rule-row' ? row : null;
  background.closest = selector => selector === '.highlight-rule-row' ? row : null;
  const list = {
    innerHTML: '',
    querySelectorAll(selector) {
      if (selector === '.highlight-rule-row') return [row];
      if (selector === 'input[name="hr-text"]') return [text];
      if (selector === 'select, input[type="color"], input[type="checkbox"]') {
        return [style, foreground, background, bold, caseSensitive, wholeWord];
      }
      return [];
    },
  };
  const probe = bootRenderer({ elements: { 'highlight-rules-list': () => list } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const saves = [];
    probe.sandbox.requestJson = async (url, options) => {
      saves.push(structuredClone(options.body));
      return options.body;
    };
    probe.call('applyAppSettings', {
      highlightRules: [{ text: 'PRESET', style: 'warning' }],
    });
    probe.call('renderHighlightRules');

    foreground.value = '#13579b';
    foreground.handlers.change();
    await Promise.resolve();

    assert.equal(style.value, 'custom', 'a direct color edit must leave preset mode');
    assert.deepEqual(saves.at(-1).settings.highlightRules, [{
      text: 'PRESET', foreground: '#13579b', bold: true,
      caseSensitive: false, wholeWord: false,
    }]);
    assert.equal(probe.read('state.highlightRules[0].sgr'), '1;38;2;19;87;155');
  } finally {
    probe.cleanup();
  }
});

test('an empty highlight draft stays removable after its text field blurs', async () => {
  function input(value = '', checked = false) {
    return {
      value, checked, handlers: {},
      addEventListener(event, handler) { this.handlers[event] = handler; },
    };
  }
  function fixture(textValue) {
    const fields = {
      'input[name="hr-text"]': input(textValue),
      'select[name="hr-style"]': input('danger'),
      'input[name="hr-fg"]': input('#ffffff'),
      'input[name="hr-bg"]': input('#cc3333'),
      'input[name="hr-bold"]': input('', true),
      'input[name="hr-case"]': input(),
      'input[name="hr-word"]': input('', true),
    };
    const row = { querySelector: name => fields[name] };
    const button = {
      handlers: {},
      closest: selector => selector === '.highlight-rule-row' ? row : null,
      getAttribute: () => '0',
      addEventListener(event, handler) { this.handlers[event] = handler; },
    };
    return { fields, row, button };
  }
  const first = fixture('KEEP');
  const second = fixture('');
  const rows = [first.row, second.row];
  const list = {
    innerHTML: '',
    querySelectorAll(selector) {
      if (selector === '.highlight-rule-row') return rows;
      if (selector === '[data-remove-rule]') return [first.button, second.button];
      if (selector === 'input[name="hr-text"]') {
        return [first.fields['input[name="hr-text"]'], second.fields['input[name="hr-text"]']];
      }
      if (selector === 'select, input[type="color"], input[type="checkbox"]') return [];
      return [];
    },
  };
  const probe = bootRenderer({ elements: { 'highlight-rules-list': () => list } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const saves = [];
    probe.sandbox.requestJson = async (url, options) => {
      saves.push(structuredClone(options.body));
      return options.body;
    };
    probe.call('applyAppSettings', { highlightRules: [{ text: 'KEEP', style: 'danger' }] });
    probe.read("state.rawHighlightRules.push({ text: '', style: 'danger' })");
    probe.call('renderHighlightRules');

    second.fields['input[name="hr-text"]'].handlers.blur();
    second.button.handlers.click({ preventDefault() {}, stopPropagation() {} });
    await Promise.resolve();

    assert.equal(probe.read('state.rawHighlightRules.length'), 1);
    assert.deepEqual(saves.at(-1).settings.highlightRules, [{
      text: 'KEEP', style: 'danger', bold: true,
      caseSensitive: false, wholeWord: true,
    }]);
    assert.equal((list.innerHTML.match(/class="highlight-rule-row"/g) || []).length, 1,
      'removing the empty draft must repaint the editor');
  } finally {
    probe.cleanup();
  }
});

// Controls bound in bindUi(), plus the ones added for this port. If bindUi()
// aborts early these regress silently — every id below must receive a handler.
const BOUND_CONTROLS = [
  // serial composer + toolbar
  'send-command', 'at-text-mode', 'at-hex-mode',
  'send-script', 'import-script-file',
  'send-file-select', 'send-file-send', 'send-file-cancel', 'send-file-protocol',
  'header-clear-terminal', 'terminal-session-tabs',
  'copy-terminal-log', 'export-terminal-log',
  'decode-toggle', 'toggle-console', 'open-command-palette',
  // log monitor / tracker
  'log-monitor-toggle', 'log-monitor-export', 'log-monitor-add-btn',
  'log-monitor-clear', 'log-monitor-context-window',
  // auto reply: the switch, adding a rule, and the two buttons that undo a rule
  // list. The feature types into the device, so a dead switch is the one that
  // matters most -- it would look off while the rules stayed armed.
  'auto-reply-enabled', 'auto-reply-add-btn', 'auto-reply-clear', 'auto-reply-defaults-btn',
  'auto-reply-manage', 'auto-reply-cancel-edit', 'setting-auto-reply-enabled',
  // settings. The nav, the group headers and the search field are delegation
  // targets for the categorized page, so a dead container would leave a
  // sidebar that cannot switch and a search box that cannot filter.
  'settings-nav', 'settings-content', 'settings-search-input',
  'setting-appearance-choices', 'setting-theme-choices',
  'setting-scrollback', 'setting-recording-max-mb', 'setting-terminal-font-size',
  'setting-workspace-recovery-policy',
  'terminal-font-minus', 'terminal-font-plus',
  'setting-track-window', 'setting-track-report-dir',
  'editor-serial-open', 'editor-serial-path',
  'config-export-btn', 'config-import-btn',
  'mcp-copy-btn', 'mcp-write-btn', 'open-data-dir-btn', 'open-exports-dir-btn',
  'open-storage-captures-btn', 'storage-refresh-btn', 'storage-cleanup-btn',
  'highlight-add-rule', 'highlight-collapse-btn', 'editor-detect-btn', 'editor-test-btn',
  // sessions / ports
  'refresh-ports',
  // USB device tree. The list and the detail pane are delegation targets
  // rather than buttons, but they are the same failure mode: a re-render with
  // no listener on the container leaves a tree nobody can click.
  'usb-tree-list', 'usb-tree-detail-body', 'usb-tree-refresh',
  'usb-tree-expand', 'usb-tree-collapse', 'usb-tree-copy', 'usb-tree-filter',
  'usb-tree-view-devices', 'usb-tree-view-topology',
  // iPerf3 controls that affect the run or its saved result.
  'iperf-page-tab-test', 'iperf-page-tab-analysis', 'iperf-page-tab-history',
  'iperf-run-btn', 'iperf-stop-btn', 'iperf-status-btn', 'iperf-probe-btn',
  'iperf-setup-toggle', 'iperf-runbar-stop',
  'iperf-get-btn', 'iperf-get-zip',
  'iperf-parse-json', 'iperf-clear', 'iperf-analysis-clear',
  'iperf-copy-report', 'iperf-download-report', 'iperf-save-report', 'iperf-open-exports',
  'iperf-analysis-copy-report', 'iperf-analysis-download-report', 'iperf-analysis-save-report', 'iperf-analysis-open-exports',
  'iperf-history-clear', 'iperf-history-analyze', 'iperf-history-copy-report', 'iperf-history-download-report',
  'iperf-history-save-report', 'iperf-history-delete', 'iperf-history-search',
  'iperf-copy-command', 'iperf-copy-peer', 'iperf-chart-table-toggle', 'iperf-chart-reset',
  'iperf-console-copy', 'iperf-console-clear', 'iperf-monitor-sample', 'iperf-monitor-devices',
  'iperf-monitor-enabled', 'iperf-monitor-source', 'iperf-monitor-serial', 'iperf-monitor-process-toggle',
  // Agent access (Assistant panel): the authorisation form, setup steps,
  // attachment list and activity log. A dead Generate button or a dead Revoke
  // offers a capability that silently does nothing -- and Revoke is the one
  // that takes access back.
  'mcp-attach-create', 'mcp-attach-where', 'mcp-attach-session',
  'mcp-attach-copy-handover', 'mcp-attach-refresh', 'mcp-attach-revoke-all',
  'mcp-attach-list', 'aa-steps',
  'aa-open-trace', 'wm-load-earlier',
  // Ask AI and its local model setup. A rendered chat box with no submit path
  // would look finished while doing nothing.
  'ai-chat-form', 'ai-chat-input', 'ai-chat-tool', 'ai-chat-include-log',
  'ai-chat-include-knowledge', 'ai-chat-stop', 'ai-chat-clear', 'ai-chat-history-toggle', 'ai-chat-settings',
  'setting-local-model-refresh', 'setting-local-provider', 'setting-local-model-url',
  'setting-local-context-length',
  'setting-local-model-name', 'setting-use-ollama-default', 'setting-local-model-pull',
  'setting-local-model-delete', 'setting-local-model-presets', 'setting-ollama-download', 'setting-gguf-download', 'setting-gguf-import',
  'setting-gguf-list', 'setting-local-model-open',
  'knowledge-import', 'knowledge-open-dir', 'knowledge-refresh', 'knowledge-search-input',
  'knowledge-search-btn', 'knowledge-search-clear', 'knowledge-document-list',
  // Help dialogs opened from the title bar menu. The menu triggers are
  // collection-bound via [data-app-menu] and have no id to check here.
  'shortcuts-modal-close', 'about-modal-close', 'about-update-check', 'about-update-install', 'about-update-open',
  'update-notice-install', 'update-notice-open', 'update-notice-dismiss',
  // The quick-navigation start view: its three cards, its two delegated lists
  // and its footer doors. A dead row on the view the app opens on is the first
  // thing every user would click into.
  'home-new-session', 'home-assistant-card', 'home-ports-card',
  'home-nav-list', 'home-recent-list', 'home-open-drawer',
  'home-settings-link', 'home-about-link', 'home-shortcuts-link',
  // The Analysis dock's own controls, wired by initAnalysisDock rather than
  // bindUi. They are on this list for the same reason: a dead close button or a
  // status-bar Markers item that opens nothing is a panel with no way out.
  'analysis-dock-close', 'analysis-dock-maximize',
  'header-toggle-analysis', 'footer-markers',
];

test('bindUi wires every tool control despite the pass running to completion', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const unbound = BOUND_CONTROLS.filter((id) => !probe.listeners.has(`#${id}`));
    assert.deepEqual(unbound, [], `controls never received a listener: ${unbound.join(', ')}`);
  } finally {
    probe.cleanup();
  }
});

test('BOUND_CONTROLS names only ids that actually exist in index.html', () => {
  // Guards the list above against typos: a phantom id would make the wiring
  // test pass vacuously while covering nothing.
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const htmlIds = new Set(Array.from(html.matchAll(/\bid="([^"]+)"/g), (m) => m[1]));
  const phantom = BOUND_CONTROLS.filter((id) => !htmlIds.has(id));
  assert.deepEqual(phantom, [], `ids in BOUND_CONTROLS that index.html does not define: ${phantom.join(', ')}`);
});

test('opening the command palette dismisses an open application menu', async () => {
  const popup = fakeObservableElement();
  const shell = fakeObservableElement();
  const input = fakeObservableElement();
  const list = fakeObservableElement();
  const anchor = fakeObservableElement({
    attributes: {},
    setAttribute(name, value) { this.attributes[name] = value; },
  });
  shell.classList.add('hidden');
  anchor.setAttribute('aria-expanded', 'true');
  const probe = bootRenderer({
    elements: {
      'app-menu-popup': () => popup,
      'command-palette': () => shell,
      'palette-input': () => input,
      'palette-list': () => list,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.paletteMenuAnchor = anchor;
    probe.read('appMenu.open = "help"; appMenu.anchor = paletteMenuAnchor;');

    probe.call('openCommandPalette');
    assert.equal(probe.read('appMenu.open'), '');
    assert.equal(popup.classes.has('hidden'), true);
    assert.equal(anchor.attributes['aria-expanded'], 'false');
    assert.equal(shell.classes.has('hidden'), false);
    assert.equal(input.focused, true);

    probe.call('handlePaletteKeydown', { key: 'Escape', preventDefault() {} });
    assert.equal(shell.classes.has('hidden'), true);
    assert.equal(probe.read('state.paletteOpen'), false);
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('assistant disclosures open on click without hover-driven layout changes', () => {
  const handlers = {};
  const button = {
    attributes: { 'aria-expanded': 'false' },
    addEventListener(event, handler) { handlers[`button:${event}`] = handler; },
    setAttribute(name, value) { this.attributes[name] = value; },
  };
  const body = { hidden: true, contains: () => false };
  const section = {
    querySelector: (selector) => selector === '.aa-disclosure-toggle' ? button : body,
    addEventListener(event, handler) { handlers[`section:${event}`] = handler; },
  };
  const probe = bootRenderer({ querySelectorAll: { '[data-aa-disclosure]': () => [section] } });
  try {
    assert.equal(handlers['button:mouseenter'], undefined, 'hover must not expand a section under the pointer');
    assert.equal(handlers['section:mouseleave'], undefined, 'hover must not collapse or relayout the section');
    assert.equal(body.hidden, true);
    handlers['button:click']();
    assert.equal(body.hidden, false);
    assert.equal(button.attributes['aria-expanded'], 'true');
    handlers['button:click']();
    assert.equal(body.hidden, true);
    assert.equal(button.attributes['aria-expanded'], 'false');
  } finally {
    probe.cleanup();
  }
});

test('Ask AI sends the active session to the selected backend and renders its answer', async () => {
  const nodes = {
    form: fakeNode('form'),
    input: fakeNode('textarea'),
    tool: fakeNode('select'),
    include: fakeNode('input'),
    messages: fakeNode('div'),
    status: fakeNode('span'),
    send: fakeNode('button'),
    stop: fakeNode('button'),
    clear: fakeNode('button'),
    settings: fakeNode('button'),
  };
  const encoder = new TextEncoder();
  const requests = [];
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: {
      'ai-chat-form': () => nodes.form,
      'ai-chat-input': () => nodes.input,
      'ai-chat-tool': () => nodes.tool,
      'ai-chat-include-log': () => nodes.include,
      'ai-chat-messages': () => nodes.messages,
      'ai-chat-status': () => nodes.status,
      'ai-chat-send': () => nodes.send,
      'ai-chat-stop': () => nodes.stop,
      'ai-chat-clear': () => nodes.clear,
      'ai-chat-settings': () => nodes.settings,
    },
    fetch: async (url, options) => {
      if (!String(url).endsWith('/api/ai/ask')) {
        return { ok: true, status: 200, json: async () => ({ sessions: [], attachments: [], boards: [], apiPort: 1 }) };
      }
      requests.push({ url: String(url), body: JSON.parse(options.body) });
      let done = false;
      return {
        ok: true,
        status: 200,
        body: {
          getReader: () => ({
            read: async () => {
              if (done) return { value: undefined, done: true };
              done = true;
              const frame = 'event: result\ndata: ' + JSON.stringify({
                answer: 'The watchdog reset caused the reboot.',
                commands: [{ cmd: 'cat /proc/cmdline', desc: 'confirm boot arguments', risk: 'safe' }],
                sources: [{ source: 'pinmux.md', title: 'Pinmux', line: 42 }],
                notes: 'Confirm against the next boot.',
              }) + '\n\n';
              return { value: encoder.encode(frame), done: false };
            },
          }),
        },
      };
    },
  });
  try {
    await delay(60);
    probe.read("state.sessionId = 'sess_1'; state.aiChat.tool = 'local';");
    nodes.input.value = 'Why did the board reboot?';
    nodes.include.checked = true;
    await probe.call('sendAiChatQuestion');

    assert.equal(requests.length, 1);
    assert.equal(requests[0].body.tool, 'local');
    assert.equal(requests[0].body.sessionId, 'sess_1');
    assert.equal(requests[0].body.includeLog, true);
    assert.equal(requests[0].body.includeKnowledge, true);
    assert.equal(nodes.input.value, '', 'the composer clears after the question is accepted');
    assert.equal(probe.read('state.aiChat.messages.length'), 2);
    const renderedAnswer = nodes.messages.children[nodes.messages.children.length - 1];
    assert.match(renderedAnswer.children[1].textContent, /watchdog reset/);
    assert.match(renderedAnswer.children[2].children[0].children[0].textContent, /cat \/proc\/cmdline/);
    assert.match(renderedAnswer.children[3].children[1].textContent, /pinmux\.md · line 42/);
    assert.equal(nodes.stop.classList.contains('hidden'), true);
  } finally {
    probe.cleanup();
  }
});

test('Ask AI streams thinking and answer chunks before the normalized result', async () => {
  const nodes = {
    form: fakeNode('form'),
    input: fakeNode('textarea'),
    tool: fakeNode('select'),
    include: fakeNode('input'),
    messages: fakeNode('div'),
    status: fakeNode('span'),
    send: fakeNode('button'),
    stop: fakeNode('button'),
    clear: fakeNode('button'),
    settings: fakeNode('button'),
  };
  const encoder = new TextEncoder();
  const frames = [
    { event: 'thinking_chunk', data: { text: 'The user asks about AT+CSQ.' } },
    { event: 'answer_chunk', data: { text: 'AT+CSQ ' } },
    { event: 'answer_chunk', data: { text: 'reports signal quality.' } },
    {
      event: 'result',
      data: {
        answer: 'AT+CSQ reports signal quality.',
        commands: [],
        sources: [],
        notes: '',
      },
    },
  ];
  let index = 0;
  let probe;
  const snapshots = [];
  probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: {
      'ai-chat-form': () => nodes.form,
      'ai-chat-input': () => nodes.input,
      'ai-chat-tool': () => nodes.tool,
      'ai-chat-include-log': () => nodes.include,
      'ai-chat-messages': () => nodes.messages,
      'ai-chat-status': () => nodes.status,
      'ai-chat-send': () => nodes.send,
      'ai-chat-stop': () => nodes.stop,
      'ai-chat-clear': () => nodes.clear,
      'ai-chat-settings': () => nodes.settings,
    },
    fetch: async (url) => {
      if (!String(url).endsWith('/api/ai/ask')) {
        return { ok: true, status: 200, json: async () => ({ sessions: [], attachments: [], boards: [], apiPort: 1 }) };
      }
      return {
        ok: true,
        status: 200,
        body: {
          getReader: () => ({
            read: async () => {
              snapshots.push({
                thinking: probe.read("(state.aiChat.messages[1] || {}).thinking || ''"),
                text: probe.read("(state.aiChat.messages[1] || {}).text || ''"),
                pending: probe.read('Boolean((state.aiChat.messages[1] || {}).pending)'),
              });
              if (index >= frames.length) return { value: undefined, done: true };
              const frame = frames[index++];
              return {
                value: encoder.encode(`event: ${frame.event}\ndata: ${JSON.stringify(frame.data)}\n\n`),
                done: false,
              };
            },
          }),
        },
      };
    },
  });
  try {
    await delay(60);
    probe.read("state.sessionId = 'sess_1'; state.aiChat.tool = 'local';");
    nodes.input.value = 'at+csq是什么意思';
    await probe.call('sendAiChatQuestion');

    assert.deepEqual(snapshots, [
      { thinking: '', text: '', pending: true },
      { thinking: 'The user asks about AT+CSQ.', text: '', pending: true },
      { thinking: 'The user asks about AT+CSQ.', text: 'AT+CSQ ', pending: true },
      { thinking: 'The user asks about AT+CSQ.', text: 'AT+CSQ reports signal quality.', pending: true },
      { thinking: 'The user asks about AT+CSQ.', text: 'AT+CSQ reports signal quality.', pending: false },
    ]);
    assert.equal(probe.read('state.aiChat.messages[1].thinkingOpen'), false,
      'thinking collapses once the final answer arrives');

    const rendered = nodes.messages.children[nodes.messages.children.length - 1];
    assert.equal(rendered.children[1].tagName, 'DETAILS');
    assert.equal(rendered.children[1].open, false);
    assert.equal(rendered.children[1].children[0].textContent, 'Thinking');
    assert.match(rendered.children[1].children[1].textContent, /AT\+CSQ/);
    assert.equal(rendered.children[2].textContent, 'AT+CSQ reports signal quality.');
  } finally {
    probe.cleanup();
  }
});

test('Ask AI keeps previous chats when starting a new chat and can reopen them', async () => {
  const nodes = {
    form: fakeNode('form'),
    input: fakeNode('textarea'),
    tool: fakeNode('select'),
    include: fakeNode('input'),
    messages: fakeNode('div'),
    status: fakeNode('span'),
    send: fakeNode('button'),
    stop: fakeNode('button'),
    clear: fakeNode('button'),
    settings: fakeNode('button'),
    historyToggle: fakeNode('button'),
    history: fakeNode('div'),
    historyList: fakeNode('div'),
  };
  const encoder = new TextEncoder();
  const chats = new Map();
  let activeId = '';
  let askCount = 0;
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: {
      'ai-chat-form': () => nodes.form,
      'ai-chat-input': () => nodes.input,
      'ai-chat-tool': () => nodes.tool,
      'ai-chat-include-log': () => nodes.include,
      'ai-chat-messages': () => nodes.messages,
      'ai-chat-status': () => nodes.status,
      'ai-chat-send': () => nodes.send,
      'ai-chat-stop': () => nodes.stop,
      'ai-chat-clear': () => nodes.clear,
      'ai-chat-settings': () => nodes.settings,
      'ai-chat-history-toggle': () => nodes.historyToggle,
      'ai-chat-history': () => nodes.history,
      'ai-chat-history-list': () => nodes.historyList,
    },
    fetch: async (url, options = {}) => {
      const target = String(url);
      const method = String(options.method || 'GET').toUpperCase();
      if (target.endsWith('/api/ai/chats') && method === 'GET') {
        const list = [...chats.values()]
          .map((chat) => ({
            id: chat.id,
            title: chat.title,
            updatedAt: chat.updatedAt,
            messageCount: chat.messages.length,
          }))
          .sort((a, b) => String(b.updatedAt).localeCompare(String(a.updatedAt)));
        return { ok: true, status: 200, json: async () => ({ activeId, chats: list }) };
      }
      if (target.endsWith('/api/ai/chats/active')) {
        activeId = JSON.parse(options.body).id;
        return { ok: true, status: 200, json: async () => ({ ok: true, activeId }) };
      }
      if (target.includes('/api/ai/chats/')) {
        const id = decodeURIComponent(target.split('/api/ai/chats/')[1]);
        if (method === 'PUT') {
          const chat = JSON.parse(options.body).chat;
          const firstQuestion = chat.messages.find((message) => message.role === 'user')?.text || '';
          const saved = { ...chat, id, title: firstQuestion, updatedAt: '2026-12-23T10:00:00.000Z' };
          chats.set(id, saved);
          activeId = id;
          return {
            ok: true,
            status: 200,
            json: async () => ({ ok: true, chat: { ...saved, messageCount: saved.messages.length } }),
          };
        }
        if (method === 'GET') {
          if (!chats.has(id)) {
            return { ok: false, status: 404, json: async () => ({ error: { message: 'not found' } }) };
          }
          return { ok: true, status: 200, json: async () => ({ chat: chats.get(id) }) };
        }
        if (method === 'DELETE') {
          chats.delete(id);
          if (activeId === id) activeId = '';
          return { ok: true, status: 200, json: async () => ({ ok: true, activeId }) };
        }
      }
      if (target.endsWith('/api/ai/ask')) {
        askCount += 1;
        const text = askCount === 1 ? '查询信号质量。' : '第二次回答。';
        return {
          ok: true,
          status: 200,
          body: {
            getReader: () => {
              let done = false;
              return {
                read: async () => {
                  if (done) return { value: undefined, done: true };
                  done = true;
                  return {
                    value: encoder.encode(
                      `event: result\ndata: ${JSON.stringify({ answer: text, commands: [], sources: [], notes: '' })}\n\n`,
                    ),
                    done: false,
                  };
                },
              };
            },
          },
        };
      }
      return { ok: true, status: 200, json: async () => ({}) };
    },
  });
  try {
    await delay(60);
    probe.read("state.sessionId = 'sess_1'; state.aiChat.tool = 'local'; state.aiChat.restored = true;");
    nodes.input.value = 'at+csq是什么意思';
    await probe.call('sendAiChatQuestion');
    await delay(40);

    assert.equal(chats.size, 1);
    const firstId = probe.read('state.aiChat.chatId');
    assert.ok(firstId.startsWith('chat_'));
    assert.equal(chats.get(firstId).messages.length, 2);

    // New chat clears the transcript but keeps the saved conversation.
    probe.call('clearAiChat');
    assert.equal(probe.read('state.aiChat.messages.length'), 0);
    assert.equal(probe.read('state.aiChat.chatId'), '');
    assert.equal(chats.size, 1);

    // History lists it and reopening restores both messages.
    probe.read('state.aiChat.historyOpen = true;');
    await probe.call('refreshAiChats');
    assert.equal(probe.read('state.aiChat.chats.length'), 1);
    assert.equal(nodes.historyList.children.length, 1);
    await probe.call('openAiChat', firstId);
    assert.equal(probe.read('state.aiChat.messages.length'), 2);
    assert.equal(probe.read('state.aiChat.messages[0].text'), 'at+csq是什么意思');
    assert.equal(probe.read('state.aiChat.messages[1].text'), '查询信号质量。');

    // Deleting the open chat clears the transcript and the list.
    await probe.call('deleteAiChat', firstId);
    assert.equal(chats.size, 0);
    assert.equal(probe.read('state.aiChat.messages.length'), 0);
    assert.equal(probe.read('state.aiChat.chats.length'), 0);
  } finally {
    probe.cleanup();
  }
});

test('a local context overflow error offers the Local AI settings action', async () => {
  const nodes = {
    form: fakeNode('form'),
    input: fakeNode('textarea'),
    tool: fakeNode('select'),
    include: fakeNode('input'),
    messages: fakeNode('div'),
    status: fakeNode('span'),
    send: fakeNode('button'),
    stop: fakeNode('button'),
    clear: fakeNode('button'),
    settings: fakeNode('button'),
  };
  const encoder = new TextEncoder();
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: {
      'ai-chat-form': () => nodes.form,
      'ai-chat-input': () => nodes.input,
      'ai-chat-tool': () => nodes.tool,
      'ai-chat-include-log': () => nodes.include,
      'ai-chat-messages': () => nodes.messages,
      'ai-chat-status': () => nodes.status,
      'ai-chat-send': () => nodes.send,
      'ai-chat-stop': () => nodes.stop,
      'ai-chat-clear': () => nodes.clear,
      'ai-chat-settings': () => nodes.settings,
    },
    fetch: async (url) => {
      if (!String(url).endsWith('/api/ai/ask')) {
        return { ok: true, status: 200, json: async () => ({ sessions: [], attachments: [], boards: [], apiPort: 1 }) };
      }
      const frame = 'event: error\ndata: ' + JSON.stringify({
        message: "Ollama's default context length is too small for this prompt. Open Settings → AI & MCP → Local AI and raise Context length.",
        code: 'CONTEXT_OVERFLOW',
        action: 'local-ai',
      }) + '\n\n';
      let done = false;
      return {
        ok: true,
        status: 200,
        body: {
          getReader: () => ({
            read: async () => {
              if (done) return { value: undefined, done: true };
              done = true;
              return { value: encoder.encode(frame), done: false };
            },
          }),
        },
      };
    },
  });
  try {
    await delay(60);
    probe.read("state.sessionId = 'sess_1'; state.aiChat.tool = 'local'; state.aiChat.restored = true;");
    nodes.input.value = 'at+csq是什么意思';
    await probe.call('sendAiChatQuestion');

    assert.equal(probe.read('state.aiChat.messages[1].errorAction'), 'local-ai');
    const rendered = nodes.messages.children[nodes.messages.children.length - 1];
    const action = rendered.children.find((child) => /ai-chat-error-action/.test(child.className || ''));
    assert.ok(action, 'the error message offers a settings action');
    assert.equal(action.textContent, 'Open Local AI settings');
    assert.equal(action.listeners.click.length, 1);
  } finally {
    probe.cleanup();
  }
});

test('local context length round-trips through readAppSettings and applyAppSettings', async (t) => {
  const probe = bootRenderer();
  t.after(() => probe.cleanup());
  await delay(60);
  probe.call('applyAppSettings', { localContextLength: 16384 });
  assert.equal(probe.call('readAppSettings').localContextLength, 16384);
  probe.call('applyAppSettings', { localContextLength: 0 });
  assert.equal(probe.call('readAppSettings').localContextLength, 0);
});

test('Windows Ollama download opens the official installer through the desktop bridge', async () => {
  const button = fakeNode('button');
  const status = fakeNode('span');
  const probe = bootRenderer({
    elements: {
      'setting-ollama-download': () => button,
      'setting-local-model-status': () => status,
    },
  });
  try {
    await delay(60);
    const opened = [];
    probe.sandbox.probexDesktop.platform = 'win32';
    probe.sandbox.probexDesktop.openExternal = async (url) => { opened.push(url); };
    await probe.call('openOllamaDownload');
    assert.deepEqual(opened, ['https://ollama.com/download/OllamaSetup.exe']);
    assert.match(status.textContent, /Ollama installer download opened/);
  } finally {
    probe.cleanup();
  }
});

test('Assistant groups Ask AI, Agents and Memory as peer views', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  for (const tab of ['chat', 'agents', 'knowledge', 'memory']) {
    assert.match(html, new RegExp(`data-assistant-tab="${tab}"`));
    assert.match(html, new RegExp(`data-assistant-view="${tab}"`));
  }
  assert.match(html, /<button[^>]*aria-expanded="false"[^>]*aria-controls="aa-authorise-body"/);
  assert.match(html, /<div id="aa-authorise-body" class="aa-disclosure-body" hidden>/);
  assert.match(html, /id="aa-agents-body"/);
  assert.doesNotMatch(html, /<div id="aa-agents-body"[^>]*hidden/, 'the active grant list is part of the Agents view, not another accordion');
  assert.ok(html.indexOf('id="assistant-knowledge"') < html.indexOf('id="knowledge-document-list"'), 'the local knowledge library belongs to the Knowledge view');
  assert.ok(html.indexOf('id="assistant-memory"') < html.indexOf('id="aa-memory-body"'), 'Work Memory belongs to the Memory view');
  assert.ok(html.indexOf('id="assistant-agents"') < html.indexOf('id="aa-agents-body"'), 'agent grants belong to the Agents view');
  assert.match(html, /id="aa-approvals-section" class="aa-section aa-approvals hidden"/);
  assert.match(html, /id="aa-result" class="aa-section hidden"/);
  assert.match(html, /<\/div>\s*<span id="mcp-attach-status" class="editor-test-status" role="status"/);
});

test('scrollback slider previews capacity and commits it to every terminal', async () => {
  const handlers = {};
  const slider = {
    value: '30000',
    attributes: {},
    setAttribute(name, value) { this.attributes[name] = value; },
    addEventListener(name, handler) { handlers[name] = handler; },
  };
  const lines = { textContent: '' };
  const memory = { textContent: '' };
  const probe = bootRenderer({
    elements: {
      'setting-scrollback': () => slider,
      'setting-scrollback-lines': () => lines,
      'setting-scrollback-memory': () => memory,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      state.profile = { settings: {} };
      xterm = { options: {} };
      terminalMap.clear();
      terminalMap.set('other', { xterm: { options: {} } });
    `);
    let saves = 0;
    probe.sandbox.saveProfile = async () => { saves += 1; };
    probe.call('applyAppSettings', {});
    assert.equal(slider.value, '30000');
    assert.equal(lines.textContent, '30,000 lines');
    assert.equal(memory.textContent, '210');
    assert.equal(probe.read('xterm.options.scrollback'), 33000,
      'xterm receives the prompt threshold plus its reserved rows');
    assert.equal(saves, 0);

    slider.value = '16000';
    handlers.input();
    assert.equal(lines.textContent, '16,000 lines');
    assert.equal(memory.textContent, '112');
    assert.equal(slider.attributes['aria-valuetext'], '16,000 lines');
    assert.equal(probe.read('xterm.options.scrollback'), 33000, 'drag only previews');
    assert.equal(saves, 0);
    handlers.change();
    assert.equal(probe.read('state.profile.settings.scrollback'), 16000);
    assert.equal(probe.read('xterm.options.scrollback'), 17600);
    assert.equal(probe.read("terminalMap.get('other').xterm.options.scrollback"), 17600);
    assert.equal(saves, 1);

    probe.call('applyAppSettings', { scrollback: 4321 });
    assert.equal(slider.value, '4321', 'saved non-step-aligned values are preserved');
    assert.equal(lines.textContent, '4,321 lines');
    assert.equal(memory.textContent, '30');
    assert.equal(probe.read('xterm.options.scrollback'), 5321);
    assert.equal(saves, 1, 'loading a profile must not save it again');

    for (const [value, expected, capacity] of [
      ['1', 1000, 2000],
      ['999999', 200000, 220000],
      ['invalid', 30000, 33000],
    ]) {
      slider.value = value;
      handlers.change();
      assert.equal(slider.value, String(expected));
      assert.equal(probe.read('state.profile.settings.scrollback'), expected);
      assert.equal(probe.read('xterm.options.scrollback'), capacity);
    }
    assert.deepEqual(probe.failures, []);
  } finally {
    probe.cleanup();
  }
});

test('scrollback markup provides an accessible slider and exact line output', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const slider = html.match(/<input id="setting-scrollback"[^>]+>/)?.[0];
  assert.ok(slider);
  for (const attribute of [
    'type="range"', 'value="30000"', 'min="1000"', 'max="200000"', 'step="1"',
    'aria-labelledby="setting-scrollback-label"',
    'aria-describedby="setting-scrollback-description"',
  ]) {
    assert.ok(slider.includes(attribute), `slider missing ${attribute}`);
  }
  assert.match(html, /<output id="setting-scrollback-lines" for="setting-scrollback">30,000 lines<\/output>/);
});

test('every mode panel can be shown by its is-active rule', () => {
  // .panel is display:none at rest, so a mode whose active rule never sets a
  // display stays blank when the rail switches to it — the rail lights up and
  // the workspace keeps showing nothing. iPerf3 shipped that way once; assert
  // every panel declared in the markup rather than the one that broke.
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const panels = Array.from(html.matchAll(/\bdata-panel="([^"]+)"/g), (match) => match[1]);
  assert.ok(panels.length > 0, 'index.html declares no mode panels');
  // Every sheet index.html links, in order: a mode's rules may live in its own
  // file (iPerf3 does), and the test is about the page as a whole, not about
  // which file a rule happens to sit in.
  const sheets = Array.from(
    html.matchAll(/<link[^>]+rel="stylesheet"[^>]+href="\.\/([^"]+)"/g),
    (match) => match[1].replace(/^node_modules\/.*$/, ''),
  ).filter((href) => href.endsWith('.css'));
  const rules = new Map();
  for (const sheet of sheets) {
    for (const [selector, declarations] of baseCssRules(fs.readFileSync(path.join(appRoot, sheet), 'utf8'))) {
      rules.set(selector, declarations);
    }
  }
  const missing = panels.filter((name) => {
    const rule = rules.get(`.panel[data-panel="${name}"].is-active`);
    return !rule || !rule.get('display');
  });
  assert.deepEqual(missing, [], `panels with no .is-active display rule: ${missing.join(', ')}`);
});

test('every element id the renderer looks up exists in index.html', () => {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const renderer = fs.readFileSync(path.join(appRoot, 'renderer.js'), 'utf8');

  const htmlIds = new Set(Array.from(html.matchAll(/\bid="([^"]+)"/g), (m) => m[1]));
  const wanted = new Set(Array.from(renderer.matchAll(/getElementById\(['"]([^'"]+)['"]\)/g), (m) => m[1]));

  // Pre-existing lookups that resolve to nothing; they are all guarded with
  // optional chaining. Kept as an allowlist so this test still catches new ones.
  const KNOWN_MISSING = new Set(['capture-session', 'editor-toast', 'mode-group']);

  const missing = Array.from(wanted).filter((id) => !htmlIds.has(id) && !KNOWN_MISSING.has(id));
  assert.deepEqual(missing, [], `ids referenced but absent from index.html: ${missing.join(', ')}`);
});

// ── Track rail ────────────────────────────────────────────────────────
//
// The tests below drive the real pipeline (logMonitorAddKeyword -> FeedRaw ->
// renderTrackRail) against a fake terminal and rail. They exist because the
// rail shipped invisible and mis-positioned while a geometry-only harness said
// it was fine: the deadlock only reproduces when `getBoundingClientRect` honours
// `display: none`, and the row mapping only matters for chunks spanning more
// than one line.

/** A real control element, so bindUi() can actually attach to it. */
function fakeInput(value, prop = 'value') {
  return {
    [prop]: value,
    addEventListener() {},
    setAttribute() {},
    classList: { add() {}, remove() {}, contains: () => false },
    style: {},
  };
}

/** A recording element, close enough to a real one for renderTrackRail. */
function fakeElement(tag) {
  return {
    tagName: String(tag).toUpperCase(),
    className: '',
    title: '',
    type: '',
    style: {},
    children: [],
    attributes: {},
    handlers: {},
    appendChild(child) { this.children.push(child); return child; },
    append(...nodes) { nodes.filter(Boolean).forEach((n) => this.children.push(n)); },
    insertBefore(child) { this.children.push(child); return child; },
    remove() {},
    querySelector: () => null,
    querySelectorAll: () => [],
    setAttribute(name, value) { this.attributes[name] = value; },
    addEventListener(event, handler) { this.handlers[event] = handler; },
  };
}

/**
 * A fake terminal that actually models the buffer.
 *
 * `write()` lays text into rows, wrapping at `cols` and flagging continuation
 * rows with `isWrapped` the way xterm does, and advances the cursor. That
 * matters: the hit row mapping reads `isWrapped` to find where each logical line
 * begins, so a fake that reports every row as unwrapped would let a broken walk
 * pass. `registerMarker()` reports the row the cursor is on, which is what makes
 * a marker taken before a write pin that write's first row.
 */
function fakeTrackTerminal({ rows = 24, cols = 40, viewportY = 0, rowsTop = 125, rowsHeight = 480 } = {}) {
  const rowsEl = {
    getBoundingClientRect: () => ({ top: rowsTop, left: 0, width: 700, height: rowsHeight, right: 700, bottom: rowsTop + rowsHeight }),
  };
  const bufferRows = [];
  let cursorX = 0;
  let cursorY = 0;

  const buffer = {
    viewportY,
    baseY: 0,
    get length() { return bufferRows.length; },
    get cursorY() { return cursorY; },
    get cursorX() { return cursorX; },
    getLine: (index) => (bufferRows[index] ? { ...bufferRows[index] } : undefined),
  };

  return {
    rows,
    element: { querySelector: (sel) => (sel === '.xterm-rows' ? rowsEl : null) },
    buffer: { active: buffer },
    registerMarker: (offset = 0) => {
      const marker = {
        line: buffer.baseY + cursorY + offset,
        dispose() { marker.line = -1; },
      };
      return marker;
    },
    /** Applies a write: emits text into rows, wrapping past `cols`. */
    write(text) {
      for (const ch of String(text)) {
        if (ch === '\n') {
          cursorY += 1;
          cursorX = 0;
          if (!bufferRows[cursorY]) { bufferRows[cursorY] = { text: '', isWrapped: false }; }
          continue;
        }
        if (ch === '\r') { cursorX = 0; continue; }
        if (cursorX >= cols) {
          cursorY += 1;
          cursorX = 0;
          bufferRows[cursorY] = { text: '', isWrapped: true };
        }
        if (!bufferRows[cursorY]) { bufferRows[cursorY] = { text: '', isWrapped: false }; }
        bufferRows[cursorY].text += ch;
        cursorX += 1;
      }
    },
  };
}

/** Records innerHTML so a test can assert on what the hit list rendered. */
function fakeHtmlElement() {
  return {
    innerHTML: '',
    textContent: '',
    classList: { add() {}, remove() {}, contains: () => false },
    querySelectorAll: () => [],
    addEventListener() {},
    setAttribute() {},
    style: {},
  };
}

/** The rail as the browser models it: `display: none` collapses the box to 0x0. */
function fakeTrackRail() {
  const classes = new Set(['track-rail', 'hidden']);
  const rail = {
    classList: {
      add: (c) => classes.add(c),
      remove: (c) => classes.delete(c),
      contains: (c) => classes.has(c),
      has: (c) => classes.has(c),
    },
    style: {},
    children: [],
    clientHeight: 700,
    appendChild(child) { this.children.push(child); return child; },
    append(...nodes) { nodes.filter(Boolean).forEach((n) => this.children.push(n)); },
    setAttribute() {},
    addEventListener() {},
    getBoundingClientRect() {
      if (classes.has('hidden')) {
        return { top: 0, left: 0, width: 0, height: 0, right: 0, bottom: 0 };
      }
      return { top: 100, left: 1371, width: 18, height: 700, right: 1389, bottom: 800 };
    },
  };
  // Clearing textContent is how the rail is emptied before each render.
  Object.defineProperty(rail, 'textContent', {
    get() { return ''; },
    set() { rail.children.length = 0; },
  });
  return rail;
}

/**
 * Boots the renderer with the rail, the hit list and the keyword inputs as
 * observable elements, and a fake terminal wired into logMonitorActiveTerminal.
 *
 * `markerRow` is how much output is already on screen before the tracked stream
 * starts: it advances the fake cursor so the first tracked write lands on that
 * row, which is what a marker registered before the write pins.
 */
function bootTrackRail({ markerRow = 4, cols = 40, hits = null } = {}) {
  const rail = fakeTrackRail();
  const hitList = hits || fakeHtmlElement();
  const probe = bootRenderer({
    elements: {
      'track-rail': () => rail,
      'track-hits': () => hitList,
      'log-monitor-keyword-input': () => fakeInput('MARK'),
      'log-monitor-group-name': () => fakeInput(''),
      'log-monitor-group-color': () => fakeInput('#ff4d4f'),
      'log-monitor-is-regex': () => fakeInput(false, 'checked'),
      'log-monitor-case-sensitive': () => fakeInput(false, 'checked'),
      'log-monitor-context-window': () => fakeInput('1'),
    },
  });
  const term = fakeTrackTerminal({ cols });
  // Pre-existing output, so the buffer does not start at row 0.
  if (markerRow > 0) { term.write(`${'\r\n'.repeat(markerRow)}`); }
  probe.term = term;
  probe.rail = rail;
  probe.hits = hitList;
  probe.sandbox.logMonitorActiveTerminal = () => term;
  probe.sandbox.activeTerminalEntry = () => ({ xterm: term });
  probe.sandbox.document.createElement = (tag) => fakeElement(tag);

  // Mirrors flushTerminalDataQueue: the chunk is opened BEFORE the write so its
  // marker pins the row the write starts on, and the tracker is fed once xterm
  // has applied it, when the buffer says where each line landed.
  probe.feed = (text) => {
    probe.call('logMonitorAddKeyword');
    const chunk = probe.call('logMonitorBeginChunk', term);
    term.write(text);
    probe.call('logMonitorFeedRaw', text, chunk);
    return chunk;
  };
  return probe;
}

test('a hit reports the row the terminal gutter numbers', () => {
  const probe = bootTrackRail({ markerRow: 4 });
  try {
    probe.feed('before\r\nMARK here\r\nafter');
    probe.call('renderTrackHits');

    // The hit is the second line of the chunk, and the chunk started on row 4,
    // so it sits on row 5 — gutter line 6.
    assert.match(probe.hits.innerHTML, /L6/, `hit list showed:\n${probe.hits.innerHTML}`);
  } finally {
    probe.cleanup();
  }
});

test('a wrapped line advances the row number, keeping hits aligned with the gutter', () => {
  // The regression: the monitor counted logical lines off the text stream while
  // the gutter numbers buffer rows. A line long enough to wrap occupies two
  // gutter rows, so every later number drifted; here "MARK" is the second
  // logical line but the third gutter row.
  const probe = bootTrackRail({ markerRow: 0, cols: 10 });
  try {
    probe.feed('0123456789ABCDEFGHIJ\r\nMARK\r\n');
    probe.call('renderTrackHits');

    assert.match(probe.hits.innerHTML, /L3/, `hit list showed:\n${probe.hits.innerHTML}`);
  } finally {
    probe.cleanup();
  }
});

test('a hit assembled across writes is fed once, as one complete line', () => {
  const probe = bootTrackRail({ markerRow: 0 });
  try {
    // The transport splits wherever it likes; the keyword only exists in the
    // reassembled line, so feeding fragments as lines would miss it entirely.
    probe.feed('MAR');
    probe.feed('K here\r\n');
    probe.call('renderTrackHits');

    assert.match(probe.hits.innerHTML, /L1/, `hit list showed:\n${probe.hits.innerHTML}`);
  } finally {
    probe.cleanup();
  }
});

test('logMonitorLineStartRows finds one start row per logical line', () => {
  const probe = bootTrackRail();
  try {
    // Row 1 is a wrapped continuation, so it starts nothing.
    const buffer = {
      getLine: (index) => ([{ isWrapped: false }, { isWrapped: true }, { isWrapped: false }][index]),
    };
    assert.deepEqual([...probe.call('logMonitorLineStartRows', buffer, 0, 2, false)], [0, 2]);
    assert.deepEqual(
      [...probe.call('logMonitorLineStartRows', buffer, 0, 2, true)],
      [2],
      'a write continuing a line from an earlier chunk starts nothing on its first row',
    );
    assert.deepEqual([...probe.call('logMonitorLineStartRows', buffer, 5, 4, false)], [], 'an empty span yields nothing');
    assert.deepEqual([...probe.call('logMonitorLineStartRows', null, 0, 2, false)], [], 'no buffer yields nothing');
  } finally {
    probe.cleanup();
  }
});

test('a hit whose buffer is gone reports as stale instead of jumping', () => {
  const probe = bootTrackRail({ markerRow: 4 });
  try {
    probe.feed('before\r\nMARK here\r\nafter');
    // Dropping the markers stands in for the terminal being destroyed: rows
    // resolve to -1, which is what the hit list marks `is-stale`.
    probe.call('logMonitorDisposeMarkers');
    probe.call('renderTrackHits');

    assert.match(probe.hits.innerHTML, /is-stale/, `hit list showed:\n${probe.hits.innerHTML}`);
    assert.match(probe.hits.innerHTML, /L—/, 'a stale hit should not print a line number it cannot back');
  } finally {
    probe.cleanup();
  }
});

test('renderTrackRail aligns markers to terminal rows when the whole buffer fits', () => {
  const probe = bootTrackRail();
  try {
    probe.feed('before\r\nMARK here\r\nafter');
    probe.call('renderTrackRail');

    // Regression: measuring while `hidden` (display:none) yields a 0-height box,
    // which used to re-hide the rail on every render — permanently invisible.
    assert.equal(probe.rail.classList.contains('hidden'), false, 'rail should be visible once there is a hit');

    assert.equal(probe.rail.children.length, 1);
    const [block] = probe.rail.children;
    assert.equal(block.className, 'track-marker');
    assert.equal(parseFloat(block.style.top), 25 + 5 * 20);
    assert.equal(parseFloat(block.style.height), 20);
    assert.equal(block.title, 'L6 · MARK\nMARK here');
    assert.equal(block.type, 'button');

    probe.term.buffer.active.viewportY = 4;
    probe.call('renderTrackRail');
    assert.equal(parseFloat(probe.rail.children[0].style.top), 25 + 5 * 20,
      'scrolling does not move a marker on the whole-buffer overview');
    probe.term.buffer.active.viewportY = 6;
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.length, 1, 'an offscreen hit stays visible on the overview rail');
    assert.equal(parseFloat(probe.rail.children[0].style.top), 25 + 5 * 20);
    assert.equal(probe.read('state.logMonitor.matches.length'), 1);
  } finally {
    probe.cleanup();
  }
});

test('renderTrackRail stays available without hits and hides only via its switch', () => {
  const probe = bootTrackRail();
  try {
    probe.call('renderTrackRail');
    assert.equal(probe.rail.classList.contains('hidden'), false);
    assert.equal(probe.rail.children.length, 0);
    probe.call('setTerminalMarkersVisible', false);
    probe.call('renderTrackRail');
    assert.equal(probe.rail.classList.contains('hidden'), true);
    assert.equal(probe.rail.children.length, 0);
  } finally {
    probe.cleanup();
  }
});

test('rail maps every retained hit across the full buffer and jumps to offscreen hits', () => {
  const probe = bootTrackRail();
  try {
    probe.feed(('MARK here\r\n').repeat(240));
    const buffer = probe.term.buffer.active;
    buffer.baseY = 221;
    buffer.viewportY = 221;
    probe.read('state.logMonitor.enabled = false');
    probe.call('renderTrackRail');
    const blocks = probe.rail.children.filter((child) => child.className.startsWith('track-marker'));
    assert.equal(blocks.length, 240, 'every retained hit is represented on the global rail');
    assert.equal(probe.rail.children.filter((child) => child.className === 'track-viewport').length, 1,
      'the rail shows the current viewport within the whole buffer');
    assert.ok(parseFloat(blocks[0].style.top) < 100,
      'the oldest hit stays near the top of the whole-buffer rail');
    let target = null;
    probe.sandbox.jumpToTrackMatch = (match) => { target = match; };
    blocks[0].handlers.click({ preventDefault() {}, stopPropagation() {} });
    assert.equal(target, probe.read('state.logMonitor.matches[0]'), 'an offscreen marker still jumps');
    assert.equal(probe.read('state.logMonitor.activeEvent'), target);

    probe.call('setTerminalMarkersVisible', false);
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.length, 0);
    assert.equal(probe.read('state.logMonitor.matches.length'), 240);
    probe.call('setTerminalMarkersVisible', true);
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.filter((child) => child.className.startsWith('track-marker')).length, 240);
    const firstTop = probe.rail.children.find((child) => child.className.startsWith('track-marker')).style.top;
    buffer.viewportY = 0;
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.filter((child) => child.className.startsWith('track-marker')).length, 240);
    assert.equal(probe.rail.children.find((child) => child.className.startsWith('track-marker')).style.top, firstTop,
      'scrolling only moves the viewport band, never the global markers');
    probe.call('logMonitorClear');
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.length, 0);
  } finally {
    probe.cleanup();
  }
});

// ── Sidebar drag ──────────────────────────────────────────────────────
//
// The resize handle clamped its lower bound to zero instead of to
// MIN_SIDEBAR_W, which left the floor dead on the shrink path: the sidebar could
// be squeezed to 131px, and a session row has no way to reflow below the floor
// because its three icon buttons cannot shrink. The retry and remove buttons
// were carried off the right edge and clipped by the drawer's `overflow: hidden`
// rather than being reported anywhere.

/**
 * Drives the real resolver, so the numbers below are its behaviour rather than
 * a restatement of its constants.
 *
 * `fromWidth` of 300 with `delta` sweeping -300..+300 covers every reachable
 * open width, which is how the floor is discovered without hardcoding it.
 */
function sidebarWidthAt(probe, delta, { fromWidth = 300, collapsed = false } = {}) {
  return probe.call('resolveSidebarWidth', { delta, fromWidth, collapsed });
}

/** Narrowest width the resolver hands back with `collapsed: false`. */
function sidebarFloor(probe) {
  let floor = Infinity;
  for (let raw = 0; raw <= 600; raw += 1) {
    const resolved = sidebarWidthAt(probe, raw - 300);
    if (!resolved.collapsed) { floor = Math.min(floor, resolved.width); }
  }
  return floor;
}

/** Widest width the resolver hands back. */
function sidebarCeiling(probe) {
  return sidebarWidthAt(probe, 1e6).width;
}

test('a narrow drag pinches the sidebar to its floor, and further collapses it', () => {
  const probe = bootRenderer();
  try {
    const floor = sidebarFloor(probe);
    assert.ok(Number.isFinite(floor), 'the resolver never produced an open width');

    // Within the open range nothing goes below the floor.
    for (let raw = 131; raw <= 600; raw += 7) {
      const resolved = sidebarWidthAt(probe, raw - 300);
      if (resolved.collapsed) { continue; }
      assert.ok(
        resolved.width >= floor,
        `an open sidebar resolved to ${resolved.width}px, below the ${floor}px floor`,
      );
    }

    // The regression, stated directly: 131px is the squeeze the old clamp
    // allowed, and the row cannot lay out in it.
    const squeezed = sidebarWidthAt(probe, 131 - 300);
    assert.ok(
      squeezed.collapsed || squeezed.width >= 180,
      `131px survived as an open width (${JSON.stringify(squeezed)})`,
    );
  } finally {
    probe.cleanup();
  }
});

// ── Assistant panel drag ──────────────────────────────────────────────
//
// The handle rides the panel's LEFT edge, so the sign is the reverse of the
// sidebar's: pointer left widens. The floor and the layout ceiling both hold,
// and dragging on past the floor folds the panel.

test('dragging the assistant panel handle left widens it, within floor and ceiling', () => {
  const probe = bootRenderer();
  try {
    const at = (delta, maxWidth = 2000) =>
      probe.call('resolveAiPanelWidth', { delta, fromWidth: 320, maxWidth });
    const width = (delta, maxWidth) => {
      const resolved = at(delta, maxWidth);
      assert.equal(resolved.collapsed, false, `delta ${delta} unexpectedly collapsed the panel`);
      return resolved.width;
    };
    assert.equal(width(-100), 420);
    assert.equal(width(100), 260, 'shrinking stops at the floor');
    assert.ok(width(-1e6) <= 900, 'widening stops at the hard ceiling');
    assert.equal(width(-1e6, 500), 500, 'widening stops where the workspace would get too narrow');
    assert.equal(width(-100, 100), 260, 'a cramped layout never forces the panel below its floor');
  } finally {
    probe.cleanup();
  }
});

test('dragging the assistant panel past its floor collapses it', () => {
  const probe = bootRenderer();
  try {
    const at = (delta) => {
      const { collapsed, width } = probe.call('resolveAiPanelWidth', { delta, fromWidth: 320, maxWidth: 2000 });
      return collapsed ? 'collapsed' : width;
    };
    // Between the floor and the snap point the panel holds at the floor...
    assert.equal(at(320 - 200), 260);
    // ...and folds once the pointer travels past it.
    assert.equal(at(320 - 160), 'collapsed');
    assert.equal(at(1e6), 'collapsed');
  } finally {
    probe.cleanup();
  }
});

test('the floor leaves room for a session row: controls, dot, gaps and padding', () => {
  // Summed from the stylesheet rather than restated here, so lowering
  // MIN_SIDEBAR_W below what a row actually needs fails loudly instead of
  // quietly hiding the buttons again.
  const rules = cssRules(fs.readFileSync(path.join(appRoot, 'styles.css'), 'utf8'));
  const px = (selector, property) => {
    const rule = rules.get(selector);
    assert.ok(rule, `styles.css defines no ${selector}; the sidebar floor can no longer be verified`);
    const raw = rule.get(property);
    assert.ok(raw !== undefined, `styles.css ${selector} does not declare ${property}`);
    const match = /^(-?\d+(?:\.\d+)?)px$/.exec(raw);
    assert.ok(match, `${selector} { ${property}: ${raw} } is not a px length`);
    return Number(match[1]);
  };

  // `.session-item`'s padding is a shorthand; the horizontal value is the last.
  const padding = rules.get('.session-item').get('padding').trim().split(/\s+/);
  const paddingX = Number(/(\d+(?:\.\d+)?)px/.exec(padding[padding.length - 1])[1]) * 2;
  // The row's controls: open (↪) and retry (↻) at .icon-btn's minimum, remove
  // (✕) at its own override, plus the gaps between them.
  const controls =
    px('.icon-btn', 'min-width') * 2 + px('.session-delete-btn', 'min-width') + px('.session-actions', 'gap') * 2;
  const rowNeeds =
    paddingX + px('.session-item', 'gap') * 2 + px('.session-status-dot', 'width') + controls;
  // The drawer body's padding sits outside the row but inside the sidebar.
  const required = rowNeeds + px('.drawer-body', 'padding') * 2;

  const probe = bootRenderer();
  try {
    const floor = sidebarFloor(probe);
    // Deliberately not counting the vertical scrollbar the drawer grows under a
    // long list: this is the necessary bound, and the floor is meant to clear it
    // with room to spare rather than sit right on it.
    assert.ok(
      floor >= required,
      `the sidebar floor is ${floor}px but a session row needs ${required}px ` +
        `(padding ${paddingX} + dot + gaps + controls ${controls}); its buttons will be clipped`,
    );
  } finally {
    probe.cleanup();
  }
});

test('the collapse threshold survives the floor, and the width pins between them', () => {
  const probe = bootRenderer();
  try {
    const floor = sidebarFloor(probe);
    // Just above the close threshold but below the floor: open, pinned to floor.
    const pinned = sidebarWidthAt(probe, 131 - 300);
    assert.equal(pinned.collapsed, false, 'the floor must not swallow the collapse threshold');
    assert.equal(pinned.width, floor, 'the width pins to the floor between the two thresholds');

    // At the threshold, and beyond it, the sidebar collapses outright.
    for (const raw of [130, 100, 0, -50]) {
      assert.equal(
        sidebarWidthAt(probe, raw - 300).collapsed,
        true,
        `a drag to ${raw}px should collapse, not squeeze`,
      );
    }
  } finally {
    probe.cleanup();
  }
});

test('reopening a collapsed sidebar needs a deliberate drag and respects both bounds', () => {
  const probe = bootRenderer();
  try {
    // A few pixels of travel must not spring it open.
    const nudged = sidebarWidthAt(probe, 4, { fromWidth: 272, collapsed: true });
    assert.equal(nudged.collapsed, true, 'a small drag should leave a collapsed sidebar collapsed');

    // Past the threshold, the drag applies to the remembered width.
    const opened = sidebarWidthAt(probe, 200, { fromWidth: 272, collapsed: true });
    assert.equal(opened.collapsed, false);
    assert.ok(opened.width > 272, 'the drag distance is applied to the remembered width');

    // However far it is dragged, the ceiling holds.
    assert.equal(sidebarWidthAt(probe, 5000, { fromWidth: 272, collapsed: true }).width, sidebarCeiling(probe));

    // And however little it remembers, the floor holds.
    const reopened = sidebarWidthAt(probe, 24, { fromWidth: 40, collapsed: true });
    assert.equal(reopened.collapsed, false);
    assert.equal(reopened.width, sidebarFloor(probe), 'a reopen below the floor pins to the floor');
  } finally {
    probe.cleanup();
  }
});

/** selector -> declarations, for every rule a stylesheet declares. */
function cssRules(cssText) {
  const source = cssText.replace(/\/\*[\s\S]*?\*\//g, '');
  const rules = new Map();
  const blockPattern = /([^{}]+)\{([^{}]*)\}/g;
  let block;
  while ((block = blockPattern.exec(source)) !== null) {
    const declarations = new Map();
    for (const part of block[2].split(';')) {
      const colon = part.indexOf(':');
      if (colon === -1) { continue; }
      declarations.set(part.slice(0, colon).trim(), part.slice(colon + 1).trim());
    }
    // A selector list may span lines; every name in it takes these declarations,
    // and a later rule overrides an earlier one.
    for (const selector of block[1].split(',')) {
      const name = selector.trim();
      if (name) { rules.set(name, declarations); }
    }
  }
  return rules;
}

// cssRules() keeps the last block for a selector. That is right for reading a
// value, but wrong for asking whether a base rule exists: a responsive override
// later in the file would replace the declarations here with its own. This
// scans top-level rules only and skips at-rules (@media and friends) outright.
function baseCssRules(cssText) {
  const source = cssText.replace(/\/\*[\s\S]*?\*\//g, '');
  const rules = new Map();
  let segmentStart = 0;
  for (let index = 0; index < source.length; index += 1) {
    if (source[index] !== '{') { continue; }
    const selector = source.slice(segmentStart, index).trim();
    let end = index + 1;
    let depth = 0;
    for (; end < source.length; end += 1) {
      if (source[end] === '{') { depth += 1; }
      if (source[end] === '}') {
        if (depth === 0) { break; }
        depth -= 1;
      }
    }
    const body = source.slice(index + 1, end);
    // A nested block means this is an at-rule, not a declaration block.
    if (!body.includes('{')) {
      const declarations = new Map();
      for (const part of body.split(';')) {
        const colon = part.indexOf(':');
        if (colon === -1) { continue; }
        declarations.set(part.slice(0, colon).trim(), part.slice(colon + 1).trim());
      }
      for (const name of selector.split(',')) {
        const key = name.trim();
        if (key) { rules.set(key, declarations); }
      }
    }
    index = end;
    segmentStart = end + 1;
  }
  return rules;
}

// ── Terminal inset ────────────────────────────────────────────────────
//
// The terminal's text inset is measured, not assumed: FitAddon sizes the grid to
// the terminal's parent box minus the terminal's *own* padding. Which box the
// inset sits on is therefore load-bearing, and the gutter has to agree with it —
// that is the one thing these two tests are here to keep true.

test('the terminal is inset by its own padding, never by the slot that wraps it', () => {
  // Parking the inset on `.xterm-slot` instead reads as usable text area: the
  // terminal is fitted a row and a couple of columns larger than it can paint,
  // and the bottom of the last line number is cut off by however much the window
  // height overshoots a whole cell.
  const rules = cssRules(fs.readFileSync(path.join(appRoot, 'styles.css'), 'utf8'));
  const box = (selector) => {
    const rule = rules.get(selector);
    assert.ok(rule, `styles.css defines no ${selector}; the terminal inset can no longer be verified`);
    const raw = (rule.get('padding') || '0px').trim().split(/\s+/);
    assert.ok(
      raw.every((value) => /^(?:0|-?\d+(?:\.\d+)?px)$/.test(value)),
      `${selector} { padding: ${rule.get('padding')} } is not made of px lengths`,
    );
    const [top, right = top, bottom = top, left = right] = raw.map(parseFloat);
    return { top, right, bottom, left };
  };

  const slot = box('.xterm-slot');
  assert.deepEqual(
    slot,
    { top: 0, right: 0, bottom: 0, left: 0 },
    'the slot measures the terminal, so padding on it inflates the fit',
  );

  // The inset the terminal paints with must match the gutter's, or the numbers
  // drift off the rows they name by the difference.
  const terminal = box('.xterm-host .xterm');
  const gutter = box('.xterm-line-numbers');
  assert.deepEqual(
    { top: terminal.top, bottom: terminal.bottom },
    { top: gutter.top, bottom: gutter.bottom },
    'the terminal and the gutter must inset their rows by the same amount',
  );
  assert.ok(terminal.top > 0 && terminal.bottom > 0, 'the terminal lost its inset entirely');
});

// ── Fitting a terminal that is not on screen ──────────────────────────
//
// FitAddon measures the *computed* style of the slot wrapping the terminal. A
// slot in a hidden panel keeps its literal `width: 100%; height: 100%` — the
// percentage never resolves — so `parseInt("100%")` hands FitAddon 100 and it
// fits the terminal to a ten-column grid instead of doing nothing. That reflows
// the whole scrollback into ten-column chunks, and the reflow back cannot rejoin
// every line: the one under the cursor stays split, so a range copy reads
// `root@Open` out of `root@OpenWrt:/#`. Nothing may fit an empty box.

/** A terminal element as the browser models it: no box means `display: none`. */
function fakeFitElement(width, height) {
  return {
    offsetWidth: width,
    offsetHeight: height,
    style: { height: '' },
    querySelector: () => null,
  };
}

/** A terminal whose element has a box only when `visible`. */
function fakeFitTerminal(visible) {
  const fitAddon = { fitted: 0, fit() { this.fitted += 1; } };
  const term = {
    element: fakeFitElement(visible ? 529 : 0, visible ? 645 : 0),
    rows: 45,
    fitAddon,
  };
  return term;
}

test('a terminal in a hidden panel is never fitted to the collapsed box', () => {
  const probe = bootRenderer();
  try {
    const hidden = fakeFitTerminal(false);
    assert.equal(probe.call('terminalHasLayout', hidden), false, 'an empty box is not a layout');

    probe.call('fitAndSnapTerminal', hidden, hidden.fitAddon);
    assert.equal(hidden.fitAddon.fitted, 0, 'fitting the collapsed box reflows the scrollback to ten columns');
    assert.equal(hidden.element.style.height, '', 'a terminal that was not fitted is not snapped either');

    const visible = fakeFitTerminal(true);
    assert.equal(probe.call('terminalHasLayout', visible), true, 'a real box is a layout');
    probe.call('fitAndSnapTerminal', visible, visible.fitAddon);
    assert.equal(visible.fitAddon.fitted, 1, 'a terminal on screen still fits');
  } finally {
    probe.cleanup();
  }
});

test('a fit repaints the settled viewport so a resize cannot leave the lower half stale', () => {
  const probe = bootRenderer();
  try {
    const frames = [];
    probe.sandbox.requestAnimationFrame = (callback) => {
      frames.push(callback);
      return frames.length;
    };
    const term = fakeFitTerminal(true);
    term.cols = 80;
    term.refreshes = [];
    term.refresh = (start, end) => { term.refreshes.push([start, end]); };

    probe.call('fitAndSnapTerminal', term, term.fitAddon);
    assert.equal(term.fitAddon.fitted, 1);
    assert.deepEqual(term.refreshes, [[0, 44]],
      'the visible rows are marked for repaint as soon as the grid is fitted');
    assert.equal(frames.length, 1, 'a second paint follows xterm render work');
    frames.shift()();
    assert.deepEqual(term.refreshes, [[0, 44], [0, 44]],
      'the second paint catches renderer work that landed on the next frame');
  } finally {
    probe.cleanup();
  }
});

test('the dock refits once more after WebView layout has settled', () => {
  const probe = bootRenderer();
  try {
    const frames = [];
    let fits = 0;
    probe.sandbox.requestAnimationFrame = (callback) => {
      frames.push(callback);
      return frames.length;
    };
    probe.sandbox.fitAllTerminals = () => { fits += 1; };

    probe.call('scheduleAnalysisDockRefit');
    assert.equal(frames.length, 1);
    frames.shift()();
    assert.equal(fits, 1);
    assert.equal(frames.length, 1, 'a second frame measures the settled dock height');
    frames.shift()();
    assert.equal(fits, 2);
    assert.equal(frames.length, 0);
  } finally {
    probe.cleanup();
  }
});

test('a terminal that is not laid out yet is not fitted at creation', () => {
  // Session slots are created hidden and only get a box once the session is
  // activated, so creation must not fit — otherwise every new session starts on
  // a ten-column grid and the first lines arrive pre-wrapped.
  const probe = bootRenderer();
  try {
    const term = fakeFitTerminal(false);
    probe.call('fitAndSnapTerminal', term, term.fitAddon);
    assert.equal(term.fitAddon.fitted, 0);
    assert.equal(probe.call('terminalHasLayout', { element: null }), false, 'a terminal with no element has no layout');
  } finally {
    probe.cleanup();
  }
});

test('clipboard shortcuts in editable fields never reach the terminal', async (t) => {
  for (const platform of ['linux', 'win32', 'darwin']) {
    const probe = bootRenderer({ platform });
    t.after(() => probe.cleanup());
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read('els.xtermHost').contains = () => false;
    const actions = [];
    probe.sandbox.activeTerminalHasSelection = () => true;
    probe.sandbox.runTerminalClipboardAction = (action) => { actions.push(action); return true; };
    const targets = [
      { tagName: 'INPUT', type: 'text' },
      { tagName: 'INPUT', type: 'password' },
      { tagName: 'TEXTAREA' },
      { tagName: 'SPAN', isContentEditable: true },
    ];
    for (const target of targets) {
      for (const combo of [
        { key: 'c' }, { key: 'x' }, { key: 'v' }, { key: 'a' },
        { key: 'c', shiftKey: true }, { key: 'x', shiftKey: true },
        { key: 'v', shiftKey: true }, { key: 'a', shiftKey: true },
        { key: 'Insert', shiftKey: true, ctrlKey: false, metaKey: false },
      ]) {
        let prevented = false;
        const event = {
          target, ctrlKey: platform !== 'darwin', metaKey: platform === 'darwin',
          ...combo,
          preventDefault() { prevented = true; },
        };
        for (const handler of probe.documentHandlers.get('keydown')) { handler(event); }
        assert.equal(prevented, false, `${platform}: ${target.tagName} ${JSON.stringify(combo)}`);
      }
    }
    assert.deepEqual(actions, [], `${platform}: even a stale terminal selection must not claim field editing`);
  }
});

test('terminal helper textarea retains terminal clipboard shortcuts and device control keys', async (t) => {
  for (const platform of ['linux', 'win32', 'darwin']) {
    const target = { tagName: 'TEXTAREA' };
    const probe = bootRenderer({ platform });
    t.after(() => probe.cleanup());
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read('els.xtermHost').contains = (node) => node === target;
    const actions = [];
    let hasSelection = true;
    probe.sandbox.activeTerminalHasSelection = () => hasSelection;
    probe.sandbox.runTerminalClipboardAction = (action) => { actions.push(action); return true; };
    const dispatch = (combo) => {
      let prevented = false;
      const event = {
        target, ctrlKey: platform !== 'darwin', metaKey: platform === 'darwin',
        ...combo,
        preventDefault() { prevented = true; },
      };
      for (const handler of probe.documentHandlers.get('keydown')) { handler(event); }
      return prevented;
    };
    assert.equal(dispatch({ key: 'c' }), true);
    for (const key of ['c', 'x', 'v', 'a']) {
      assert.equal(dispatch({ key, shiftKey: platform === 'linux' }), true);
    }
    assert.equal(dispatch({ key: 'Insert', shiftKey: true, ctrlKey: false, metaKey: false }), true);
    assert.deepEqual(actions, ['copy', 'copy', 'cut', 'paste', 'select-all', 'paste']);
    actions.length = 0;
    hasSelection = false;
    assert.equal(dispatch({ key: 'c' }), false, 'no selection leaves interrupt with the device');
    if (platform === 'linux') {
      for (const key of ['x', 'v', 'a']) { assert.equal(dispatch({ key }), false); }
    }
    assert.deepEqual(actions, []);
  }
});

// ── Terminal text zoom ────────────────────────────────────────────────

test('zoom keys map to actions, and every other key does not', () => {
  const probe = bootRenderer();
  try {
    const zoom = (event) => probe.call('resolveTerminalZoomAction', event);
    const withCtrl = (key, extra) => ({ key, ctrlKey: true, altKey: false, ...extra });

    // Ctrl+Shift+= reports '+', so the key the user thinks of as Ctrl++ arrives
    // as either spelling depending on the keyboard.
    assert.equal(zoom(withCtrl('=')), 'in');
    assert.equal(zoom(withCtrl('+', { shiftKey: true })), 'in');
    assert.equal(zoom(withCtrl('Add')), 'in', 'numpad plus');
    assert.equal(zoom(withCtrl('-')), 'out');
    assert.equal(zoom(withCtrl('_', { shiftKey: true })), 'out', 'Ctrl+Shift+- reports _');
    assert.equal(zoom(withCtrl('Subtract')), 'out', 'numpad minus');
    assert.equal(zoom(withCtrl('0')), 'reset');

    // Bare = and - belong to the device. Swallowing them would eat keystrokes
    // out of the middle of an AT command.
    assert.equal(zoom({ key: '=', ctrlKey: false }), null);
    assert.equal(zoom({ key: '-', ctrlKey: false }), null);
    assert.equal(zoom({ key: '=', ctrlKey: true, altKey: true }), null, 'Alt+Ctrl+= is the window manager');
    assert.equal(zoom(withCtrl('k')), null, 'Ctrl+K focuses the composer, it is not a zoom');
    assert.equal(zoom({}), null);
    assert.equal(zoom(null), null);
  } finally {
    probe.cleanup();
  }
});

test('font size clamps to 8-32 and falls back to the default', () => {
  const probe = bootRenderer();
  try {
    const clamp = (value) => probe.call('clampTerminalFontSize', value);
    assert.equal(clamp(12), 12);
    assert.equal(clamp(2), 8);
    assert.equal(clamp(400), 32);
    assert.equal(clamp(14.8), 14);
    assert.equal(clamp('16'), 16, 'the settings input hands the value over as a string');
    assert.equal(clamp('big'), 12);
    assert.equal(clamp(undefined), 12);
    // 0 is the VS Code extension's "inherit from the host editor" sentinel.
    // The desktop app has no host to inherit from, so it means nothing here.
    assert.equal(clamp(0), 12);
  } finally {
    probe.cleanup();
  }
});

test('a font change reaches every live terminal, hidden ones included', () => {
  const probe = bootRenderer();
  try {
    probe.read([
      'globalThis.__zoomTerms = [',
      '  { options: { fontSize: 12 }, element: { offsetWidth: 100, offsetHeight: 100, style: {} }, rows: 40 },',
      '  { options: { fontSize: 12 }, element: { offsetWidth: 0, offsetHeight: 0, style: {} }, rows: 40 },',
      '];',
      "terminalMap.set('visible', { xterm: globalThis.__zoomTerms[0], xtermFit: { fit() {} } });",
      "terminalMap.set('hidden', { xterm: globalThis.__zoomTerms[1], xtermFit: { fit() {} } });",
    ].join('\n'));

    probe.call('applyTerminalFontSizeToTerminals', 20);

    // The hidden one is updated too: it is not fitted here, but it has to carry
    // the new size so its resize observer fits it correctly when it is shown.
    // Array.from() because the value comes back from another realm, where the
    // Array prototype is not the one deepStrictEqual compares against.
    const sizes = Array.from(probe.read('globalThis.__zoomTerms.map((t) => t.options.fontSize)'));
    assert.deepEqual(sizes, [20, 20]);
    assert.equal(probe.read('terminalMap.get("visible").xterm.options.fontSize'), 20);
  } finally {
    probe.cleanup();
  }
});

// ── Go to line ────────────────────────────────────────────────────────
//
// Gutter numbers are buffer rows + 1, so these tests pin the two things that
// make a jump land where the user pointed: the scroll target (centred, clamped
// to the retained buffer) and the landing-row overlay following `viewportY`
// rather than a row index measured once at jump time.

/** An element whose classes, value and focus a test can assert on. */
function fakeObservableElement(extra = {}) {
  const classes = new Set();
  return {
    classes,
    value: '',
    textContent: '',
    innerHTML: '',
    // Real enough for `style.top = …` and for the custom-property writes the
    // gutter does to keep its rows aligned with the terminal's.
    style: { setProperty() {}, removeProperty() {} },
    offsetWidth: 190,
    offsetHeight: 160,
    scrollHeight: 0,
    clientHeight: 0,
    classList: {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
      toggle: (name, on) => (on ? classes.add(name) : classes.delete(name)),
    },
    appendChild(child) { return child; },
    setAttribute() {},
    getAttribute: () => null,
    addEventListener() {},
    querySelector: () => null,
    querySelectorAll: () => [],
    focus() { this.focused = true; },
    select() { this.selected = true; },
    getBoundingClientRect: () => ({ top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0 }),
    ...extra,
  };
}

/**
 * A terminal that records where a jump scrolled it and moves `viewportY` there.
 * `markers` is what `registerMarker` handed out, so a test can inspect the row a
 * mark was pinned to and drive it the way the real buffer would.
 */
function fakeJumpTerminal({ rows = 20, length = 200, rowsTop = 125, rowsHeight = 300, lineTexts = {} } = {}) {
  const rowsEl = {
    getBoundingClientRect: () => ({ top: rowsTop, left: 0, width: 700, height: rowsHeight, right: 700, bottom: rowsTop + rowsHeight }),
  };
  const markers = [];
  return {
    rows,
    scrolledTo: null,
    markers,
    element: { querySelector: (sel) => (sel === '.xterm-rows' ? rowsEl : null) },
    buffer: {
      active: {
        length,
        baseY: length - rows,
        viewportY: 0,
        cursorY: rows - 1,
        getLine: (row) => (row in lineTexts ? { translateToString: () => lineTexts[row] } : undefined),
      },
    },
    scrollToLine(line) {
      this.scrolledTo = line;
      this.buffer.active.viewportY = Math.max(0, Math.min(this.buffer.active.baseY, line));
    },
    // Mirrors xterm: the marker is created on `ybase + y + offset` and is then
    // maintained by the buffer — shifted when lines arrive or leave in front of
    // it, disposed once its row is gone.
    registerMarker(offset) {
      const active = this.buffer.active;
      const marker = {
        offset,
        line: active.baseY + active.cursorY + offset,
        disposed: false,
        disposeListeners: [],
        onDispose(cb) { marker.disposeListeners.push(cb); },
        dispose() {
          if (marker.disposed) { return; }
          marker.disposed = true;
          marker.line = -1;
          for (const cb of marker.disposeListeners) { cb(); }
        },
      };
      markers.push(marker);
      return marker;
    },
  };
}

/** The log kept running: the buffer is full, so the oldest lines fall off the
 *  front and everything anchored to them shifts down with them. */
function scrollFakeBuffer(term, count) {
  const active = term.buffer.active;
  active.baseY = Math.max(0, active.baseY - count);
  active.viewportY = Math.max(0, Math.min(active.baseY, active.viewportY - count));
  for (const marker of term.markers) {
    if (marker.disposed) { continue; }
    marker.line -= count;
    if (marker.line < 0) { marker.dispose(); }
  }
}

/** Boots the renderer with the go-to-line chrome as observable elements. */
function bootLineJump(termOptions) {
  const bar = fakeObservableElement();
  const input = fakeObservableElement();
  const range = fakeObservableElement();
  const marker = fakeObservableElement();
  const menu = fakeObservableElement();
  const gutter = fakeObservableElement();
  const rail = fakeTrackRail();
  const host = fakeObservableElement({ contains: () => false });
  const probe = bootRenderer({
    elements: {
      'line-jump-bar': () => bar,
      'line-jump-input': () => input,
      'line-jump-range': () => range,
      'line-jump-marker': () => marker,
      'line-context-menu': () => menu,
      'xterm-line-numbers': () => gutter,
      'track-rail': () => rail,
      'xterm-host': () => host,
    },
  });
  const term = fakeJumpTerminal(termOptions);
  probe.term = term;
  probe.bar = bar;
  probe.input = input;
  probe.range = range;
  probe.marker = marker;
  probe.menu = menu;
  probe.gutter = gutter;
  probe.rail = rail;
  // The jump pipeline resolves its terminal through the active-session lookup,
  // which the stub DOM never populates.
  probe.sandbox.activeTerminalEntry = () => ({ xterm: term });
  // `appendTerminal` is a top-level declaration, so it lands on the contextified
  // global and a test can listen to what the renderer tells the user.
  probe.notices = [];
  probe.sandbox.appendTerminal = (message) => { probe.notices.push(String(message)); };
  // The gutter's markup is only rewritten when it changes, and the boot path may
  // already have painted once.
  probe.renderGutter = (viewportY) => {
    probe.term.buffer.active.viewportY = viewportY;
    probe.call('renderLiveLineNumbers');
  };
  return probe;
}

test('session gutter follows the first visible fit without device data or keyboard input', async () => {
  const probe = bootLineJump({ rows: 24, length: 34 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const term = probe.term;
    const events = {};
    const frames = [];
    const observers = [];
    let panelVisible = false;
    let slot;
    term.element = {
      style: { height: '' },
      get offsetWidth() { return panelVisible && slot.style.display !== 'none' ? 800 : 0; },
      get offsetHeight() { return panelVisible && slot.style.display !== 'none' ? 680 : 0; },
      querySelector: () => null,
    };
    term.onRender = (callback) => { events.render = callback; };
    term.onResize = (callback) => { events.resize = callback; };
    term.onScroll = (callback) => { events.scroll = callback; };
    term.onWriteParsed = (callback) => { events.write = callback; };
    term.open = () => {};
    term.loadAddon = (addon) => { addon.term = term; };
    term.onSelectionChange = () => {};
    term.onData = () => {};
    term.write = () => {};
    term.writeln = () => {};
    probe.sandbox.Terminal = function () { return term; };
    probe.sandbox.FitAddon = class {
      fit() {
        this.term.rows = 34;
        events.resize();
      }
    };
    probe.sandbox.ResizeObserver = class {
      constructor(callback) { observers.push(callback); }
      observe() {}
      disconnect() {}
    };
    probe.sandbox.document.createElement = () => {
      slot = fakeObservableElement();
      return slot;
    };
    probe.sandbox.requestAnimationFrame = (callback) => {
      frames.push(callback);
      return frames.length;
    };
    const flushFrames = () => {
      const pending = frames.splice(0);
      pending.forEach((callback) => callback());
    };

    probe.call('createSessionTerminal', 'quiet-serial', '/dev/ttyUSB0');
    probe.call('activateSessionTerminal', 'quiet-serial');
    flushFrames();
    assert.equal(term.rows, 24, 'a panel without layout retains the default grid');
    assert.equal((probe.gutter.innerHTML.match(/data-line-no=/g) || []).length, 24);

    panelVisible = true;
    observers[0]();
    flushFrames();
    assert.equal(term.rows, 34);
    assert.equal((probe.gutter.innerHTML.match(/data-line-no=/g) || []).length, 34,
      'the resize event must repaint every row without waiting for serial output');
    assert.match(probe.gutter.innerHTML, /data-line-no="34"/);

    term.buffer.active.viewportY = 5;
    events.render();
    flushFrames();
    assert.match(probe.gutter.innerHTML, /data-line-no="39"/,
      'session render events must also keep viewport numbering current');
    term.buffer.active.viewportY = 10;
    events.scroll();
    flushFrames();
    assert.match(probe.gutter.innerHTML, /data-line-no="44"/,
      'scrolling must refresh the gutter without depending on a render event');
    term.buffer.active.viewportY = 12;
    events.write();
    flushFrames();
    assert.match(probe.gutter.innerHTML, /data-line-no="46"/,
      'parsed writes must refresh anchored marks even without a render event');
  } finally {
    probe.cleanup();
  }
});

test('goToTerminalLine centres the target and clamps to the retained buffer', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('goToTerminalLine', 100);
    assert.equal(probe.term.scrolledTo, 100 - 1 - 10, 'the target sits at the middle of the viewport');

    probe.call('goToTerminalLine', 1);
    assert.equal(probe.term.scrolledTo, 0, 'the first line cannot scroll above the top');

    // Past the end of the scrollback the landing is the last row of the buffer,
    // and never a scroll beyond what xterm can show.
    probe.call('goToTerminalLine', 9999);
    assert.equal(probe.term.scrolledTo, probe.term.buffer.active.baseY);
  } finally {
    probe.cleanup();
  }
});

test('the go-to-line bar reports the buffer range, validates, then jumps', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('openLineJumpBar', 0);
    assert.equal(probe.bar.classes.has('hidden'), false, 'the bar opens');
    assert.equal(probe.range.textContent, '1 - 200', 'the hint names what can be jumped to');
    assert.ok(probe.input.focused, 'typing goes straight into the field');

    // Junk leaves the bar up and flags the field instead of jumping somewhere
    // arbitrary.
    probe.input.value = '12a';
    probe.call('submitLineJump');
    assert.ok(probe.input.classes.has('is-invalid'));
    assert.equal(probe.bar.classes.has('hidden'), false, 'an invalid entry is not a jump');
    assert.equal(probe.term.scrolledTo, null);

    // A number read off the gutter or a report is accepted in its own form.
    probe.input.value = ' L42 ';
    probe.call('submitLineJump');
    assert.equal(probe.term.scrolledTo, 42 - 1 - 10);
    assert.equal(probe.bar.classes.has('hidden'), true, 'a successful jump closes the bar');
    assert.equal(probe.input.classes.has('is-invalid'), false);

    // Including with the grouping the range hint itself prints.
    assert.equal(probe.call('parseLineJumpInput', '1,500'), 1500);
    assert.equal(probe.call('parseLineJumpInput', '#12'), 12);
    assert.equal(probe.call('parseLineJumpInput', '0'), 0, 'line numbers start at 1');
    assert.equal(probe.call('parseLineJumpInput', '-7'), 0);
  } finally {
    probe.cleanup();
  }
});

test('a repeated Ctrl+G keeps the number already in the field', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('openLineJumpBar', 37);
    assert.equal(probe.input.value, '37', 'the gutter menu seeds the line it was opened on');

    probe.input.value = '128';
    probe.call('openLineJumpBar', 0);
    assert.equal(probe.input.value, '128', 'the bar must not eat a half-typed number');
  } finally {
    probe.cleanup();
  }
});

test('the landing marker tracks its row on screen and hides once it scrolls off', async () => {
  const probe = bootLineJump({ rows: 20, length: 200, rowsTop: 125, rowsHeight: 300 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('goToTerminalLine', 100);
    assert.equal(probe.marker.classes.has('hidden'), false, 'the landing row is painted');
    // 15px rows, viewport starting at row 89: row 99 is the 11th on screen.
    assert.equal(probe.marker.style.top, '275px');
    assert.equal(probe.marker.style.height, '15px');

    // Scrolling away re-renders the gutter, which is what repositions the
    // marker — the row it names is no longer on screen, so it must not be
    // left floating over an unrelated line.
    probe.term.buffer.active.viewportY = 150;
    probe.call('renderLiveLineNumbers');
    assert.equal(probe.marker.classes.has('hidden'), true);
  } finally {
    probe.cleanup();
  }
});

test('the gutter keeps left-click range selection and adds right-click on top', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const events = probe.listeners.get('#xterm-line-numbers');
    assert.ok(events, 'the gutter received listeners');
    assert.ok(events.has('mousedown'), 'left-click drag ranges are still the primary gesture');
    assert.ok(events.has('contextmenu'), 'right-click opens the jump menu');
  } finally {
    probe.cleanup();
  }
});

test('the gutter menu names the line and disables jumps with no buffer', async () => {
  const probe = bootLineJump();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.activeTerminalEntry = () => null;

    probe.call('showLineNumberContextMenu', 30, 40, 17);
    assert.equal(probe.menu.classes.has('hidden'), false, 'the menu opens at the cursor');
    assert.match(probe.menu.innerHTML, /Line 17/);

    // No buffer means nothing to jump to or copy — those entries must be inert
    // rather than pointing at rows that do not exist.
    const disabled = Array.from(probe.menu.innerHTML.matchAll(/data-line-action="([^"]+)"[^>]*disabled/g), (m) => m[1]);
    assert.deepEqual(disabled.sort(), ['copy', 'mark', 'select']);
    assert.match(probe.menu.innerHTML, /data-line-action="goto"/, 'the go-to-line entry stays available');
  } finally {
    probe.cleanup();
  }
});

// ── Line marks ────────────────────────────────────────────────────────
//
// A mark is the answer to "that line went past — where is it now?". These tests
// pin the two things that make it worth trusting: it is anchored to the line
// rather than to a row number (so it moves with the line as the log runs) and it
// is never lost silently (a trimmed buffer says so, a closed session does not).

/** The rows the marks currently sit on, as the renderer resolves them. Built in
 *  this realm so a deep comparison sees this realm's Array prototype. */
function markedRows(probe) {
  return Array.from(probe.call('activeLineMarkEntries'), (entry) => entry.row);
}

test('manual marks share aligned row anchors with the gutter across scrolling and trimming', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.document.createElement = (tag) => fakeElement(tag);
    const mark = probe.call('addLineMark', 100);
    probe.call('updateFooterMarkers');
    assert.equal(probe.read('els.footerMarkers.textContent'), 'Markers 1');
    probe.renderGutter(90);
    probe.call('renderTrackRail');
    let block = probe.rail.children.find((child) => child.className === 'track-marker is-manual');
    assert.ok(block);
    assert.match(block.title, /L100.*Manual mark/);
    assert.equal(parseFloat(block.style.top), 25 + (99 / 200) * 300,
      'the manual mark uses the same whole-buffer scale as Log Monitor hits');
    probe.renderGutter(150);
    probe.call('renderTrackRail');
    block = probe.rail.children.find((child) => child.className === 'track-marker is-manual');
    assert.ok(block, 'an offscreen manual mark remains available on the global rail');
    assert.equal(parseFloat(block.style.top), 25 + (99 / 200) * 300);
    probe.renderGutter(90);
    assert.match(probe.gutter.innerHTML, /class="[^"]*is-marked[^"]*" data-line-no="100"/);
    scrollFakeBuffer(probe.term, 30);
    probe.renderGutter(60);
    probe.call('renderTrackRail');
    block = probe.rail.children.find((child) => child.className === 'track-marker is-manual');
    assert.match(block.title, /L70.*Manual mark/);
    assert.equal(parseFloat(block.style.top), 25 + (69 / 200) * 300,
      'the marker follows its line without depending on the viewport');
    assert.match(probe.gutter.innerHTML, /class="[^"]*is-marked[^"]*" data-line-no="70"/);
    block.handlers.click({ preventDefault() {}, stopPropagation() {} });
    assert.equal(probe.term.scrolledTo, 59);
    assert.equal(probe.call('lineMarkRow', mark), 69);
    probe.call('removeLineMark', mark, { silent: true });
    probe.call('renderTrackRail');
    assert.equal(probe.rail.children.length, 0);
    assert.equal(probe.read('els.footerMarkers.textContent'), 'Markers 0');
  } finally {
    probe.cleanup();
  }
});

test('a mark is pinned to its line, not to the number it was made on', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('addLineMark', 100);
    assert.equal(probe.term.markers.length, 1, 'the buffer handed out a marker');
    // The cursor sits on the last row of the buffer, so a mark 100 lines up is
    // registered 100 rows above it.
    assert.equal(probe.term.markers[0].offset, -100);
    assert.deepEqual(markedRows(probe), [99]);

    // On screen it shows as a mark on the line it was made on.
    probe.renderGutter(90);
    assert.match(probe.gutter.innerHTML, /class="[^"]*is-marked[^"]*" data-line-no="100"/);

    // The log keeps running and the buffer is full: 30 lines fall off the front,
    // so the same content is now the 70th line of the buffer. The mark follows
    // it there instead of staying on the number it was made on.
    scrollFakeBuffer(probe.term, 30);
    assert.deepEqual(markedRows(probe), [69]);
    probe.renderGutter(60);
    assert.match(probe.gutter.innerHTML, /class="[^"]*is-marked[^"]*" data-line-no="70"/);
    assert.doesNotMatch(probe.gutter.innerHTML, /data-line-no="100"/, 'line 100 is not even on screen now');
  } finally {
    probe.cleanup();
  }
});

test('a mark that leaves the buffer is dropped and says what was lost', async () => {
  const probe = bootLineJump({ rows: 20, length: 200, lineTexts: { 99: '  AT+CGMR  ' } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('addLineMark', 100);
    assert.match(probe.notices.join('\n'), /marked line 100 — AT\+CGMR/, 'the mark quotes the line it was made on');

    scrollFakeBuffer(probe.term, 120);
    assert.deepEqual(markedRows(probe), [], 'the mark is gone with the row it named');
    assert.doesNotMatch(probe.gutter.innerHTML, /is-marked/, 'and off the gutter with it');
    const dropped = probe.notices.filter((note) => /mark dropped/.test(note));
    assert.equal(dropped.length, 1, 'a lost mark is reported, not swallowed');
    assert.match(dropped[0], /line 100 "AT\+CGMR"/, 'naming the line and what was on it');
    assert.match(dropped[0], /scrollback keeps/);
  } finally {
    probe.cleanup();
  }
});

test('closing the session takes its marks quietly, unmarking is not a loss', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('addLineMark', 40);
    probe.call('addLineMark', 60);
    assert.equal(probe.call('activeLineMarks').length, 2);

    // Unmarking disposes the marker under the renderer's own feet; the dispose
    // handler must not report the removal the user just asked for.
    probe.call('clearLineMarks');
    assert.equal(probe.call('activeLineMarks').length, 0);
    assert.ok(probe.term.markers.every((marker) => marker.disposed));
    assert.deepEqual(probe.notices.filter((note) => /mark dropped/.test(note)), []);
    assert.match(probe.notices.join('\n'), /cleared 2 marks/);

    // A terminal going away is not a lost mark either: the session is gone, and
    // there is nothing left to jump back to.
    probe.call('addLineMark', 80);
    probe.sandbox.activeTerminalEntry = () => null;
    probe.term.markers[probe.term.markers.length - 1].dispose();
    assert.equal(probe.call('activeLineMarks').length, 0);
    assert.deepEqual(probe.notices.filter((note) => /mark dropped/.test(note)), []);
  } finally {
    probe.cleanup();
  }
});

test('F1 steps back and F2 forward, and nothing else steps the marks', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('addLineMark', 30);
    probe.call('addLineMark', 100);

    // Forward finds the first mark below what is on screen, and the last one
    // wraps back to the first: one key cycles them.
    probe.call('stepLineMark', 1);
    assert.equal(probe.term.scrolledTo, 30 - 1 - 10, 'landed on the first mark, centred');
    probe.call('stepLineMark', 1);
    assert.equal(probe.term.scrolledTo, 100 - 1 - 10);
    probe.call('stepLineMark', 1);
    assert.equal(probe.term.scrolledTo, 30 - 1 - 10, 'and wraps to the first');

    // Backwards is the mirror of that, wrapping at the top.
    probe.call('stepLineMark', -1);
    assert.equal(probe.term.scrolledTo, 100 - 1 - 10, 'backwards from the first mark wraps to the last');

    // A mark already on screen is not what Next is for — it is skipped, and the
    // one past the bottom of the viewport is taken instead.
    probe.renderGutter(25);
    probe.call('stepLineMark', 1);
    assert.equal(probe.term.scrolledTo, 100 - 1 - 10);

    // Marking the same line twice is one mark, not two.
    probe.call('addLineMark', 100);
    assert.equal(probe.call('activeLineMarks').length, 2);
  } finally {
    probe.cleanup();
  }
});

test('the mark keys are F1 back and F2 forward', async () => {
  const probe = bootLineJump();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    assert.equal(probe.call('lineMarkStepForKey', 'F2'), 1);
    assert.equal(probe.call('lineMarkStepForKey', 'F1'), -1);
    // Everything else is the device's: F3, a bare letter, and the combos the app
    // already owns.
    assert.equal(probe.call('lineMarkStepForKey', 'F3'), 0);
    assert.equal(probe.call('lineMarkStepForKey', 'g'), 0);
    assert.equal(probe.call('lineMarkStepForKey', 'Escape'), 0);
  } finally {
    probe.cleanup();
  }
});

test('a mark jump lands on the mark row even when centring cannot show it', async () => {
  const probe = bootLineJump({ rows: 20, length: 200 });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    // A scroll the terminal refuses: the row ends up outside the viewport the
    // centring computed, which is what a scrollback trim mid-jump looks like
    // from here. The jump must not leave the user looking at the wrong line.
    const honour = probe.term.scrollToLine.bind(probe.term);
    let refused = false;
    probe.term.scrollToLine = (line) => {
      if (!refused) { refused = true; return; }
      honour(line);
    };
    probe.call('scrollTerminalToRow', probe.term, 99);
    assert.equal(probe.term.buffer.active.viewportY, 99, 'the row is pinned instead');
    assert.ok(probe.term.scrolledTo >= 99, 'and it is on screen either way');
  } finally {
    probe.cleanup();
  }
});

test('the menu lists the marks as pills and toggles the one it was opened on', async () => {
  const probe = bootLineJump({ rows: 20, length: 200, lineTexts: { 99: 'ERROR: timeout' } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    probe.call('showLineNumberContextMenu', 20, 30, 100);
    assert.match(probe.menu.innerHTML, /Mark this line/, 'an unmarked line offers to mark it');
    assert.doesNotMatch(probe.menu.innerHTML, /data-line-action="jump"/, 'jumping to the line under the cursor is gone');

    probe.call('addLineMark', 100);
    probe.call('showLineNumberContextMenu', 20, 30, 100);
    assert.match(probe.menu.innerHTML, /Unmark this line/, 'a marked line offers to unmark it');
    assert.match(probe.menu.innerHTML, /Marks · 1/);
    // One pill per mark, naming the line the mark is on NOW; the text it was
    // made on rides along as the tooltip. The star is a sprite reference now,
    // so the pill is checked for the icon it names rather than the glyph.
    assert.match(probe.menu.innerHTML, /class="line-mark-pill"/);
    assert.match(probe.menu.innerHTML, /use href="#i-star-fill"\/><\/svg>L100/);
    assert.match(probe.menu.innerHTML, /title="ERROR: timeout"/);
    assert.match(probe.menu.innerHTML, /data-mark-action="jump" data-mark-id="mark-1"/);
    assert.match(probe.menu.innerHTML, /data-mark-action="remove" data-mark-id="mark-1"/);
    assert.match(probe.menu.innerHTML, /data-line-action="next-mark"[\s\S]*?F2/, 'the hints only appear with marks to walk');
    assert.match(probe.menu.innerHTML, /data-line-action="prev-mark"[\s\S]*?F1/);
    assert.match(probe.menu.innerHTML, /data-line-action="clear-marks"/);

    // With no marks the list is simply absent rather than an empty box.
    probe.call('clearLineMarks');
    probe.call('showLineNumberContextMenu', 20, 30, 100);
    assert.doesNotMatch(probe.menu.innerHTML, /data-mark-action/);
    assert.doesNotMatch(probe.menu.innerHTML, /next-mark/);
  } finally {
    probe.cleanup();
  }
});

// ── External agent approvals ─────────────────────────────────────────────
//
// An outside agent's dangerous command waits for a human answer in the
// Assistant's access view. These drive the real handlers with `agent.*`
// frames, which is also the contract the app-server broadcasts on.

/**
 * A node real enough to keep the approval cards and hand back their buttons.
 *
 * `registry` is shared by every node in a test's document on purpose: a real
 * `querySelector` searches descendants, so `.agent-confirm-allow` has to resolve
 * to the same element whether it is looked up from the card or from the actions
 * row the card built. Charts one card at a time, which is all these tests build.
 */
function fakeNode(tag, registry = new Map()) {
  // A real element keeps `className` and `classList` as two views of one set.
  const classes = new Set();
  const node = {
    tagName: String(tag).toUpperCase(),
    textContent: '',
    innerHTML: '',
    checked: false,
    disabled: false,
    children: [],
    listeners: {},
    style: {},
    attributes: {},
    append(...nodes) { nodes.filter(Boolean).forEach((n) => node.children.push(n)); },
    appendChild(child) { node.children.push(child); return child; },
    remove() { node.removed = true; },
    addEventListener(type, handler) {
      if (!node.listeners[type]) { node.listeners[type] = []; }
      node.listeners[type].push(handler);
    },
    setAttribute(name, value) { node.attributes[name] = value; },
    getAttribute: (name) => (name in node.attributes ? node.attributes[name] : null),
    focus() { node.focused = true; },
    blur() { node.focused = false; },
    select() {},
    setSelectionRange() {},
    // The card's buttons live inside its `innerHTML` string, which this fake
    // does not parse. One distinct recording stub per selector is enough to
    // reach each handler the card bound -- which is what these tests are about.
    querySelector(selector) {
      if (!registry.has(selector)) { registry.set(selector, fakeNode('stub', registry)); }
      return registry.get(selector);
    },
    querySelectorAll: () => [],
  };
  Object.defineProperty(node, 'className', {
    get: () => [...classes].join(' '),
    set: (value) => {
      classes.clear();
      String(value || '').split(/\s+/).filter(Boolean).forEach((name) => classes.add(name));
    },
  });
  node.classList = {
    add: (...names) => names.forEach((name) => classes.add(name)),
    remove: (...names) => names.forEach((name) => classes.delete(name)),
    toggle: (name, force) => {
      if (force === false) { classes.delete(name); return false; }
      classes.add(name);
      return true;
    },
    contains: (name) => classes.has(name),
  };
  return node;
}

function bootAccessRenderer() {
  const registry = new Map();
  const nodes = {
    aaApprovals: fakeNode('div', registry),
    terminalInput: fakeNode('input', registry),
  };
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag, registry),
    elements: {
      'aa-approvals': () => nodes.aaApprovals,
      'terminal-input': () => nodes.terminalInput,
    },
  });
  return { probe, ...nodes };
}

function delay(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** The last approval card, as { bubble, meta, content }. */
function lastCard(nodes) {
  const card = nodes.aaApprovals.children[nodes.aaApprovals.children.length - 1];
  return card ? { bubble: card, meta: card.children[0], content: card.children[1] } : null;
}

function requestConfirm(nodes, requestId) {
  nodes.probe.call('handleAgentEvent', {
    type: 'agent.confirm_request', requestId, agentId: 'atc_1', sessionId: 'sess_1',
    command: 'reboot', risk: 'dangerous', expiresInMs: 120000,
  });
  return lastCard(nodes);
}

test('a refused confirmation says which refusal it was', async () => {
  const nodes = bootAccessRenderer();
  try {
    await delay(60);
    nodes.probe.sandbox.fetch = () => Promise.resolve({
      ok: true, status: 200,
      json: () => Promise.resolve({ ok: false, reason: 'agent_mismatch' }),
    });

    const card = requestConfirm(nodes, 'cfm_1');
    const note = card.content.querySelector('.agent-confirm-note');
    const allow = card.content.querySelector('.agent-confirm-allow');

    allow.listeners.click[0]();
    await delay(20);

    assert.match(note.textContent, /does not belong to that agent/);
    assert.doesNotMatch(note.textContent, /timed out/, 'a request from another agent is a bug, not the human\'s clock running out');
    assert.equal(allow.disabled, true);
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 0, 'a settled prompt must not stay clickable');
  } finally {
    nodes.probe.cleanup();
  }
});

test('an allow the server settled another way names what stopped the command', async () => {
  const nodes = bootAccessRenderer();
  try {
    await delay(60);
    nodes.probe.sandbox.fetch = () => Promise.resolve({
      ok: true, status: 200,
      json: () => Promise.resolve({ ok: true, allowed: false, reason: 'timeout' }),
    });

    const card = requestConfirm(nodes, 'cfm_2');
    const note = card.content.querySelector('.agent-confirm-note');

    card.content.querySelector('.agent-confirm-allow').listeners.click[0]();
    await delay(20);

    assert.match(note.textContent, /^Confirmed, but: Confirmation timed out/);
  } finally {
    nodes.probe.cleanup();
  }
});

test('a prompt the server closes is retired by its own request id', async () => {
  const nodes = bootAccessRenderer();
  try {
    await delay(60);
    const card = requestConfirm(nodes, 'cfm_live');
    const note = card.content.querySelector('.agent-confirm-note');
    const allow = card.content.querySelector('.agent-confirm-allow');
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 1);

    // A close for someone else's prompt must leave this card alone.
    nodes.probe.call('handleAgentEvent', {
      type: 'agent.confirm_closed', requestId: 'cfm_other', agentId: 'atc_2', reason: 'timeout',
    });
    assert.equal(allow.disabled, false, 'another agent\'s teardown must not kill this prompt');
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 1);

    nodes.probe.call('handleAgentEvent', {
      type: 'agent.confirm_closed', requestId: 'cfm_live', agentId: 'atc_1', reason: 'attachment_detached',
    });
    assert.equal(note.textContent, 'Confirmation closed: Access was revoked; the command was not sent to the device.');
    assert.equal(allow.disabled, true, 'the buttons must not stay live on a request the server has forgotten');
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 0);
  } finally {
    nodes.probe.cleanup();
  }
});

test('editing an existing agent starts from its own ports, not the current tab', async () => {
  const probe = bootRenderer();
  try {
    await delay(60);
    probe.read(`
      state.sessionsCache = [
        { sessionId: 's1', type: 'serial', state: 'connected', port: 'COM3', baudrate: 115200 },
        { sessionId: 's2', type: 'serial', state: 'connected', port: 'COM5', baudrate: 115200 },
      ];
      state.sessionId = 's2';
      state.mcpAttachments = [{
        attachId: 'atc_1', label: 'Claude', mode: 'write', sessionIds: ['s1'],
        sessions: [{ sessionId: 's1', port: 'COM3' }], notes: {},
      }];
    `);
    probe.call('beginMcpAttachmentPortEdit', 'atc_1');
    assert.equal(probe.read("selectedAgentSessionIds().join(',')"), 's1');
    assert.equal(probe.read('state.mcpAttachEditId'), 'atc_1');
  } finally {
    probe.cleanup();
  }
});

test('an external agent\'s approval lands in the access view and opens the panel', async () => {
  const nodes = bootAccessRenderer();
  try {
    await delay(60);
    const posted = [];
    nodes.probe.sandbox.fetch = (url, options) => {
      posted.push({ url: String(url), body: options && options.body ? JSON.parse(options.body) : null });
      return Promise.resolve({
        ok: true, status: 200,
        json: () => Promise.resolve({ ok: true, allowed: true, reason: 'allowed' }),
      });
    };
    const ts = '2026-01-01T00:00:00.000Z';
    nodes.probe.call('handleAgentEvent', {
      type: 'agent.attached', attachId: 'atc_1', label: 'Claude · desk', mode: 'write',
      sessionId: 'sess_1', ports: ['COM3'], seq: 1, ts,
    });
    nodes.probe.call('handleAgentEvent', {
      type: 'agent.command', agentId: 'atc_1', sessionId: 'sess_1', port: 'COM3',
      command: 'AT', seq: 2, ts,
    });
    nodes.probe.call('handleAgentEvent', {
      type: 'agent.confirm_request', requestId: 'cfm_x', agentId: 'atc_1', sessionId: 'sess_1',
      command: 'reboot', risk: 'reboot', expiresInMs: 120000, seq: 3, ts,
    });

    assert.equal(nodes.probe.read('state.aiPanelCollapsed'), false, 'a pending approval has to be on screen');
    const trace = nodes.probe.read('state.aiTraceText');
    assert.match(trace, /\[agent [0-9:]+\] · Claude · desk · Sent · COM3\n {4}AT/, 'what the agent sent is in the AI Trace');
    assert.doesNotMatch(trace, /Authorised|Asked to confirm/, 'only commands sent to the port are traced');
    nodes.probe.call('ingestAgentActivity', [{
      type: 'agent.command_result', agentId: 'atc_1', sessionId: 'sess_1', port: 'COM3',
      response: 'OK', responseBytes: 2, seq: 4, ts,
    }]);
    assert.doesNotMatch(nodes.probe.read('state.aiTraceText'), /Reply · COM3/, 'the device reply is not in the AI Trace');
    // The initial fetch overlaps the live stream: a replayed entry is not written twice.
    nodes.probe.call('ingestAgentActivity', [{
      type: 'agent.command', agentId: 'atc_1', sessionId: 'sess_1', port: 'COM3', command: 'AT', seq: 2, ts,
    }]);
    assert.equal(nodes.probe.read('state.aiTraceText').split('Sent · COM3').length, 2);
    assert.equal(nodes.probe.read('state.agentLabels.atc_1'), 'Claude · desk');
    assert.match(nodes.probe.read('state.terminalText'), /\[ai\] AT/, 'the terminal still records what the agent sent');

    const card = lastCard(nodes);
    assert.match(card.meta.textContent, /Claude · desk needs your confirmation/);
    assert.match(card.content.innerHTML, /reboot/);
    assert.match(card.content.innerHTML, /send to <strong class="agent-confirm-port">COM3<\/strong>/, 'the card names the target port');
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 1);
    assert.equal(nodes.probe.read('els.aaBadge.textContent'), '1', 'the panel head must show the pending approval');
    card.content.querySelector('.agent-confirm-allow').listeners.click[0]();
    await delay(20);
    const answer = posted.find((call) => /\/api\/agent\/atc_1\/confirm$/.test(call.url));
    assert.ok(answer, `answered under the attachment id: ${posted.map((call) => call.url)}`);
    assert.deepEqual(answer.body, { requestId: 'cfm_x', allow: true });
    assert.equal(nodes.probe.read('state.agentConfirms.size'), 0);
  } finally {
    nodes.probe.cleanup();
  }
});

// ── Sidebar accordion ─────────────────────────────────────────────────
// The sidebar shows one block at a time (its header row only, otherwise), so the
// rules below are what keeps a header click from blanking the column, and what
// keeps a hidden block's terminal from being fitted into a 10-column box.

/** The block ids the markup declares, taken from the accordion's own marker. */
function sidebarBlockIdsInMarkup() {
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  return Array.from(new Set(Array.from(html.matchAll(/data-collapse-block="([^"]+)"/g), (m) => m[1])));
}

/** A block stub that records the classes the accordion puts on it. */
function fakeSidebarBlock() {
  const classList = () => {
    const names = new Set();
    return {
      names,
      toggle(name, on) { if (on) { names.add(name); } else { names.delete(name); } },
      remove: (name) => names.delete(name),
      contains: (name) => names.has(name),
    };
  };
  const block = {
    classList: classList(),
    body: { classList: classList() },
    toggleBtn: { title: '', attrs: {}, setAttribute(name, value) { this.attrs[name] = value; } },
  };
  block.querySelector = (selector) => {
    if (selector === '.block-body') { return block.body; }
    if (selector === '.sidebar-collapse-btn') { return block.toggleBtn; }
    return null;
  };
  return block;
}

test('the accordion rule opens a block, switches between blocks, and closes', () => {
  const probe = bootRenderer();
  try {
    const ids = Array.from(probe.read('SIDEBAR_BLOCK_IDS'));
    assert.ok(ids.length >= 2, 'an accordion needs at least two blocks to switch between');
    const toggle = (current, clicked) => probe.call('resolveAccordionToggle', current, clicked);

    // From the menu every block can take the column, and from one block another
    // can take it over.
    for (const id of ids) {
      assert.equal(toggle('', id), id, `the menu should open ${id}`);
    }
    const [first, second] = ids;
    assert.equal(toggle(first, second), second);
    // Clicking the block that already owns the column goes back to the menu.
    assert.equal(toggle(first, first), '');

    // A click that names nothing the accordion knows leaves the sidebar where it
    // is rather than blanking it: no id, a block that was removed, a typo.
    for (const bogus of ['', 'sidebar-context', 'nope', null, undefined]) {
      assert.equal(toggle(first, bogus), first, `clicking ${String(bogus)} must not move the sidebar`);
    }
    // A stale current block (renamed, or dropped from the list) still resolves to
    // whatever the user actually clicked.
    assert.equal(toggle('sidebar-context', first), first);

    // Sweep the states the sidebar can actually be in: no combination may
    // produce an id the markup does not have.
    for (const current of ['', ...ids]) {
      for (const clicked of ['', ...ids, 'sidebar-context', 'nope', null, undefined]) {
        const next = toggle(current, clicked);
        assert.ok(next === '' || ids.includes(next), `toggle(${current}, ${clicked}) produced ${next}`);
      }
    }
    // A stale state is unreachable — setBlockExpanded normalises on every write —
    // but if one ever leaked in, clicking must still never propagate it: the
    // worst it can do is hand the same stale id back.
    for (const clicked of ['', ...ids, 'sidebar-context', null]) {
      const next = toggle('sidebar-context', clicked);
      assert.ok(next === '' || ids.includes(next) || next === 'sidebar-context',
        `toggle(sidebar-context, ${clicked}) produced ${next}, which the markup cannot render`);
    }
  } finally {
    probe.cleanup();
  }
});

test('the rail rule toggles what is on screen, master collapse included', () => {
  const probe = bootRenderer();
  try {
    const ids = Array.from(probe.read('SIDEBAR_BLOCK_IDS'));
    const toggle = (current, collapsed, clicked) => probe.call('resolveRailBlockToggle', current, collapsed, clicked);
    const [first, second] = ids;

    // With the column up the rail agrees with the accordion: the block already
    // showing goes back to the menu, any other block takes the column.
    for (const id of ids) {
      assert.equal(toggle('', false, id), id, `the rail should open ${id} from the menu`);
      assert.equal(toggle(id, false, id), '', `the rail should close ${id} again`);
    }
    assert.equal(toggle(first, false, second), second);

    // Master-collapsed, the open block is off screen, so the rail has to bring
    // it back rather than fold it away behind the hidden column and leave the
    // user on the menu they did not ask for.
    assert.equal(toggle(first, true, first), first,
      'a hidden-but-open block counts as closed, so the rail reopens it');
    assert.equal(toggle('', true, first), first, 'and a collapsed sidebar still opens a block from the menu');
    assert.equal(toggle(second, true, first), first, 'switching blocks works with the column down too');

    // Same contract as the accordion's rule: an id the sidebar does not have
    // leaves the column as it is instead of blanking it.
    for (const bogus of ['', 'sidebar-context', 'nope', null, undefined]) {
      assert.equal(toggle(first, false, bogus), first, `clicking ${String(bogus)} must not move the sidebar`);
      assert.equal(toggle(first, true, bogus), first, `clicking ${String(bogus)} must not move the sidebar`);
    }

    // No state the rail can be in may produce an id the markup cannot render.
    for (const current of ['', ...ids, 'sidebar-context']) {
      for (const collapsed of [true, false]) {
        for (const clicked of ['', ...ids, 'sidebar-context', 'nope', null, undefined]) {
          const next = toggle(current, collapsed, clicked);
          assert.ok(next === '' || ids.includes(next) || next === 'sidebar-context',
            `railToggle(${current}, ${collapsed}, ${clicked}) produced ${next}`);
        }
      }
    }
  } finally {
    probe.cleanup();
  }
});

test('SIDEBAR_BLOCK_IDS matches the sidebar markup in both directions', () => {
  // The list is an allowlist in the renderer: a block missing from it can never
  // be opened or closed, and an id in it that the markup lacks is dead weight.
  // Comparing against the markup catches both, including the "new block added
  // but never joined the accordion" case.
  const html = fs.readFileSync(path.join(appRoot, 'index.html'), 'utf8');
  const sections = Array.from(html.matchAll(/<section id="([^"]+)" class="sidebar-block[^"]*"/g), (m) => m[1]);
  const withButton = sidebarBlockIdsInMarkup();

  const probe = bootRenderer();
  try {
    const ids = Array.from(probe.read('SIDEBAR_BLOCK_IDS'));
    assert.deepEqual(ids.slice().sort(), sections.slice().sort(),
      'every .sidebar-block must join the accordion, and the list must not name a block the markup lacks');
    assert.deepEqual(withButton.slice().sort(), sections.slice().sort(),
      'every sidebar block needs its own collapse/expand button, or its header cannot close it again');
    assert.ok(!ids.includes('sidebar-context'),
      'the History/Context block was removed from index.html; it must not linger in the accordion list');
  } finally {
    probe.cleanup();
  }
});

test('every transition leaves exactly one block expanded, or none', async () => {
  const ids = sidebarBlockIdsInMarkup();
  const blocks = {};
  const elements = {};
  for (const id of ids) {
    elements[id] = () => (blocks[id] = fakeSidebarBlock());
  }
  const probe = bootRenderer({ elements });
  try {
    // Boot's async tail applies the profile, and the menu state comes from
    // there, so poll for it rather than assuming one tick is enough.
    const deadline = Date.now() + 500;
    while (Date.now() < deadline && ids.some((id) => !blocks[id].classList.contains('is-collapsed'))) {
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    assert.deepEqual(ids.filter((id) => blocks[id].classList.contains('is-expanded')), [],
      'the sidebar must open as the header menu, with no block expanded');

    const target = ids[ids.length - 1];
    probe.call('setBlockExpanded', target);
    assert.equal(probe.read('state.sidebarExpandedBlock'), target);
    assert.ok(blocks[target].classList.contains('is-expanded'), `${target} should be expanded`);
    assert.ok(!blocks[target].classList.contains('is-collapsed'), `${target} must not also be collapsed`);
    assert.ok(!blocks[target].body.classList.contains('is-collapsed'), `${target}'s body must be shown`);
    assert.equal(blocks[target].toggleBtn.title, 'Collapse section');
    for (const other of ids.filter((id) => id !== target)) {
      assert.ok(blocks[other].classList.contains('is-collapsed'), `${other} should collapse when ${target} opens`);
      assert.ok(!blocks[other].classList.contains('is-expanded'), `${other} must not stay expanded`);
      assert.ok(blocks[other].body.classList.contains('is-collapsed'), `${other}'s body must be hidden`);
      assert.equal(blocks[other].toggleBtn.title, 'Expand section');
      assert.equal(blocks[other].toggleBtn.attrs['aria-expanded'], 'false');
    }

    // Closing goes back to the menu, and a stale id is normalised to it too
    // rather than leaving the sidebar with no state at all.
    probe.call('setBlockExpanded', '');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '');
    assert.deepEqual(ids.filter((id) => !blocks[id].classList.contains('is-collapsed')), [],
      'every block must be collapsed in the menu');
    probe.call('setBlockExpanded', 'sidebar-context');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '');
  } finally {
    probe.cleanup();
  }
});

/** The session drawer, stubbed to the classList setSessionDrawerVisible writes. */
function fakeSessionDrawer() {
  const names = new Set(['hidden']);
  return {
    classes: names,
    classList: {
      add: (name) => names.add(name),
      remove: (name) => names.delete(name),
      contains: (name) => names.has(name),
      toggle: (name, on) => { if (on) { names.add(name); } else { names.delete(name); } },
    },
  };
}

/** A rail button, stubbed to the two light classes and the action it carries. */
function fakeRailButton(action) {
  const names = new Set();
  return {
    action,
    classes: names,
    getAttribute: (name) => (name === 'data-rail-action' ? action : null),
    classList: {
      toggle: (name, on) => { if (on) { names.add(name); } else { names.delete(name); } },
      contains: (name) => names.has(name),
    },
    addEventListener(event, handler) {
      if (event === 'click') { this.click = handler; }
    },
  };
}

test('the drawer and the accordion never share the sidebar column', async () => {
  // The drawer is a second occupant of the column the accordion owns, and the
  // two shipped independent of each other: opening the drawer left the expanded
  // block in place underneath, so the click that closed the drawer uncovered
  // that block instead of collapsing to the menu. That is the reported bug --
  // "clicking Sessions again didn't collapse, it jumped to Explorer".
  const ids = sidebarBlockIdsInMarkup();
  const blocks = {};
  const drawer = fakeSessionDrawer();
  const elements = { 'session-drawer': () => drawer };
  for (const id of ids) {
    elements[id] = () => (blocks[id] = fakeSidebarBlock());
  }
  const probe = bootRenderer({ elements });
  const expanded = () => ids.filter((id) => !blocks[id].classList.contains('is-collapsed'));
  try {
    // The menu state arrives with the profile, so poll for it the way the
    // accordion's own test does.
    const deadline = Date.now() + 500;
    while (Date.now() < deadline && expanded().length) {
      await new Promise((resolve) => setTimeout(resolve, 20));
    }

    // A block taking the column evicts the drawer.
    const target = ids[0];
    probe.call('setBlockExpanded', target);
    assert.equal(probe.read('state.sidebarExpandedBlock'), target);
    assert.equal(drawer.classes.has('hidden'), true,
      'a block taking the column must evict the drawer');

    // Opening the drawer hands the column back to the menu, which is what makes
    // the next click on Sessions collapse instead of uncovering a block.
    probe.call('setSessionDrawerVisible', true);
    assert.equal(probe.read('state.sidebarExpandedBlock'), '',
      'opening the drawer must clear the expanded block');
    assert.deepEqual(expanded(), [], 'no block may stay expanded under the drawer');
    assert.equal(drawer.classes.has('hidden'), false, 'the drawer is the occupant now');

    // Closing it lands on the menu, not on whatever block was open before.
    probe.call('setSessionDrawerVisible', false);
    assert.deepEqual(expanded(), [], 'closing the drawer must not resurrect a block');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '');

    // The eviction is directional. setBlockExpanded('') is the menu state boot
    // and applyAppSettings write on every load, and it must leave an open drawer
    // alone -- or the sidebar would slam shut behind the profile response.
    probe.call('setSessionDrawerVisible', true);
    probe.call('setBlockExpanded', '');
    assert.equal(drawer.classes.has('hidden'), false,
      'the menu transition must not close a drawer the user opened');

    // A stale id normalises to the menu without evicting the drawer either.
    probe.call('setBlockExpanded', 'sidebar-context');
    assert.equal(drawer.classes.has('hidden'), false);
  } finally {
    probe.cleanup();
  }
});

test('the terminal button folds the column its panel opened', async () => {
  // The terminal's panel is the column itself -- the blocks it stacks are
  // terminal work -- so the second click has to fold the whole sidebar, not just
  // clear a block. Without it the button was a plain mode switch: nothing opened,
  // so nothing could be closed, and the user read that as "cannot collapse".
  const ids = sidebarBlockIdsInMarkup();
  const blocks = {};
  const drawer = fakeSessionDrawer();
  const elements = { 'session-drawer': () => drawer };
  for (const id of ids) {
    elements[id] = () => (blocks[id] = fakeSidebarBlock());
  }
  const probe = bootRenderer({ elements });
  const collapsed = () => probe.read('state.sidebarCollapsed');
  try {
    // The menu state arrives with the profile, so poll for it.
    const deadline = Date.now() + 500;
    while (Date.now() < deadline && ids.some((id) => !blocks[id].classList.contains('is-collapsed'))) {
      await new Promise((resolve) => setTimeout(resolve, 20));
    }

    // The menu with the column up is the terminal's panel.
    probe.call('setSidebarCollapsed', false);
    assert.equal(probe.call('terminalPanelShowing', false), true,
      'the menu of block headers is the terminal panel');

    // So a click folds the column away...
    probe.call('toggleTerminalPanel', false);
    assert.equal(collapsed(), true, 'clicking the open terminal panel must fold the column');
    assert.equal(probe.call('terminalPanelShowing', false), false, 'a folded column shows no panel');

    // ...and the next one brings it back.
    probe.call('toggleTerminalPanel', false);
    assert.equal(collapsed(), false, 'clicking again must bring the column back');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '', 'and it comes back as the menu');

    // A block expanded over the menu is not the terminal panel, so the click
    // steps it aside instead of folding the column: the user asked for the
    // terminal, not to put the sidebar away.
    const block = ids[0];
    probe.call('setBlockExpanded', block);
    assert.equal(probe.call('terminalPanelShowing', false), false,
      'a block owning the column is not the terminal panel');
    probe.call('toggleTerminalPanel', false);
    assert.equal(collapsed(), false, 'displacing a block must not fold the column');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '', 'the block stepped aside');

    // The drawer is the Sessions button's panel, so a click that displaces it is
    // opening the terminal panel -- folding the column there would swallow the
    // user's click and close the sidebar on the way into terminal.
    probe.call('setSessionDrawerVisible', true);
    assert.equal(probe.call('terminalPanelShowing', true), false,
      'the open drawer means Sessions owns the sidebar, not the terminal');
    probe.call('toggleTerminalPanel', true);
    assert.equal(collapsed(), false, 'displacing the drawer must not fold the column');
    assert.equal(probe.read('state.sidebarExpandedBlock'), '');
  } finally {
    probe.cleanup();
  }
});

test('the rail lights the button whose panel is on screen, and only that one', async () => {
  // The Sessions button owns the drawer the way Terminal and Explorer own their
  // blocks, so it must light and unlight with the drawer. bindActivityRail used
  // to re-apply the clicked action after every main-area action, which left
  // Sessions lit over a column showing nothing.
  //
  // Analysis is the third case and a different question: it is a dock, so its
  // click must not claim the mode light at all. Its own light is
  // `is-dock-active`, which is asserted separately.
  const ids = sidebarBlockIdsInMarkup();
  const blocks = {};
  const drawer = fakeSessionDrawer();
  const railButtons = ['home', 'sessions', 'terminal', 'explorer', 'analysis'].map(fakeRailButton);
  const elements = { 'session-drawer': () => drawer };
  for (const id of ids) {
    elements[id] = () => (blocks[id] = fakeSidebarBlock());
  }
  const probe = bootRenderer({
    elements,
    querySelectorAll: { '[data-rail-action]': () => railButtons },
  });
  const lit = () => railButtons.filter((b) => b.classes.has('is-active')).map((b) => b.action);
  const dockLit = () => railButtons.filter((b) => b.classes.has('is-dock-active')).map((b) => b.action);
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const sessions = railButtons.find((b) => b.action === 'sessions');
    assert.equal(typeof sessions.click, 'function', 'the Sessions button was never bound');
    // The app opens on the quick-navigation home view, so the drawer starts
    // shut and the Home button holds the light.
    assert.equal(drawer.classes.has('hidden'), true, 'boot leaves the session drawer shut');
    assert.deepEqual(lit(), ['home'], 'boot lights the home view');

    // On: the drawer opens and owns the light.
    await sessions.click();
    assert.equal(drawer.classes.has('hidden'), false, 'clicking Sessions opens the drawer');
    assert.deepEqual(lit(), ['sessions'], 'the open drawer is the light');

    // Off: the drawer closes and the light goes back to the mode the main area
    // is showing -- Home, the view the app boots onto.
    await sessions.click();
    assert.equal(drawer.classes.has('hidden'), true, 'clicking Sessions again closes the drawer');
    assert.deepEqual(lit(), ['home'],
      'closing the drawer must hand the light back to the active mode, not keep it on Sessions');

    // On again: the button toggles, and toggling it owns the light.
    await sessions.click();
    assert.equal(drawer.classes.has('hidden'), false, 'clicking Sessions again reopens the drawer');
    assert.deepEqual(lit(), ['sessions'], 'the reopened drawer lights Sessions again');

    // Analysis opens the dock without taking the mode light: the drawer's light
    // has to come back to the mode still on screen, and the dock gets its own.
    const analysis = railButtons.find((b) => b.action === 'analysis');
    await analysis.click();
    assert.deepEqual(lit(), ['home'], 'opening the dock must not claim the mode light');
    assert.deepEqual(dockLit(), ['analysis'], 'the open dock lights its own dot');
    assert.equal(drawer.classes.has('hidden'), true, 'and it closes the drawer it displaced');
    assert.equal(probe.read('state.analysisDock.open'), true, 'the click opened the dock');
    assert.equal(probe.read('state.activeTab'), 'home', 'the mode behind it did not move');

    // A main-area action still claims the light for itself.
    const terminal = railButtons.find((b) => b.action === 'terminal');
    await terminal.click();
    assert.deepEqual(lit(), ['terminal'], 'a main-area rail action lights itself');
  } finally {
    probe.cleanup();
  }
});

test('the accordion CSS fills the column, and the context block CSS is gone', () => {
  const rules = cssRules(fs.readFileSync(path.join(appRoot, 'styles.css'), 'utf8'));
  const expanded = rules.get('.sidebar-block.is-expanded');
  assert.ok(expanded, 'styles.css declares no .sidebar-block.is-expanded: an opened block cannot take the column');
  assert.ok(expanded.get('flex'), '.sidebar-block.is-expanded must grow into the column');
  assert.equal(expanded.get('min-height'), '0',
    'without min-height: 0 the body inflates the block and the column scrolls around it');

  const body = rules.get('.sidebar-block.is-expanded .block-body');
  assert.ok(body, 'styles.css declares no body rule for an expanded block');
  assert.equal(body.get('min-height'), '0');
  assert.match(body.get('overflow-y') || '', /auto|scroll/,
    'the expanded block must scroll inside its own body');

  assert.ok(rules.get('.left-sidebar.has-expanded-block .sidebar-block.is-collapsed'),
    'nothing removes the other blocks while one is expanded, so the column would still stack them');
  // Three classes, so this beats `.sidebar-explorer .block-body { display: flex }`
  // on specificity rather than on source order.
  assert.equal(rules.get('.sidebar-block.is-collapsed .block-body').get('display'), 'none');

  // The menu is a list of titles: a collapsed header keeps its chevron only, and
  // every working tool (monitor start/export, refresh ports, manage commands)
  // arrives with the body it acts on.
  const headActions = rules.get('.sidebar-block:not(.is-expanded) .block-head-actions > :not(.sidebar-collapse-btn)');
  assert.ok(headActions, 'a collapsed header still shows its action buttons');
  assert.equal(headActions.get('display'), 'none');

  assert.ok(rules.get('.rail-btn.is-sidebar-active::after'),
    'the rail has no marker for "this button owns the sidebar"');

  // Nothing may outlive the History/Context block.
  for (const dead of ['#sidebar-context', '.context-drop-zone', '.context-item', '.context-list', '.info-card']) {
    assert.equal(rules.get(dead), undefined, `styles.css still styles ${dead}, which index.html no longer has`);
  }
  assert.equal(rules.get('#sidebar-quick .block-body'), undefined,
    'the 360px cap would leave dead space in an expanded block');
});

test('picking a session to view brings the terminal back on screen', () => {
  // The reported bug: with the USB tree (or any other mode) on screen, "Open
  // View" on a session row activated the session's terminal *under* the visible
  // panel, so the click appeared to do nothing at all.
  const probe = bootRenderer();
  try {
    probe.read("state.sessionsCache = ["
      + "{ sessionId: 'sess_serial', type: 'serial', port: '/dev/ttyUSB0', state: 'connected' },"
      + "{ sessionId: 'sess_ssh', type: 'ssh', port: '192.168.1.1', state: 'connected' }"
      + "]");
    for (const away of ['usb-tree', 'editor', 'sms-pdu', 'file-xfer']) {
      probe.read(`state.activeTab = '${away}'`);
      probe.call('selectSessionForView', 'sess_serial');
      assert.equal(probe.read('state.activeTab'), 'terminal',
        `selecting a session while on ${away} left the main area on ${away}`);
      assert.equal(probe.read('state.sessionId'), 'sess_serial',
        'the session must be the active one either way');
    }

    // The Analysis dock is not a mode, so picking a session must leave it open
    // over the terminal it just brought on screen -- closing it here would throw
    // away the panel the user was reading.
    probe.read("state.activeTab = 'usb-tree'");
    probe.call('setAnalysisDockOpen', true);
    probe.call('selectSessionForView', 'sess_serial');
    assert.equal(probe.read('state.analysisDock.open'), true,
      'changing sessions must not close the analysis dock');

    // A session already on screen keeps its terminal: re-entering setActiveTab
    // would re-render the panel under the user for no visible gain.
    const before = probe.read('state.activeTerminalKey');
    probe.call('selectSessionForView', 'sess_serial');
    assert.equal(probe.read('state.activeTerminalKey'), before,
      're-selecting the session on screen must not rebuild its terminal');

    // Unknown ids are still ignored, tab included.
    probe.read("state.activeTab = 'usb-tree'");
    probe.call('selectSessionForView', 'sess_missing');
    assert.equal(probe.read('state.activeTab'), 'usb-tree',
      'an unknown session id must not move the main area');
  } finally {
    probe.cleanup();
  }
});

test('a newly created SSH session opens its terminal while connecting', () => {
  const probe = bootRenderer();
  try {
    probe.read(`
      state.activeTab = 'home';
      state.sessionsCache = [
        { sessionId: 'ssh_new', type: 'ssh', port: '192.168.1.1:22', state: 'connecting' },
      ];
      terminalMap.set('ssh_new', {});
    `);
    let activated = '';
    probe.sandbox.activateSessionTerminal = (sessionId) => { activated = sessionId; };
    probe.sandbox.refreshActiveSessionItemClass = () => {};
    probe.sandbox.updateFooterStatus = () => {};

    probe.call('activateSessionById', 'ssh_new');

    assert.equal(probe.read('state.sessionId'), 'ssh_new');
    assert.equal(activated, 'ssh_new');
    assert.equal(probe.read('state.activeTab'), 'terminal',
      'the home view should switch as soon as the SSH session is created');
  } finally {
    probe.cleanup();
  }
});

test('opening a port in the foreground shows its terminal; an unattended reconnect does not', async () => {
  const probe = bootRenderer();
  try {
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') {
        return { sessionId: 'sess_new', type: 'serial', port: '/dev/ttyUSB0', baudrate: 115200, state: 'connected' };
      }
      return {};
    };

    // Connecting from the USB tree is the case that made this visible: that
    // mode's device rows open the New Session modal, so the port came up with
    // the tree still on screen and no sign that anything happened.
    probe.read("state.activeTab = 'usb-tree'");
    await probe.call('connectPort', { portOverride: '/dev/ttyUSB0' });
    assert.equal(probe.read('state.activeTab'), 'terminal',
      'a port opened by the user must arrive with its own terminal on screen');

    // A reconnect fires while the user is reading something else, so it takes
    // the session without taking the screen.
    probe.read("state.activeTab = 'usb-tree'");
    await probe.call('connectPort', { portOverride: '/dev/ttyUSB1', fromReconnect: true });
    assert.equal(probe.read('state.activeTab'), 'usb-tree',
      'an automatic reconnect must not pull the view out from under the user');
    assert.equal(probe.read("state.sessionsCache.filter((session) => session.clientOnly).length"), 0,
      'a successful open retires its temporary connection session');

    assert.deepEqual(probe.failures, [], `connect reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('a foreground port open shows the terminal before the OS open returns', async () => {
  const probe = bootRenderer();
  try {
    let finishConnect;
    probe.sandbox.requestJson = (url) => {
      if (url === '/api/serial/connect') {
        return new Promise((resolve) => { finishConnect = resolve; });
      }
      return Promise.resolve({});
    };
    const written = [];
    probe.sandbox.writeToTerminals = (text) => written.push(text);

    probe.read("state.activeTab = 'home'");
    const opening = probe.call('connectPort', { portOverride: 'COM8' });
    assert.equal(probe.read('state.activeTab'), 'terminal',
      'the terminal must open as soon as the user asks to connect');
    assert.match(written[0], /\[connect\] Opening COM8/);

    finishConnect({ sessionId: 'sess_8', type: 'serial', port: 'COM8', baudrate: 115200, state: 'connected' });
    await opening;
  } finally {
    probe.cleanup();
  }
});

test('the terminal reports a serial connection success only after the port opens', async () => {
  const probe = bootRenderer();
  try {
    let fail = false;
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') {
        if (fail) throw new Error('access denied');
        return { sessionId: 'sess_ok', type: 'serial', port: 'COM299', baudrate: 921600, state: 'connected' };
      }
      return {};
    };
    const written = [];
    probe.sandbox.writeToTerminals = (text) => { if (text.includes('[connect]')) written.push(text); };

    await probe.call('connectPort', { portOverride: 'COM299', baudrate: 921600 });
    assert.equal(written.length, 2);
    assert.match(written[0], /\[connect\] Opening COM299 @ 921600/);
    assert.match(written[1], /\[connect\] COM299 @ 921600 connected successfully/);

    fail = true;
    written.length = 0;
    await probe.call('connectPort', { portOverride: 'COM300' });
    assert.equal(written.length, 1, 'the attempt is visible in the terminal');
    assert.match(written[0], /Opening COM300/);
    assert.doesNotMatch(written.join(''), /connected successfully/,
      'a failed open must not claim success');
  } finally {
    probe.cleanup();
  }
});

test('a missing recent port reports its failure in its own terminal, not the active session', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      globalThis.activeWrites = [];
      globalThis.attemptWrites = [];
      state.sessionId = 'sess_a';
      state.activeTerminalKey = 'sess_a';
      state.activeTab = 'terminal';
      state.sessionsCache = [
        { sessionId: 'sess_a', type: 'serial', port: 'COM7', baudrate: 115200, state: 'connected' },
      ];
      terminalMap.clear();
      terminalMap.set('sess_a', {
        xterm: { write(text) { activeWrites.push(text); }, options: {} },
        text: '', port: 'COM7',
      });
      xterm = terminalMap.get('sess_a').xterm;
      activateSessionTerminal = (sessionId) => {
        state.activeTerminalKey = sessionId;
        xterm = terminalMap.get(sessionId)?.xterm || xterm;
        state.terminalText = terminalMap.get(sessionId)?.text || '';
      };
      createSessionTerminal = (sessionId, port) => {
        const entry = {
          xterm: { write(text) { attemptWrites.push(text); }, options: {} },
          text: '', port,
        };
        terminalMap.set(sessionId, entry);
        return entry;
      };
      renderSessions = () => {};
      renderDrawerSessions = () => {};
      renderSessionControls = () => {};
      refreshActiveSessionItemClass = () => {};
    `);
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') {
        throw new Error('Failed to open serial port COM316: port not found.');
      }
      return {};
    };

    await probe.call('connectPort', { portOverride: 'COM316', baudrate: 115200 });

    const attemptId = probe.read(
      `(state.sessionsCache.find((session) => session.port === 'COM316') || {}).sessionId || ''`
    );
    assert.match(attemptId, /^local_serial_attempt_/);
    assert.equal(probe.read(`state.sessionsCache.find((session) => session.sessionId === '${attemptId}').state`), 'failed');
    assert.equal(probe.read('state.sessionId'), attemptId,
      'the failed recent target stays selected so its retry controls describe the right port');
    assert.match(probe.read('attemptWrites').join(''), /Opening COM316/);
    assert.match(probe.read('attemptWrites').join(''), /connect failed: Failed to open serial port COM316/);
    assert.deepEqual(Array.from(probe.read('activeWrites')), [],
      'COM7 must not receive another port\'s connection progress or failure');
  } finally {
    probe.cleanup();
  }
});

test('a failed serial open can be closed from its capsule without a backend disconnect', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const requests = [];
    probe.sandbox.requestJson = async (url) => {
      requests.push(url);
      if (url === '/api/serial/connect') throw new Error('port is in use');
      if (url.includes('/disconnect')) throw new Error('Session not found');
      if (url === '/api/sessions') return { sessions: [] };
      if (url === '/api/recent-sessions') return { recentSessions: [] };
      return {};
    };

    await probe.call('connectPort', { portOverride: 'COM316', baudrate: 115200 });
    const attemptId = probe.read(
      `(state.sessionsCache.find((session) => session.port === 'COM316') || {}).sessionId || ''`
    );
    assert.match(attemptId, /^local_serial_attempt_/);
    assert.equal(probe.read(`terminalMap.has(${JSON.stringify(attemptId)})`), true);
    assert.match(probe.read('els.terminalSessionTabs.innerHTML'), /COM316/);

    requests.length = 0;
    await probe.call('disconnectSession', attemptId);

    assert.deepEqual(requests.filter((url) => url.includes('/disconnect')), [],
      'a renderer-only failed attempt must not ask the backend to disconnect it');
    assert.equal(probe.read(
      `state.sessionsCache.some((session) => session.sessionId === ${JSON.stringify(attemptId)})`
    ), false);
    assert.equal(probe.read(`terminalMap.has(${JSON.stringify(attemptId)})`), false);
    assert.equal(probe.read('state.sessionId'), '');
    assert.doesNotMatch(probe.read('els.terminalSessionTabs.innerHTML'), /COM316/);
  } finally {
    probe.cleanup();
  }
});

test('retrying a failed session selects its terminal and keeps connection text there', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      globalThis.activeWrites = [];
      globalThis.targetWrites = [];
      globalThis.selectedSessions = [];
      state.sessionId = 'sess_229';
      state.activeTerminalKey = 'sess_229';
      state.activeTab = 'terminal';
      state.sessionsCache = [
        { sessionId: 'sess_229', type: 'serial', port: 'COM229', baudrate: 921600, state: 'connected' },
        { sessionId: 'sess_299', type: 'serial', port: 'COM299', baudrate: 921600, state: 'failed' },
      ];
      terminalMap.clear();
      terminalMap.set('sess_229', { xterm: { write(text) { activeWrites.push(text); } }, slot: { style: {} }, text: '' });
      terminalMap.set('sess_299', { xterm: { write(text) { targetWrites.push(text); } }, slot: { style: {} }, text: '' });
      xterm = terminalMap.get('sess_229').xterm;
      selectSessionForView = (sessionId) => {
        selectedSessions.push(sessionId);
        state.sessionId = sessionId;
        state.activeTerminalKey = sessionId;
        xterm = terminalMap.get(sessionId).xterm;
      };
    `);
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') throw new Error('port not found');
      return {};
    };

    await probe.call('connectPort', {
      sessionId: 'sess_299', portOverride: 'COM299', baudrate: 921600,
    });

    assert.deepEqual(Array.from(probe.read('selectedSessions')), ['sess_299']);
    assert.equal(probe.read('state.sessionId'), 'sess_299');
    assert.match(probe.read('targetWrites').join(''), /Opening COM299 @ 921600/);
    assert.match(probe.read('targetWrites').join(''), /connect failed: port not found/);
    assert.deepEqual(Array.from(probe.read('activeWrites')), [],
      'COM229 must not receive COM299 connection progress or failures');
  } finally {
    probe.cleanup();
  }
});

test('a background reconnect writes only to its own session terminal', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read(`
      globalThis.activeWrites = [];
      globalThis.targetWrites = [];
      state.sessionId = 'sess_229';
      state.activeTerminalKey = 'sess_229';
      state.sessionsCache = [
        { sessionId: 'sess_229', type: 'serial', port: 'COM229', baudrate: 921600, state: 'connected' },
        { sessionId: 'sess_299', type: 'serial', port: 'COM299', baudrate: 921600, state: 'failed' },
      ];
      terminalMap.clear();
      terminalMap.set('sess_229', { xterm: { write(text) { activeWrites.push(text); } }, slot: { style: {} }, text: '' });
      terminalMap.set('sess_299', { xterm: { write(text) { targetWrites.push(text); } }, slot: { style: {} }, text: '' });
      xterm = terminalMap.get('sess_229').xterm;
    `);
    probe.sandbox.requestJson = async (url) => {
      if (url === '/api/serial/connect') throw new Error('still absent');
      return {};
    };

    await probe.call('connectPort', { portOverride: 'COM299', fromReconnect: true });

    assert.equal(probe.read('state.sessionId'), 'sess_229');
    assert.match(probe.read('targetWrites').join(''), /connect failed: still absent/);
    assert.deepEqual(Array.from(probe.read('activeWrites')), []);
  } finally {
    probe.cleanup();
  }
});

test('highlight rules match device prompts ending in punctuation and split across slow reads', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    // The carry-over flush is timer driven; the boot sandbox stubs timers.
    probe.sandbox.setTimeout = setTimeout;
    probe.sandbox.clearTimeout = clearTimeout;
    probe.read(`
      globalThis.__hl = {};
      for (const ww of [false, true]) {
        state.highlightRules = compileHighlightRules([
          { text: 'root@OpenWrt:', bold: true, caseSensitive: true, wholeWord: ww },
        ]);
        const key = 'ww' + ww;
        __hl[key] = { whole: '', split: '' };
        createHighlightWriteWrapper((t) => { __hl[key].whole += t; })('ls\\r\\nroot@OpenWrt:~# ');
        const split = createHighlightWriteWrapper((t) => { __hl[key].split += t; });
        split('\\r\\nroot@Op');
        setTimeout(() => split('enWrt:~# '), 150);
      }
    `);
    await new Promise((resolve) => setTimeout(resolve, 400));
    const hit = '\x1b[1mroot@OpenWrt:\x1b[0m~# ';
    for (const key of ['wwfalse', 'wwtrue']) {
      const out = probe.read(`__hl.${key}`);
      assert.ok(out.whole.endsWith(hit), `${key} whole chunk: ${JSON.stringify(out.whole)}`);
      assert.ok(out.split.endsWith(hit), `${key} split chunk: ${JSON.stringify(out.split)}`);
    }
  } finally {
    probe.cleanup();
  }
});

test('device echo reaches the terminal without waiting for an animation frame', async () => {
  // WebKitGTK can deliver requestAnimationFrame hundreds of milliseconds late,
  // which held every echoed keystroke in the queue that long. The harness's
  // requestAnimationFrame never fires, so only a timer-driven flush passes.
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.setTimeout = setTimeout;
    probe.sandbox.clearTimeout = clearTimeout;
    const output = [];
    probe.sandbox.writeMonitoredTerminal = (term, text) => output.push(text);
    probe.read(`terminalMap.set('echo-1', { xterm: {}, text: '' }); state.activeTerminalKey = 'echo-1';`);
    await probe.call('handleSocketMessage', {
      type: 'serial.data', sessionId: 'echo-1', bytes: Buffer.from('c'),
    });
    await probe.call('handleSocketMessage', {
      type: 'serial.data', sessionId: 'echo-1', bytes: Buffer.from('d'),
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.deepEqual(output, ['cd'], 'chunks queued before the flush still go out as one write');
  } finally {
    probe.cleanup();
  }
});

test('highlight wrapper writes keystroke echo at once instead of holding it for a rule match', async () => {
  // `t` at the start of a line is a prefix of the `timeout` rule, so as device
  // output it is held for up to CARRY_HOLD_MAX_MS. As the echo of a key the
  // user just typed it must appear immediately, or typing stutters.
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.setTimeout = setTimeout;
    probe.sandbox.clearTimeout = clearTimeout;
    probe.read(`
      state.highlightRules = compileHighlightRules([
        { text: 'timeout', style: 'warning', caseSensitive: false, wholeWord: true },
      ]);
      globalThis.__hl = { device: '', echo: '' };
      const device = createHighlightWriteWrapper((t) => { __hl.device += t; });
      device('OK\\r\\n');
      device('t');
      const echo = createHighlightWriteWrapper((t) => { __hl.echo += t; });
      echo('OK\\r\\n');
      echo.probexNoteInput();
      echo('t');
    `);
    const out = probe.read('__hl');
    assert.equal(out.device, 'OK\r\n', 'device output keeps its tail for cross-chunk matching');
    assert.equal(out.echo, 'OK\r\nt', 'echo after a keystroke is written synchronously');
  } finally {
    probe.cleanup();
  }
});

test('analysis snapshot rescans only the screen and renumbers kept scrollback results on trim', async () => {
  // Walking the whole scrollback on every refresh stuttered the terminal while
  // the dock was open. Scrollback rows never change, so only the screen is read
  // again; a trim of the full buffer shifts the kept results instead.
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const rows = 5;
    const lines = Array.from({ length: 30 }, (_, i) => `line ${i}`);
    lines[3] = 'Kernel panic - not syncing';
    let reads = 0;
    const markers = [];
    const active = {
      get length() { return lines.length; },
      get baseY() { return lines.length - rows; },
      cursorY: rows - 1,
      getLine: (row) => (row in lines ? {
        isWrapped: false,
        translateToString: () => { reads += 1; return lines[row]; },
      } : undefined),
    };
    const term = {
      cols: 80,
      buffer: { active },
      registerMarker(offset) {
        const marker = { line: active.baseY + active.cursorY + offset, isDisposed: false, dispose() { marker.isDisposed = true; } };
        markers.push(marker);
        return marker;
      },
    };
    probe.sandbox.activeTerminalEntry = () => ({ xterm: term });
    probe.call('refreshAnalysisSnapshot');
    assert.deepEqual(JSON.parse(probe.read('JSON.stringify(state.analysis.problems.map((p) => p.row))')), [3]);

    // The full buffer drops its two oldest rows as two new ones arrive.
    lines.splice(0, 2);
    lines.push('Kernel panic - not syncing', 'line 31');
    for (const marker of markers) { marker.line -= 2; }
    reads = 0;
    probe.call('refreshAnalysisSnapshot');
    assert.deepEqual(JSON.parse(probe.read('JSON.stringify(state.analysis.problems.map((p) => p.row))')), [1, 28]);
    assert.equal(probe.read('state.analysis.lines.length'), 30);
    assert.deepEqual(JSON.parse(probe.read('JSON.stringify(state.analysis.lines.map((l) => l.row))')), lines.map((_, i) => i));
    // The screen, plus the two rows that scrolled off it since the last refresh.
    assert.equal(reads, rows + 2);
  } finally {
    probe.cleanup();
  }
});

test('highlight wrapper releases write callbacks without waiting for the carried prompt tail', async () => {
  // The device feed waits for each write callback before sending the next
  // chunk. Holding the callback for the unterminated tail stalled the feed until
  // the carry timer fired, flushing `root@Op` before `enWrt:~# ` could arrive.
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.sandbox.setTimeout = setTimeout;
    probe.sandbox.clearTimeout = clearTimeout;
    probe.read(`
      state.highlightRules = compileHighlightRules([
        { text: 'root@OpenWrt:', bold: true, caseSensitive: true, wholeWord: true },
      ]);
      globalThis.__hl = { out: '', applied: 0 };
      const wrapped = createHighlightWriteWrapper((text, cb) => {
        __hl.out += text;
        if (cb) { setTimeout(cb, 1); }
      });
      const chunks = [];
      for (let i = 0; i < 20; i += 1) { chunks.push('\\r\\nroot@Op', 'enWrt:~# '); }
      const feed = () => {
        const next = chunks.shift();
        if (next === undefined) { return; }
        wrapped(next, () => { __hl.applied += 1; feed(); });
      };
      feed();
    `);
    await new Promise((resolve) => setTimeout(resolve, 300));
    const out = probe.read('__hl');
    assert.equal(out.applied, 40, 'every chunk callback must fire promptly');
    const hits = out.out.split('\x1b[1mroot@OpenWrt:\x1b[0m').length - 1;
    assert.equal(hits, 20, JSON.stringify(out.out));
  } finally {
    probe.cleanup();
  }
});
