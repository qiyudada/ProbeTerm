const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function fakeTerminalClass(events, { failWebgl = false } = {}) {
  return class {
    constructor() {}
    onRender() {}
    onResize() {}
    onScroll() {}
    onWriteParsed() {}
    open() {}
    loadAddon(addon) {
      events.push(`load:${addon.kind}`);
      if (failWebgl && addon.kind === 'webgl') {
        throw new Error('WebGL2 not supported');
      }
      addon.activate?.();
    }
  };
}

function fakeWebglAddon(events, onContextLoss = null) {
  return class {
    constructor() { this.kind = 'webgl'; }
    onContextLoss(handler) { if (onContextLoss) onContextLoss(handler); }
    dispose() { events.push('dispose:webgl'); }
  };
}

function fakeCanvasAddon() {
  return class {
    constructor() { this.kind = 'canvas'; }
  };
}

async function boot() {
  const probe = bootRenderer();
  await new Promise((resolve) => setTimeout(resolve, 60));
  probe.sandbox.FitAddon = null;
  return probe;
}

test('the terminal renderer prefers WebGL and falls back to Canvas when WebGL2 is unavailable', async () => {
  const probe = await boot();
  try {
    const events = [];
    probe.sandbox.Terminal = fakeTerminalClass(events, { failWebgl: true });
    probe.sandbox.WebglAddon = { WebglAddon: fakeWebglAddon(events) };
    probe.sandbox.CanvasAddon = { CanvasAddon: fakeCanvasAddon() };

    probe.call('createTerminalInstance', { host: { appendChild() {} }, scrollback: 10000 });

    assert.deepEqual(events, ['load:webgl', 'dispose:webgl', 'load:canvas'],
      'a failed WebGL activation must be disposed before Canvas takes over');
  } finally {
    probe.cleanup();
  }
});

test('losing the WebGL context swaps the terminal to Canvas once', async () => {
  const probe = await boot();
  try {
    const events = [];
    let loseContext = null;
    probe.sandbox.Terminal = fakeTerminalClass(events);
    probe.sandbox.WebglAddon = {
      WebglAddon: fakeWebglAddon(events, (handler) => { loseContext = handler; }),
    };
    probe.sandbox.CanvasAddon = { CanvasAddon: fakeCanvasAddon() };

    probe.call('createTerminalInstance', { host: { appendChild() {} }, scrollback: 10000 });
    assert.deepEqual(events, ['load:webgl']);
    assert.equal(typeof loseContext, 'function');

    loseContext();
    loseContext();
    assert.deepEqual(events, ['load:webgl', 'dispose:webgl', 'load:canvas'],
      'repeated loss events must not stack Canvas renderers');
  } finally {
    probe.cleanup();
  }
});
