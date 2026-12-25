const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function createBreathDot() {
  const styleProps = new Map();
  const animation = { animationName: 'probeterm-breath', playbackRate: 1 };
  const dot = {
    style: {
      animationDuration: '',
      setProperty(name, value) { styleProps.set(name, value); },
    },
    getAnimations: () => [animation],
  };
  return { dot, styleProps, animation };
}

test('breathing rate rises with input energy and returns to a resting pace', async () => {
  const { dot, styleProps, animation } = createBreathDot();
  const busyClasses = new Set(['hidden']);
  const busyBadge = {
    classList: {
      toggle(name, force) {
        if (force) busyClasses.add(name);
        else busyClasses.delete(name);
      },
    },
  };
  const probe = bootRenderer({
    querySelector: { '#footer-runtime .status-dot': () => dot },
    elements: { 'footer-runtime-busy': () => busyBadge },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);

    for (const eventName of ['pointerdown', 'keydown', 'wheel', 'pointermove']) {
      assert.ok(probe.documentHandlers.get(eventName)?.length, `${eventName} must feed the breathing light`);
    }

    let now = 1_000_000;
    let intervalFn = null;
    let intervalDelay = 0;
    let intervalId = 0;
    let nextIntervalId = 1;
    let clearedIntervals = 0;
    probe.sandbox.Date = { now: () => now };
    probe.sandbox.setInterval = (callback, delay) => {
      intervalFn = callback;
      intervalDelay = delay;
      intervalId = nextIntervalId++;
      return intervalId;
    };
    probe.sandbox.clearInterval = (id) => {
      if (id === intervalId) intervalFn = null;
      clearedIntervals += 1;
    };

    const pointerHandler = probe.documentHandlers.get('pointerdown')[0];
    const keyHandler = probe.documentHandlers.get('keydown')[0];

    // Sustained fast typing and clicking should drive the LED near its running pace.
    for (let step = 0; step < 80; step += 1) {
      now += 100;
      pointerHandler({});
      if (step % 2 === 0) keyHandler({ repeat: false });
      intervalFn?.();
    }

    const activeBpm = probe.read('breathState.bpm');
    assert.equal(intervalDelay, 100);
    assert.ok(activeBpm > 36 && activeBpm <= 40, `expected an exercised rate, got ${activeBpm}`);
    assert.ok(animation.playbackRate > 6, 'the CSS animation should play faster than its resting cycle');
    assert.equal(styleProps.get('--breath-bpm'), activeBpm.toFixed(1));

    // Busy-state updates must toggle the badge without replacing the LED node.
    probe.call('setBusy', true);
    assert.equal(busyClasses.has('hidden'), false);
    probe.call('setBusy', false);
    assert.equal(busyClasses.has('hidden'), true);

    // Once input stops, breathing slows smoothly and eventually parks at sleep pace.
    for (let step = 0; step < 150 && intervalFn; step += 1) {
      now += 100;
      intervalFn();
    }

    assert.equal(intervalFn, null, 'the activity timer should stop once energy has drained');
    assert.ok(clearedIntervals >= 1);
    assert.equal(probe.read('breathState.bpm'), 6);
    assert.equal(probe.read('breathState.energy'), 0);
    assert.equal(animation.playbackRate, 1, 'idle breathing keeps the 10-second native CSS cycle');
    assert.equal(dot.style.animationDuration, '');
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});

test('input-rate curve spans sleep to vigorous breathing and ignores key repeats', async () => {
  const { dot } = createBreathDot();
  const probe = bootRenderer({ querySelector: { '#footer-runtime .status-dot': () => dot } });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.equal(probe.call('breathBpmForActivityRate', 0), 6);
    assert.ok(probe.call('breathBpmForActivityRate', 1) > 12);
    assert.ok(probe.call('breathBpmForActivityRate', 4) > 28);
    assert.ok(probe.call('breathBpmForActivityRate', 100) > 39.9);
    assert.ok(probe.call('breathBpmForActivityRate', 100) <= 40);

    const keyHandler = probe.documentHandlers.get('keydown')[0];
    keyHandler({ repeat: true });
    assert.equal(probe.read('breathState.energy'), 0, 'auto-repeat must not keep the app at full exertion');
    keyHandler({ repeat: false });
    assert.ok(probe.read('breathState.energy') > 0);
    assert.deepEqual(probe.failures, [], `boot reported:\n${probe.failures.join('\n')}`);
  } finally {
    probe.cleanup();
  }
});
