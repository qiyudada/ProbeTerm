const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

const EMOJI = /[\u{1F000}-\u{1FAFF}\u{2600}-\u{27BF}]/u;

function terminalTarget() {
  const target = {
    tagName: 'DIV',
    closest(selector) { return selector === '.xterm' ? target : null; },
  };
  return target;
}

test('the app right-click menu is terminal-aware and drawn with probeX SVG icons', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read('els.xtermHost = { contains: () => false }; state.sessionId = "session-1";');
    probe.sandbox.activeTerminalHasSelection = () => true;

    const model = probe.call('buildAppContextMenuModel', terminalTarget());
    assert.equal(model.header, 'Terminal');
    assert.ok(model.items.some((item) => item.id === 'copy' && !item.disabled));
    assert.ok(model.items.some((item) => item.id === 'find-terminal'));
    assert.ok(model.items.some((item) => item.id === 'clear-terminal'));
    assert.ok(model.items.some((item) => item.id === 'settings'));

    const markup = probe.call('appContextMenuMarkup', model.items);
    assert.match(markup, /<use href="#i-copy"/);
    assert.match(markup, /<use href="#i-search"/);
    assert.doesNotMatch(markup, EMOJI, 'host-independent context menus must not fall back to emoji glyphs');
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('right-clicking a text field offers text editing without terminal-only actions', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    probe.read('els.xtermHost = { contains: () => false }; state.sessionId = "";');
    const input = {
      tagName: 'INPUT',
      type: 'text',
      isContentEditable: false,
      selectionStart: 2,
      selectionEnd: 5,
    };

    const model = probe.call('buildAppContextMenuModel', input);
    assert.equal(model.header, 'Text editing');
    assert.equal(model.editTarget, input);
    assert.ok(model.items.some((item) => item.id === 'cut' && !item.disabled));
    assert.ok(model.items.some((item) => item.id === 'copy' && !item.disabled));
    assert.ok(model.items.some((item) => item.id === 'paste' && !item.disabled));
    assert.equal(model.items.some((item) => item.id === 'find-terminal'), false);
    assert.equal(model.items.some((item) => item.id === 'clear-terminal'), false);
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});
