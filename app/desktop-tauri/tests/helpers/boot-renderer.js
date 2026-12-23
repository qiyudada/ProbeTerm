// Shared harness for tests that need the real renderer.js running.
//
// Extracted from renderer-boot.test.js so several test files can boot the
// renderer without each of them re-registering renderer-boot's own tests.

const fs = require('fs');
const path = require('path');
const vm = require('vm');

const appRoot = path.resolve(__dirname, '..', '..', 'src');

/**
 * Boots renderer.js against a permissive DOM stub.
 *
 * The stub answers every property access with another stub, so the point is not
 * to simulate a browser but to run the real top-level code and boot() sequence.
 * That catches the class of bug that silently kills the UI: a `const`/`let`
 * referenced from the synchronous boot path before its declaration is
 * evaluated. Those throw a TDZ ReferenceError partway through bindUi(), which
 * aborts every listener registration after it — the app still renders, but most
 * buttons stop responding.
 */
function bootRenderer({ elements, createElement, querySelector, querySelectorAll, platform, initialAppearance, initialTheme, fetch, localStorage } = {}) {
  const listeners = new Map();
  const documentHandlers = new Map();
  // id -> factory. Real elements are substituted in for the handful of ids a
  // test needs to observe; everything else keeps the permissive stub.
  const elementFactories = elements || {};
  // selector -> factory, for the single nodes querySelector resolves. The
  // workspace is the one the dock needs: its classes and custom property are
  // half of the feature's state, so a test asserting the dock opened has to see
  // them rather than the permissive null the rest of the suite lives with.
  const queryOne = querySelector || {};
  // selector -> factory, for the collections querySelectorAll hands back whole.
  const queryAll = querySelectorAll || {};
  const elementInstances = new Map();

  function mk(name) {
    const target = function () {};
    return new Proxy(target, {
      get(obj, prop) {
        if (prop === 'then') { return undefined; }            // never a thenable
        if (prop === Symbol.toPrimitive) { return () => `[${name}]`; }
        if (prop === Symbol.iterator) { return function* () {}; }
        if (prop === 'toString') { return () => `[${name}]`; }
        if (prop === 'length') { return 0; }
        if (prop === 'addEventListener') {
          return (event, handler) => {
            const key = `${obj.__id || name}`;
            if (!listeners.has(key)) { listeners.set(key, new Set()); }
            listeners.get(key).add(event);
            if (key === 'document' && typeof handler === 'function') {
              if (!documentHandlers.has(event)) { documentHandlers.set(event, []); }
              documentHandlers.get(event).push(handler);
            }
          };
        }
        if (prop in obj) { return obj[prop]; }
        const value = mk(`${name}.${String(prop)}`);
        obj[prop] = value;
        return value;
      },
      set(obj, prop, value) { obj[prop] = value; return true; },
      apply() { return mk(`${name}()`); },
      construct() { return mk(`new ${name}`); },
      has() { return true; },
    });
  }

  const document = mk('document');
  document.getElementById = (id) => {
    if (elementFactories[id]) {
      if (!elementInstances.has(id)) { elementInstances.set(id, elementFactories[id]()); }
      return elementInstances.get(id);
    }
    const el = mk(`#${id}`);
    el.__id = `#${id}`;
    return el;
  };
  document.querySelector = (selector) => {
    if (!queryOne[selector]) { return null; }
    const key = `query:${selector}`;
    if (!elementInstances.has(key)) { elementInstances.set(key, queryOne[selector]()); }
    return elementInstances.get(key);
  };
  // Empty by default: the fixture the other tests want. A test that needs a
  // collection the renderer reads wholesale -- the rail buttons, which arrive
  // through querySelectorAll rather than getElementById -- supplies one here.
  document.querySelectorAll = (selector) => (queryAll[selector] ? queryAll[selector]() : []);
  // Substituted for the whole test when supplied: the approval cards are built from
  // real elements, so asserting on them needs nodes that keep their children.
  document.createElement = createElement || (() => mk('el'));
  document.body = mk('body');

  const base = {
    console,
    document,
    clearTimeout: () => {},
    setInterval: () => 0,
    clearInterval: () => {},
    requestAnimationFrame: () => 0,
    cancelAnimationFrame: () => {},
    TextDecoder,
    TextEncoder,
    Buffer,
    URLSearchParams,
    fetch: fetch || (() => Promise.resolve({ ok: true, json: () => Promise.resolve({}) })),
    WebSocket: function WebSocketStub() { return mk('ws'); },
    process: { platform: 'linux', env: {} },
  };
  if (localStorage) base.localStorage = localStorage;

  // The get trap answers every unknown name with a stub, and for a contextified
  // Proxy sandbox that includes the context's own intrinsics: without this list,
  // `Math` inside the renderer is a stub, so `Math.max(...)` returns a proxy and
  // every computation downstream of it silently becomes NaN. Only pure language
  // intrinsics are forwarded; DOM and Electron globals stay stubbed so the boot
  // path behaves the same way for every test.
  for (const name of [
    'Math', 'JSON', 'Date', 'Number', 'Object', 'Array', 'String', 'Boolean',
    'RegExp', 'Error', 'TypeError', 'RangeError', 'SyntaxError', 'Map', 'Set',
    'WeakMap', 'WeakSet', 'Promise', 'Symbol', 'Proxy', 'Reflect', 'Intl',
    'parseInt', 'parseFloat', 'isNaN', 'isFinite', 'encodeURIComponent',
    'decodeURIComponent', 'structuredClone', 'queueMicrotask', 'atob', 'btoa',
  ]) {
    base[name] = globalThis[name];
  }
  const sandbox = new Proxy(base, {
    get(obj, prop) {
      if (prop in obj) { return obj[prop]; }
      const value = mk(String(prop));
      obj[prop] = value;
      return value;
    },
    set(obj, prop, value) { obj[prop] = value; return true; },
    has() { return true; },
  });
  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;
  base.probexDesktop = {
    appName: 'ProbeTerm',
    appVersion: '0.0.0',
    initialAppearance,
    initialTheme,
    // Read by renderer.js at script-evaluation time to pick the terminal
    // keymap, so it has to be in place before the sources run below.
    platform: platform || 'linux',
    apiBaseUrl: 'http://127.0.0.1:1',
    wsUrl: 'ws://127.0.0.1:1/ws',
    showOpenDialog: () => Promise.resolve({}),
    showSaveDialog: () => Promise.resolve({ canceled: true }),
  };

  const failures = [];
  const context = vm.createContext(sandbox);
  for (const file of ['theme.js', 'i18n-zh.js', 'i18n.js', 'tracker-model.js', 'analysis-model.js', 'work-memory-model.js', 'agent-access-model.js', 'renderer.js']) {
    try {
      vm.runInContext(fs.readFileSync(path.join(appRoot, file), 'utf8'), context, { filename: file });
    } catch (error) {
      failures.push(`${file}: ${error.name}: ${error.message}`);
    }
  }

  // Async boot steps surface as unhandled rejections rather than throws.
  const onRejection = (reason) => failures.push(`unhandledRejection: ${reason && reason.message}`);
  process.on('unhandledRejection', onRejection);
  return {
    listeners,
    documentHandlers,
    failures,
    sandbox,
    // Instances built from `elements` factories, so a test can observe a stub
    // element (classes, value) instead of only whether it was wired up.
    element: (id) => elementInstances.get(id) || null,
    // Top-level function declarations land on the contextified global, so tests
    // can call the real renderer functions and swap in fakes for anything the
    // function under test reaches out to.
    call: (name, ...args) => sandbox[name](...args),
    // Top-level `const`/`let` -- `state` above all -- live in the context's
    // global lexical scope, which is deliberately not reachable as a property of
    // the sandbox object. A later script in the same context does see them, so
    // that is how a test reads (or assigns) renderer state.
    read: (expression) => vm.runInContext(expression, context),
    cleanup: () => process.off('unhandledRejection', onRejection),
  };
}

module.exports = { bootRenderer, appRoot };
