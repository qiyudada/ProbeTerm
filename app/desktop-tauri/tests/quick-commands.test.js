const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer');

function control(value = '') {
  return {
    value,
    checked: false,
    disabled: false,
    hidden: false,
    textContent: '',
    focused: false,
    scrolled: false,
    style: {},
    classList: { add() {}, remove() {} },
    addEventListener() {},
    setAttribute() {},
    focus() { this.focused = true; },
    scrollIntoView() { this.scrolled = true; },
  };
}

function byId(probe, id) {
  return probe.sandbox.document.getElementById(id);
}

function quickCommandHarness() {
  const elements = {
    'quick-command-list': () => ({ innerHTML: '', querySelectorAll: () => [] }),
    'qc-search': () => control(),
    'qc-manage-list': () => ({ innerHTML: '', querySelectorAll: () => [] }),
    'qc-manage-form': () => control(),
    'qc-edit-name': () => control(),
    'qc-edit-category': () => control('custom'),
    'qc-edit-command': () => control(),
    'qc-edit-desc': () => control(),
    'qc-edit-tags': () => control(),
    'qc-edit-favorite': () => ({ checked: false }),
    'qc-edit-save': () => control(),
    'qc-edit-error': () => control(),
  };
  const probe = bootRenderer({ elements });
  probe.read('state.profile.quickCommands = []');
  return probe;
}

test('quick command groups normalize and move as complete category order', () => {
  const probe = quickCommandHarness();
  try {
    assert.deepEqual(
      Array.from(probe.call('qcNormalizeGroupOrder', ['linux', 'bogus', 'linux'])),
      ['linux', 'at', 'custom'],
    );
    assert.deepEqual(
      Array.from(probe.call('qcMoveGroupInOrder', ['at', 'linux', 'custom'], 'custom', 'at', false)),
      ['custom', 'at', 'linux'],
    );
    assert.deepEqual(
      Array.from(probe.call('qcMoveGroupInOrder', ['at', 'linux', 'custom'], 'at', 'linux', true)),
      ['linux', 'at', 'custom'],
    );
  } finally {
    probe.cleanup();
  }
});

test('the quick command group order is carried into saved settings', () => {
  const probe = quickCommandHarness();
  try {
    probe.read("state.quickCommandGroupOrder = ['linux', 'custom', 'at']");
    const settings = probe.call('readAppSettings');
    assert.deepEqual(Array.from(settings.quickCommandGroupOrder), ['linux', 'custom', 'at']);
  } finally {
    probe.cleanup();
  }
});

test('a new quick command can omit its display name', async () => {
  const probe = quickCommandHarness();
  try {
    probe.sandbox.saveProfile = async () => true;
    byId(probe, 'qc-edit-command').value = 'AT+TEST';

    assert.equal(await probe.call('qcSaveEdit'), true);
    const commands = probe.read('state.profile.quickCommands');
    assert.equal(commands.length, 1);
    assert.equal(commands[0].name, 'AT+TEST');
    assert.equal(commands[0].command, 'AT+TEST');
  } finally {
    probe.cleanup();
  }
});

test('a quick command without command text reports the problem instead of silently returning', async () => {
  const probe = quickCommandHarness();
  try {
    assert.equal(await probe.call('qcSaveEdit'), false);
    assert.equal(byId(probe, 'qc-edit-error').textContent, 'Command is required.');
    assert.equal(byId(probe, 'qc-edit-error').hidden, false);
    assert.equal(byId(probe, 'qc-edit-command').focused, true);
    assert.equal(probe.read('state.profile.quickCommands.length'), 0);
  } finally {
    probe.cleanup();
  }
});
