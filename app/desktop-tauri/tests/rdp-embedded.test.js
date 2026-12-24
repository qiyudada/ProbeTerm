const assert = require('node:assert/strict');
const test = require('node:test');
const { bootRenderer } = require('./helpers/boot-renderer.js');

function classList() {
  const values = new Set();
  return {
    add: (...names) => names.forEach((name) => values.add(name)),
    remove: (...names) => names.forEach((name) => values.delete(name)),
    toggle: (name, force) => {
      const next = force === undefined ? !values.has(name) : Boolean(force);
      if (next) values.add(name); else values.delete(name);
      return next;
    },
    contains: (name) => values.has(name),
  };
}

function fakeElement(tag, canvases) {
  const canvas = String(tag).toLowerCase() === 'canvas';
  const element = {
    tagName: String(tag).toUpperCase(),
    children: [],
    listeners: {},
    attrs: {},
    style: {
      setProperty(name, value) { this[name] = value; },
      removeProperty(name) { delete this[name]; },
      getPropertyValue(name) { return this[name] || ''; },
    },
    dataset: {},
    classList: classList(),
    textContent: '',
    puts: [],
    draws: [],
    appendChild(child) { this.children.push(child); child.parentElement = this; return child; },
    addEventListener(type, handler) { (this.listeners[type] ||= []).push(handler); },
    setAttribute(name, value) { this.attrs[name] = String(value); },
    getAttribute(name) { return this.attrs[name] ?? null; },
    removeAttribute(name) { delete this.attrs[name]; },
    querySelector() { return null; },
    querySelectorAll() { return []; },
    focus() { this.focused = true; },
    setPointerCapture(id) { this.captured = id; },
    getBoundingClientRect() { return { left: 0, top: 0, width: 640, height: 400 }; },
  };
  if (canvas) {
    element.getContext = () => ({
      createImageData(width, height) {
        return { width, height, data: new Uint8ClampedArray(width * height * 4) };
      },
      putImageData(image, x, y) {
        element.puts.push({ image, x, y, data: [...image.data] });
      },
      drawImage(source, x, y) {
        element.draws.push({ source, x, y });
      },
    });
    canvases.push(element);
  }
  return element;
}

function fire(element, type, extra = {}) {
  let prevented = false;
  let stopped = false;
  const event = {
    ...extra,
    preventDefault() { prevented = true; },
    stopPropagation() { stopped = true; },
  };
  for (const handler of element.listeners[type] || []) handler(event);
  return { prevented, stopped };
}

