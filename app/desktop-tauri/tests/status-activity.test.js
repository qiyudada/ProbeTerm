const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

test('status LEDs glow for user input and fade back after a short pause', async () => {
  const classes = new Set();
  const statusBar = {
    classList: {
      add(name) { classes.add(name); },
      remove(name) { classes.delete(name); },
    },
  };
  const probe = bootRenderer({ querySelector: { '.status-bar': () => statusBar } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));

    let flashTimer = null;
    let flashDelay = 0;
    let clearedTimers = 0;
    probe.sandbox.clearTimeout = () => { clearedTimers += 1; };
    probe.sandbox.setTimeout = (callback, delay) => {
      flashTimer = callback;
      flashDelay = delay;
      return 41;
    };

    for (const eventName of ['pointerdown', 'keydown', 'wheel']) {
      assert.ok(probe.documentHandlers.get(eventName)?.length, `${eventName} must trigger the LED activity`);
    }
    const pointerHandler = probe.documentHandlers.get('pointerdown').at(-1);
    pointerHandler({ type: 'pointerdown' });
    assert.equal(classes.has('is-user-active'), true);
    assert.equal(flashDelay, 180);

    pointerHandler({ type: 'pointerdown' });
    assert.equal(clearedTimers, 1, 'another input should restart the idle timer');
    assert.equal(typeof flashTimer, 'function');
    flashTimer();
    assert.equal(classes.has('is-user-active'), false);
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});
