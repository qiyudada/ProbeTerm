// ProbeTerm Tauri bridge. Injected before any page script runs.
//
// It gives the unchanged workbench (renderer.js) what Electron's preload used
// to: `window.probexDesktop`. It also moves the page's backend traffic onto
// Tauri IPC:
//   * fetch(`${apiBaseUrl}/api/...`) is answered in-process by the Rust router
//     through `api_request` + a Channel that streams the response body, so
//     JSON, Markdown and SSE responses all work unchanged;
//   * `new WebSocket(wsUrl)` becomes an IPC event subscription. Serial bytes
//     arrive as binary frames carrying a sequence number, so a gap (display
//     frames dropped under load) is reported instead of hidden. Its `send`
//     carries terminal input through a direct one-way-ish Tauri command rather
//     than rebuilding each keystroke as an HTTP request.
// The loopback HTTP server still exists for external callers (MCP, VS Code).
(function installProbexBridge() {
  'use strict';
  const config = __PROBEX_CONFIG__;
  const internals = () => window.__TAURI_INTERNALS__;
  const invoke = (cmd, args, options) => internals().invoke(cmd, args, options);
  const tauri = () => window.__TAURI__;

  function newChannel(onmessage) {
    const Channel = tauri() && tauri().core && tauri().core.Channel;
    if (!Channel) throw new Error('Tauri IPC channel unavailable');
    const channel = new Channel();
    channel.onmessage = onmessage;
    return channel;
  }

  // ── fetch → api_request ───────────────────────────────────────────────
  const nativeFetch = window.fetch.bind(window);
  const apiPrefix = config.apiBaseUrl;
  let requestSeq = 0;

  function headersToPairs(headers) {
    const pairs = [];
    if (!headers) return pairs;
    new Headers(headers).forEach((value, key) => pairs.push([key, value]));
    return pairs;
  }

  async function bodyToText(body) {
    if (body === undefined || body === null) return null;
    if (typeof body === 'string') return body;
    if (body instanceof Blob) return await body.text();
    if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return new TextDecoder().decode(body);
    if (body instanceof URLSearchParams) return body.toString();
    return String(body);
  }

  async function ipcFetch(url, init) {
    const requestId = `req_${Date.now().toString(36)}_${(requestSeq += 1)}`;
    const target = new URL(url);
    const method = (init.method || 'GET').toUpperCase();
    const body = await bodyToText(init.body);
    const signal = init.signal;
    if (signal && signal.aborted) throw new DOMException('The operation was aborted.', 'AbortError');

    return await new Promise((resolve, reject) => {
      let controller = null;
      let settled = false;
      const stream = new ReadableStream({
        start(c) { controller = c; },
        cancel() { invoke('api_abort', { requestId }).catch(() => {}); },
      });
      const onAbort = () => {
        invoke('api_abort', { requestId }).catch(() => {});
        const error = new DOMException('The operation was aborted.', 'AbortError');
        if (!settled) { settled = true; reject(error); }
        try { controller.error(error); } catch { /* already closed */ }
      };
      if (signal) signal.addEventListener('abort', onAbort, { once: true });

      const channel = newChannel((message) => {
        if (message instanceof ArrayBuffer) {
          try { controller.enqueue(new Uint8Array(message)); } catch { /* closed */ }
          return;
        }
        if (Array.isArray(message)) {
          try { controller.enqueue(new Uint8Array(message)); } catch { /* closed */ }
          return;
        }
        if (message && message.kind === 'head') {
          settled = true;
          resolve(new Response(stream, { status: message.status, headers: message.headers }));
        } else if (message && message.kind === 'end') {
          if (signal) signal.removeEventListener('abort', onAbort);
          try { controller.close(); } catch { /* closed */ }
        } else if (message && message.kind === 'error') {
          const error = new TypeError(message.message || 'IPC request failed');
          if (!settled) { settled = true; reject(error); }
          try { controller.error(error); } catch { /* closed */ }
        }
      });

      invoke('api_request', {
        requestId,
        method,
        path: target.pathname + target.search,
        headers: headersToPairs(init.headers),
        body,
        onEvent: channel,
      }).catch((error) => {
        if (!settled) { settled = true; reject(new TypeError(String(error))); }
      });
    });
  }

  window.fetch = function probexFetch(input, init = {}) {
    const url = typeof input === 'string' ? input : (input instanceof URL ? input.href : input.url);
    if (typeof url === 'string' && url.startsWith(apiPrefix + '/api/')) {
      const merged = input instanceof Request ? { method: input.method, headers: input.headers, signal: input.signal, ...init } : init;
      return ipcFetch(url, merged);
    }
    return nativeFetch(input, init);
  };

  // ── WebSocket → events_subscribe ──────────────────────────────────────
  const NativeWebSocket = window.WebSocket;
  const textDecoder = new TextDecoder();

  function decodeDataFrame(buffer) {
    // [u8 kind=1][u64 LE sequence][u16 LE sid length][sid utf8][bytes...]
    const view = new DataView(buffer);
    const sequence = Number(view.getBigUint64(1, true));
    const sidLength = view.getUint16(9, true);
    const sessionId = textDecoder.decode(new Uint8Array(buffer, 11, sidLength));
    const bytes = new Uint8Array(buffer, 11 + sidLength);
    return { sessionId, sequence, bytes };
  }

  function decodeRdpFrame(buffer) {
    // [u8 kind=2][u64 LE sequence][u16 LE sid length][sid utf8]
    // [u16 full width][u16 full height][u16 x][u16 y][u16 patch width][u16 patch height][RGBA...]
    const view = new DataView(buffer);
    const sequence = Number(view.getBigUint64(1, true));
    const sidLength = view.getUint16(9, true);
    const sessionId = textDecoder.decode(new Uint8Array(buffer, 11, sidLength));
    const fields = 11 + sidLength;
    const width = view.getUint16(fields, true);
    const height = view.getUint16(fields + 2, true);
    const x = view.getUint16(fields + 4, true);
    const y = view.getUint16(fields + 6, true);
    const patchWidth = view.getUint16(fields + 8, true);
    const patchHeight = view.getUint16(fields + 10, true);
    const pixels = new Uint8Array(buffer, fields + 12);
    return { sessionId, sequence, width, height, x, y, patchWidth, patchHeight, pixels };
  }

  class ProbexEventSocket extends EventTarget {
    constructor(url) {
      super();
      this.url = url;
      this.readyState = 0;
      this.binaryType = 'arraybuffer';
      this.onopen = null; this.onmessage = null; this.onclose = null; this.onerror = null;
      this._lastSequence = new Map();
      this._lastRdpSequence = new Map();
      this._subscription = null;
      this._inputChain = Promise.resolve();
      const channel = newChannel((message) => this._deliver(message));
      invoke('events_subscribe', { onEvent: channel })
        .then((id) => {
          this._subscription = id;
          if (this.readyState === 3) { invoke('events_unsubscribe', { id }).catch(() => {}); return; }
          this.readyState = 1;
          this._emit('open', new Event('open'));
        })
        .catch(() => {
          this.readyState = 3;
          this._emit('error', new Event('error'));
          this._emit('close', new CloseEvent('close', { code: 1006 }));
        });
    }

    _emit(type, event) {
      this.dispatchEvent(event);
      const handler = this['on' + type];
      if (typeof handler === 'function') handler.call(this, event);
    }

    _deliver(message) {
      if (this.readyState !== 1) return;
      let data;
      if (message instanceof ArrayBuffer || Array.isArray(message)) {
        const buffer = message instanceof ArrayBuffer ? message : new Uint8Array(message).buffer;
        const kind = new DataView(buffer).getUint8(0);
        if (kind === 2) {
          const frame = decodeRdpFrame(buffer);
          const last = this._lastRdpSequence.get(frame.sessionId);
          const gap = last !== undefined && frame.sequence > last + 1 ? frame.sequence - last - 1 : 0;
          this._lastRdpSequence.set(frame.sessionId, frame.sequence);
          data = { type: 'rdp.frame', gap, ...frame };
        } else if (kind === 1) {
          const frame = decodeDataFrame(buffer);
          const last = this._lastSequence.get(frame.sessionId);
          const gap = last !== undefined && frame.sequence > last + 1 ? frame.sequence - last - 1 : 0;
          this._lastSequence.set(frame.sessionId, frame.sequence);
          data = { type: 'serial.data', sessionId: frame.sessionId, sequence: frame.sequence, gap, bytes: frame.bytes };
        } else {
          return;
        }
      } else {
        data = message;
      }
      this._emit('message', new MessageEvent('message', { data }));
    }

    send(data) {
      if (this.readyState !== 1 || typeof data !== 'string') return;
      let payload;
      try { payload = JSON.parse(data); } catch { return; }
      if (!payload || payload.type !== 'session.input' || !payload.sessionId) return;
      // Keep terminal bytes in order even though Tauri commands are async.
      this._inputChain = this._inputChain
        .then(() => invoke('session_input', {
          sessionId: payload.sessionId,
          encoding: payload.encoding || 'utf8',
          data: payload.data || '',
        }))
        .catch((error) => {
          this._emit('message', new MessageEvent('message', {
            data: { type: 'session.input_error', sessionId: payload.sessionId, message: String(error) },
          }));
        });
    }

    close() {
      if (this.readyState === 3) return;
      this.readyState = 3;
      if (this._subscription !== null) invoke('events_unsubscribe', { id: this._subscription }).catch(() => {});
      this._emit('close', new CloseEvent('close', { code: 1000 }));
    }
  }
  ProbexEventSocket.CONNECTING = 0; ProbexEventSocket.OPEN = 1; ProbexEventSocket.CLOSING = 2; ProbexEventSocket.CLOSED = 3;

  window.WebSocket = function probexWebSocket(url, protocols) {
    if (typeof url === 'string' && url.startsWith(config.wsUrlPrefix)) return new ProbexEventSocket(url);
    return new NativeWebSocket(url, protocols);
  };
  Object.assign(window.WebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 });

  // ── Dropped files ─────────────────────────────────────────────────────
  async function stageDroppedFiles(files) {
    const staged = [];
    for (const file of files) {
      const buffer = await file.arrayBuffer();
      const path = await invoke('desktop_stage_file', buffer, {
        headers: { 'x-probex-file-name': encodeURIComponent(file.name || 'dropped-file') },
      });
      staged.push(path);
    }
    return staged;
  }

  // A dropped folder only exists as a FileSystemEntry tree, so it is rebuilt
  // in one staging root file by file; returns the staged top-level paths.
  async function stageDroppedEntries(entries) {
    const root = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
    const stage = (relative, buffer, kind) => invoke('desktop_stage_file', buffer, {
      headers: {
        'x-probex-stage-root': root,
        'x-probex-relative-path': encodeURIComponent(relative),
        'x-probex-stage-kind': kind,
      },
    });
    const readAll = (dirEntry) => new Promise((resolve, reject) => {
      const reader = dirEntry.createReader();
      const out = [];
      const next = () => reader.readEntries((batch) => {
        if (!batch.length) { resolve(out); return; }
        out.push(...batch);
        next();
      }, reject);
      next();
    });
    const walk = async (entry, relative) => {
      if (entry.isDirectory) {
        const dirPath = await stage(relative, new ArrayBuffer(0), 'dir');
        for (const child of await readAll(entry)) await walk(child, `${relative}/${child.name}`);
        return dirPath;
      }
      const file = await new Promise((resolve, reject) => entry.file(resolve, reject));
      return stage(relative, await file.arrayBuffer(), 'file');
    };
    const staged = [];
    for (const entry of entries) {
      if (entry) staged.push(await walk(entry, entry.name || 'dropped-item'));
    }
    return staged;
  }

  // ── Title bar dragging (frameless Linux/Windows window) ───────────────
  if (config.hasCustomTitleBar) {
    const interactive = '.app-menu-trigger, .app-menu-popup, .titlebar-command, .window-dots, button, input, select, textarea, a, [role="menuitem"]';
    document.addEventListener('mousedown', (event) => {
      if (event.button !== 0) return;
      const bar = event.target.closest && event.target.closest('.system-menu');
      if (!bar || event.target.closest(interactive)) return;
      if (event.detail === 2) {
        invoke('desktop_window', { op: 'toggleMaximize' }).catch(() => {});
      } else {
        invoke('desktop_window', { op: 'startDragging' }).catch(() => {});
      }
    });
  }

  window.probexDesktop = Object.freeze({
    appName: 'ProbeTerm',
    appVersion: config.appVersion,
    initialAppearance: config.initialAppearance,
    initialTheme: config.initialTheme,
    initialLanguage: config.initialLanguage,
    platform: config.platform,
    versions: Object.freeze({ core: config.coreVersion, webview: config.webviewVersion, tauri: config.tauriVersion }),
    hasCustomTitleBar: config.hasCustomTitleBar,
    apiBaseUrl: config.apiBaseUrl,
    apiToken: config.apiToken,
    wsUrl: config.wsUrl,
    runtime: 'tauri',
    showOpenDialog: (options) => invoke('desktop_show_open_dialog', { options: options || {} }),
    showSaveDialog: (options) => invoke('desktop_show_save_dialog', { options: options || {} }),
    // The webview does not expose OS paths of dropped files; the renderer
    // falls back to stageDroppedFiles, which hands the bytes to the core.
    getPathForFile: () => '',
    stageDroppedFiles,
    stageDroppedEntries,
    readClipboardFiles: () => invoke('desktop_read_clipboard_files'),
    readClipboardText: () => invoke('desktop_read_clipboard_text'),
    startDrag: (options) => invoke('desktop_start_drag', { files: (options && options.files) || [] }),
    statPaths: (paths) => invoke('desktop_stat_paths', { paths: paths || [] }),
    openDeviceProperties: (deviceId) => invoke('desktop_open_device_properties', { deviceId: String(deviceId || '') }),
    checkForUpdates: () => invoke('desktop_check_for_updates'),
    checkForAppUpdate: () => invoke('desktop_check_for_app_update'),
    installAppUpdate: (onProgress) => {
      const channel = newChannel((message) => {
        if (typeof onProgress === 'function') onProgress(message);
      });
      return invoke('desktop_install_app_update', { onEvent: channel });
    },
    openRelease: (url) => invoke('desktop_open_release', { url: String(url || '') }),
    openExternal: (url) => invoke('desktop_open_external', { url: String(url || '') }),
    minimizeWindow: () => invoke('desktop_window', { op: 'minimize' }),
    toggleMaximizeWindow: () => invoke('desktop_window', { op: 'toggleMaximize' }),
    closeWindow: () => invoke('desktop_window', { op: 'close' }),
    isWindowMaximized: () => invoke('desktop_window', { op: 'isMaximized' }),
    toggleFullScreen: () => invoke('desktop_window', { op: 'toggleFullScreen' }),
    toggleDevTools: () => invoke('desktop_window', { op: 'toggleDevTools' }),
    quitApp: () => invoke('desktop_quit'),
    onWindowStateChange: (callback) => {
      let unlisten = null;
      let cancelled = false;
      const ready = () => tauri() && tauri().event;
      const attach = () => {
        tauri().event.listen('window:state', (event) => callback(event.payload)).then((fn) => {
          if (cancelled) fn(); else unlisten = fn;
        });
      };
      if (ready()) attach(); else window.addEventListener('DOMContentLoaded', attach, { once: true });
      return () => { cancelled = true; if (unlisten) unlisten(); };
    },
  });
})();