test('RDP patches assemble on the offscreen canvas and key/mouse input reaches the API', async () => {
  const canvases = [];
  const panel = fakeElement('section', canvases);
  const liveBody = fakeElement('div', canvases);
  const host = fakeElement('div', canvases);
  const workspace = fakeElement('main', canvases);
  host.closest = (selector) => {
    if (selector === '.terminal-live-panel') return panel;
    if (selector === '.terminal-live-body') return liveBody;
    return null;
  };
  const probe = bootRenderer({
    createElement: (tag) => fakeElement(tag, canvases),
    elements: { 'xterm-host': () => host },
    querySelector: { '.workspace': () => workspace },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 60));
    const slot = fakeElement('div', canvases);
    probe.sandbox.__rdpSlot = slot;
    probe.sandbox.Uint8Array = Uint8Array;
    probe.sandbox.Uint8ClampedArray = Uint8ClampedArray;
    probe.sandbox.ArrayBuffer = ArrayBuffer;
    probe.sandbox.requestAnimationFrame = (callback) => { callback(); return 1; };
    probe.sandbox.cancelAnimationFrame = () => {};
    probe.read(`
      state.sessionsCache = [{ sessionId: 'rdp_1', type: 'rdp', state: 'connected', port: '10.0.0.5:3389' }];
      terminalMap.set('rdp_1', { slot: __rdpSlot, port: '10.0.0.5:3389', text: '' });
      state.activeTerminalKey = 'rdp_1';
      state.sessionId = 'rdp_1';
    `);

    probe.call('applyRdpFrame', 'rdp_1', {
      sequence: 1,
      width: 4,
      height: 2,
      x: 1,
      y: 1,
      patchWidth: 2,
      patchHeight: 1,
      gap: 0,
      pixels: new Uint8Array([255, 0, 0, 255, 0, 255, 0, 255]),
    });

    const visible = canvases[0];
    const offscreen = canvases[1];
    assert.equal(visible.width, 4);
    assert.equal(visible.height, 2);
    assert.equal(offscreen.width, 4);
    assert.equal(offscreen.height, 2);
    assert.equal(visible.style.width, '640px');
    assert.equal(visible.style.height, '320px');
    assert.equal(offscreen.puts.length, 1);
    assert.equal(offscreen.puts[0].x, 1);
    assert.equal(offscreen.puts[0].y, 1);
    assert.deepEqual(offscreen.puts[0].data, [255, 0, 0, 255, 0, 255, 0, 255]);
    assert.equal(visible.draws.length, 1);
    assert.equal(visible.draws[0].source, offscreen);
    assert.equal(slot.classList.contains('is-rdp'), true);
    assert.equal(workspace.classList.contains('is-rdp-active'), true);
    assert.equal(panel.classList.contains('is-rdp'), true);
    assert.equal(liveBody.classList.contains('is-rdp'), true);
    assert.equal(host.classList.contains('is-rdp-active'), true);

    probe.read("state.activeTerminalKey = ''; state.sessionId = '';");
    probe.call('syncRdpTerminalChrome');
    assert.equal(workspace.classList.contains('is-rdp-active'), false);
    assert.equal(panel.classList.contains('is-rdp'), false);
    assert.equal(liveBody.classList.contains('is-rdp'), false);
    assert.equal(host.classList.contains('is-rdp-active'), false);
    probe.read("state.activeTerminalKey = 'rdp_1'; state.sessionId = 'rdp_1';");
    probe.call('syncRdpTerminalChrome');

    const requests = [];
    probe.sandbox.requestJson = async (url, options) => {
      requests.push({ url, body: structuredClone(options.body) });
      return { ok: true };
    };
    const down = fire(visible, 'pointerdown', {
      button: 0, buttons: 1, pointerId: 7, clientX: 320, clientY: 200,
    });
    assert.equal(down.prevented, true);
    assert.equal(visible.captured, 7);
    const keydown = fire(visible, 'keydown', { code: 'KeyA' });
    assert.equal(keydown.prevented, true);
    assert.equal(keydown.stopped, true);
    fire(visible, 'keyup', { code: 'KeyA' });
    fire(visible, 'wheel', { deltaY: -100, clientX: 160, clientY: 100 });
    await new Promise((resolve) => setImmediate(resolve));

    assert.equal(requests.length, 4);
    assert.equal(requests[0].url, '/api/rdp/rdp_1/input');
    assert.deepEqual(requests[0].body, {
      type: 'mouse', action: 'down', button: 0, buttons: 1, x: 2, y: 1,
    });
    assert.deepEqual(requests[1].body, {
      type: 'key', scancode: 0x1E, extended: false, down: true,
    });
    assert.deepEqual(requests[2].body, {
      type: 'key', scancode: 0x1E, extended: false, down: false,
    });
    assert.deepEqual(requests[3].body, {
      type: 'mouse', action: 'wheel', wheel: 120, x: 1, y: 0,
    });

    const serialized = [];
    let releaseFirst;
    probe.sandbox.requestJson = (url, options) => {
      serialized.push(structuredClone(options.body));
      if (serialized.length === 1) {
        return new Promise((resolve) => { releaseFirst = () => resolve({ ok: true }); });
      }
      return Promise.resolve({ ok: true });
    };
    fire(visible, 'keydown', { code: 'KeyB' });
    fire(visible, 'keyup', { code: 'KeyB' });
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(serialized.length, 1, 'key-up waits for the in-flight key-down request');
    releaseFirst();
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(serialized.map((body) => body.down), [true, false]);

    const frames = [];
    const mouseRequests = [];
    probe.sandbox.requestAnimationFrame = (callback) => {
      frames.push(callback);
      return frames.length;
    };
    probe.sandbox.cancelAnimationFrame = (id) => {
      if (id > 0) frames[id - 1] = null;
    };
    probe.sandbox.requestJson = async (url, options) => {
      mouseRequests.push(structuredClone(options.body));
      return { ok: true };
    };
    fire(visible, 'pointermove', { clientX: 320, clientY: 200, buttons: 1 });
    fire(visible, 'pointerup', { button: 0, buttons: 0, clientX: 320, clientY: 200 });
    for (const callback of frames) if (callback) callback();
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(mouseRequests[0].action, 'up');
    assert.equal(mouseRequests.some((body) => body.action === 'move'), false,
      'a queued move must not overtake the button release');
  } finally {
    probe.cleanup();
  }
});
