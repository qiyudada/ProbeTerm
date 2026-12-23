'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { bootRenderer } = require('./helpers/boot-renderer.js');

function fakeDecodePopup({ left = 500, top = 400, width = 420, height = 180 } = {}) {
  const classes = new Set(['hidden']);
  const handlers = {};
  const popupHandlers = {};
  const header = {
    addEventListener(event, handler) { handlers[event] = handler; },
  };
  const popup = {
    style: {},
    offsetWidth: width,
    offsetHeight: height,
    innerHTML: '',
    classList: {
      add: (name) => classes.add(name),
      remove: (name) => classes.delete(name),
      contains: (name) => classes.has(name),
    },
    querySelector: (selector) => (selector === '.decode-popup-header' ? header : null),
    addEventListener(event, handler) { popupHandlers[event] = handler; },
    contains: (target) => Boolean(target?.owner === 'decode-popup'),
    getBoundingClientRect() {
      const x = Number.parseFloat(this.style.left) || left;
      const y = Number.parseFloat(this.style.top) || top;
      return { left: x, top: y, width, height, right: x + width, bottom: y + height };
    },
  };
  const results = {
    innerHTML: '',
    addEventListener() {},
  };
  return { popup, results, handlers, popupHandlers, classes };
}

function bootDecodePopup(options) {
  const fixture = fakeDecodePopup(options);
  const probe = bootRenderer();
  probe.sandbox.innerWidth = 1400;
  probe.sandbox.innerHeight = 900;
  const hostHandlers = {};
  probe.sandbox.__decodePopup = fixture.popup;
  probe.sandbox.__decodeResults = fixture.results;
  probe.sandbox.__decodeHost = {
    addEventListener(event, handler) { hostHandlers[event] = handler; },
    getBoundingClientRect: () => ({ left: 300, top: 200, width: 800, height: 500 }),
  };
  probe.read(`
    els.decodePopup = __decodePopup;
    els.decodePopupResults = __decodeResults;
    els.xtermHost = __decodeHost;
  `);
  return { probe, hostHandlers, ...fixture };
}

test('decode popup uses viewport coordinates and opens beside the pointer', () => {
  const { probe, popup } = bootDecodePopup();
  try {
    probe.call('showDecodePopup', [{ type: 'Number', text: '1234567890' }], 500, 400, 'selection');

    assert.equal(popup.style.left, '512px');
    assert.equal(popup.style.top, '212px');
  } finally {
    probe.cleanup();
  }
});

test('decode popup drag follows the pointer and stays inside the viewport', () => {
  const { probe, popup, handlers } = bootDecodePopup({ left: 500, top: 400 });
  try {
    popup.style.left = '500px';
    popup.style.top = '400px';
    probe.call('bindDecodePopup');
    let queuedFrame = null;
    probe.sandbox.requestAnimationFrame = (callback) => { queuedFrame = callback; return 1; };
    const flushFrame = () => {
      const callback = queuedFrame;
      queuedFrame = null;
      callback();
    };

    handlers.mousedown({
      target: { closest: () => null },
      clientX: 500,
      clientY: 400,
      preventDefault() {},
    });
    const documentMove = probe.documentHandlers.get('mousemove').at(-1);
    documentMove({ clientX: 600, clientY: 450 });
    flushFrame();
    assert.deepEqual([popup.style.left, popup.style.top], ['600px', '450px']);

    documentMove({ clientX: 3000, clientY: 3000 });
    flushFrame();
    assert.deepEqual([popup.style.left, popup.style.top], ['972px', '712px']);
  } finally {
    probe.cleanup();
  }
});

test('selection changes without a mouse event reuse the terminal pointer', () => {
  const { probe, popup } = bootDecodePopup();
  try {
    probe.sandbox.setTimeout = (callback) => { callback(); return 1; };
    probe.sandbox.__decodeTerminal = {
      getSelection: () => '1234567890',
    };
    probe.sandbox.BigInt = globalThis.BigInt;
    probe.read('xterm = __decodeTerminal; state.decodeEnabled = true;');

    probe.call('rememberDecodePointer', { clientX: 650, clientY: 420 });
    probe.call('tryDecodeSelection');

    assert.equal(popup.style.left, '662px');
    assert.equal(popup.style.top, '232px');
  } finally {
    probe.cleanup();
  }
});

test('a delayed hover does not replace a double-click selection popup', () => {
  const { probe, popup } = bootDecodePopup();
  try {
    let hasSelection = false;
    let queuedTimer = null;
    let shownAsHover = false;
    probe.sandbox.setTimeout = (callback) => { queuedTimer = callback; return 1; };
    probe.sandbox.__decodeTerminal = {
      hasSelection: () => hasSelection,
      rows: 24,
      _core: { _renderService: { dimensions: { css: { cell: { width: 10, height: 20 } } } } },
      buffer: { active: {
        length: 1,
        viewportY: 0,
        baseY: 0,
        getLine: () => ({ translateToString: () => '1234567890' }),
      } },
    };
    probe.read(`
      xterm = __decodeTerminal;
      state.decodeEnabled = true;
      showDecodePopup = (_results, _x, _y, mode) => {
        if (mode === 'hover') { globalThis.__shownAsHover = true; }
      };
    `);
    probe.sandbox.__shownAsHover = false;

    probe.call('tryDecodeHover', { clientX: 420, clientY: 410 });
    assert.equal(typeof queuedTimer, 'function');
    hasSelection = true;
    queuedTimer();
    shownAsHover = probe.read('__shownAsHover');

    assert.equal(shownAsHover, false);
    assert.equal(popup.style.display || undefined, undefined);
  } finally {
    probe.cleanup();
  }
});

test('moving from the terminal onto a hover popup does not close it', () => {
  const { probe, popup, hostHandlers } = bootDecodePopup();
  try {
    probe.call('bindDecodePopup');
    probe.call('showDecodePopup', [{ type: 'Number', text: '1234567890' }], 500, 400, 'hover');
    hostHandlers.mouseleave({ relatedTarget: { owner: 'decode-popup' } });

    assert.equal(popup.style.display, 'block');
    assert.equal(popup.classList.contains('hidden'), false);
  } finally {
    probe.cleanup();
  }
});
