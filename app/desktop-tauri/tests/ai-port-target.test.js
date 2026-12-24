const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function fakeNode(tag) {
  const classes = new Set();
  let text = '';
  const node = {
    tagName: String(tag).toUpperCase(),
    innerHTML: '',
    checked: false,
    disabled: false,
    children: [],
    listeners: {},
    style: {},
    attributes: {},
    append(...nodes) { nodes.filter(Boolean).forEach((child) => node.children.push(child)); },
    appendChild(child) { node.children.push(child); return child; },
    remove() { node.removed = true; },
    addEventListener(type, handler) {
      if (!node.listeners[type]) node.listeners[type] = [];
      node.listeners[type].push(handler);
    },
    setAttribute(name, value) { node.attributes[name] = value; },
    getAttribute(name) { return name in node.attributes ? node.attributes[name] : null; },
    focus() { node.focused = true; },
    blur() { node.focused = false; },
    select() {},
    setSelectionRange() {},
    querySelector() { return null; },
    querySelectorAll() { return []; },
  };
  Object.defineProperty(node, 'textContent', {
    get: () => text,
    set: (value) => {
      text = String(value ?? '');
      if (!text) node.children = [];
    },
  });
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

class FakeOption {
  constructor(text = '', value = '') {
    this.textContent = String(text);
    this.text = String(text);
    this.value = String(value);
  }
}

function aiElements() {
  return {
    nodes: {
      target: fakeNode('select'),
      input: fakeNode('textarea'),
      tool: fakeNode('select'),
      includeLog: fakeNode('input'),
      includeKnowledge: fakeNode('input'),
      messages: fakeNode('div'),
      status: fakeNode('span'),
      send: fakeNode('button'),
      stop: fakeNode('button'),
      clear: fakeNode('button'),
      historyToggle: fakeNode('button'),
      history: fakeNode('div'),
      historyList: fakeNode('div'),
      settings: fakeNode('button'),
      form: fakeNode('form'),
    },
  };
}

function aiElementMap(nodes) {
  return {
    'ai-chat-form': () => nodes.form,
    'ai-chat-target': () => nodes.target,
    'ai-chat-input': () => nodes.input,
    'ai-chat-tool': () => nodes.tool,
    'ai-chat-include-log': () => nodes.includeLog,
    'ai-chat-include-knowledge': () => nodes.includeKnowledge,
    'ai-chat-messages': () => nodes.messages,
    'ai-chat-status': () => nodes.status,
    'ai-chat-send': () => nodes.send,
    'ai-chat-stop': () => nodes.stop,
    'ai-chat-clear': () => nodes.clear,
    'ai-chat-history-toggle': () => nodes.historyToggle,
    'ai-chat-history': () => nodes.history,
    'ai-chat-history-list': () => nodes.historyList,
    'ai-chat-settings': () => nodes.settings,
  };
}

function sseResponse(payload) {
  const encoder = new TextEncoder();
  const frame = `event: result\ndata: ${JSON.stringify(payload)}\n\n`;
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
            return { value: encoder.encode(frame), done: false };
          },
        };
      },
    },
  };
}

test('Ask AI can target an open serial port that is not the active terminal', async () => {
  const { nodes } = aiElements();
  const asks = [];
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: aiElementMap(nodes),
    fetch: async (url, options = {}) => {
      if (String(url).endsWith('/api/ai/ask')) {
        asks.push(JSON.parse(options.body));
        return sseResponse({
          answer: 'Check the current signal quality.',
          commands: [{ cmd: 'AT+CSQ', desc: 'query signal quality', risk: 'safe' }],
          sources: [],
          notes: '',
        });
      }
      return { ok: true, status: 200, json: async () => ({ sessions: [], attachments: [], boards: [], models: [], tools: [] }) };
    },
  });
  try {
    await delay(60);
    probe.sandbox.Option = FakeOption;
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_5', type: 'serial', port: 'COM5', baudrate: 115200, state: 'connected' },
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', baudrate: 921600, state: 'connected' },
        { sessionId: 'loc_1', type: 'local', shell: '/bin/bash', state: 'connected' },
        { sessionId: 'ser_7', type: 'serial', port: 'COM7', state: 'failed' },
      ];
      state.sessionId = 'ser_5';
      state.aiChat.tool = 'local';
      state.aiChat.targetSessionId = 'ser_6';
      renderAiTargetOptions();
    `);
    assert.deepEqual(
      nodes.target.children.map((option) => option.value),
      ['', 'ser_5', 'ser_6'],
      'only connected port sessions are selectable, plus following the active terminal',
    );
    assert.match(nodes.target.children[0].textContent, /COM5/);
    assert.match(nodes.target.children[2].textContent, /COM6 @ 921600/);

    nodes.input.value = 'Check the module signal.';
    await probe.call('sendAiChatQuestion');

    assert.equal(asks.length, 1);
    assert.equal(asks[0].sessionId, 'ser_6', 'the selected port, not the active COM5 session, is sent');
    assert.equal(asks[0].includeKnowledge, true);
    assert.equal(asks[0].includeLog, true);
    const answer = probe.read('state.aiChat.messages[state.aiChat.messages.length - 1]');
    assert.equal(answer.sessionId, 'ser_6');
    assert.equal(answer.targetLabel, 'COM6 @ 921600');
    const rendered = nodes.messages.children[nodes.messages.children.length - 1];
    assert.match(rendered.children[0].textContent, /COM6 @ 921600/);
    const commandRow = rendered.children[2].children[0];
    const sendButton = commandRow.children[2];
    assert.equal(sendButton.textContent, 'Send to COM6 @ 921600');
    assert.equal(sendButton.disabled, false);
  } finally {
    probe.cleanup();
  }
});

test('a suggested command is sent to the answered port only after confirmation', async () => {
  const probe = bootRenderer();
  try {
    await delay(60);
    const requests = [];
    const confirms = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url: String(url), body: options.body });
      return { ok: true };
    };
    probe.sandbox.confirm = (message) => {
      confirms.push(message);
      return true;
    };
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_5', type: 'serial', port: 'COM5', baudrate: 115200, state: 'connected', lineEnding: 'crlf' },
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', baudrate: 921600, state: 'connected', lineEnding: 'lf' },
      ];
      state.sessionId = 'ser_5';
    `);

    const command = { cmd: 'AT+CSQ', desc: 'query signal quality', risk: 'safe' };
    const message = { sessionId: 'ser_6', targetLabel: 'COM6 @ 921600' };
    await probe.call('sendAiSuggestedCommand', message, command);

    assert.equal(confirms.length, 1);
    assert.match(confirms[0], /COM6 @ 921600/);
    assert.equal(requests.length, 1);
    assert.match(requests[0].url, /\/api\/serial\/ser_6\/send-text$/);
    assert.equal(requests[0].body.text, 'AT+CSQ');
    assert.equal(requests[0].body.lineEnding, 'lf');
    assert.ok(command.sentAt, 'the command is marked as sent so the UI cannot resend it accidentally');
  } finally {
    probe.cleanup();
  }
});

test('a partially sent multi-line command resumes without duplicating completed lines', async () => {
  const probe = bootRenderer();
  try {
    await delay(60);
    const requests = [];
    const confirms = [];
    let failSecond = true;
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url: String(url), body: options.body });
      if (failSecond && requests.length === 2) throw new Error('link dropped');
      return { ok: true };
    };
    probe.sandbox.confirm = (message) => {
      confirms.push(message);
      return true;
    };
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', state: 'connected', lineEnding: 'lf' },
      ];
    `);

    const command = { cmd: 'first\n  second\n\nthird', risk: 'safe' };
    const message = { sessionId: 'ser_6', targetLabel: 'COM6 @ 921600' };
    await probe.call('sendAiSuggestedCommand', message, command);

    assert.deepEqual(requests.map((request) => request.body.text), ['first', '  second']);
    assert.equal(command.sentLines, 1);
    assert.equal(command.sentAt, undefined);
    assert.match(command.sendError, /link dropped/);
    assert.match(confirms[0], /first\n  second\n\nthird/, 'the first confirmation preserves spacing and blank lines');

    failSecond = false;
    await probe.call('sendAiSuggestedCommand', message, command);
    assert.deepEqual(
      requests.slice(2).map((request) => request.body.text),
      ['  second', '', 'third'],
      'resume must not send the completed first line again',
    );
    assert.match(confirms[1], /remaining 3 of 4 lines/);
    assert.equal(command.sentLines, 4);
    assert.ok(command.sentAt);
  } finally {
    probe.cleanup();
  }
});

test('cancelling confirmation sends nothing and dangerous commands need a second confirmation', async () => {
  const probe = bootRenderer();
  try {
    await delay(60);
    const requests = [];
    let answers = [];
    const confirms = [];
    probe.sandbox.requestJson = async (url, options = {}) => {
      requests.push({ url: String(url), body: options.body });
      return { ok: true };
    };
    probe.sandbox.confirm = (message) => {
      confirms.push(message);
      return answers.shift() === true;
    };
    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', state: 'connected', lineEnding: 'crlf' },
      ];
    `);

    answers = [false];
    await probe.call('sendAiSuggestedCommand', { sessionId: 'ser_6' }, { cmd: 'AT+CSQ', risk: 'safe' });
    assert.equal(requests.length, 0);
    assert.equal(confirms.length, 1);

    answers = [true, false];
    await probe.call('sendAiSuggestedCommand', { sessionId: 'ser_6' }, { cmd: 'AT+CFUN=0', risk: 'dangerous' });
    assert.equal(requests.length, 0, 'declining the second prompt blocks the dangerous command');
    assert.equal(confirms.length, 3);
    assert.match(confirms[2], /dangerous/i);
  } finally {
    probe.cleanup();
  }
});

test('opening a saved chat restores its target port and sent command state', async () => {
  const { nodes } = aiElements();
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: aiElementMap(nodes),
  });
  try {
    await delay(60);
    probe.sandbox.Option = FakeOption;
    probe.sandbox.requestJson = async (url) => {
      if (String(url).endsWith('/api/ai/chats/chat_port')) {
        return {
          chat: {
            id: 'chat_port',
            targetSessionId: 'ser_6',
            messages: [
              { role: 'user', text: 'Check the signal.' },
              {
                role: 'assistant',
                tool: 'local',
                sessionId: 'ser_6',
                targetLabel: 'COM6 @ 921600',
                text: 'Run AT+CSQ.',
                commands: [
                  { cmd: 'AT+CSQ', desc: 'query signal', risk: 'safe', sentAt: '' },
                  {
                    cmd: 'AT+CFUN=0',
                    desc: 'power down radio',
                    risk: 'dangerous',
                    sentAt: '2026-12-23T10:00:00.000Z',
                  },
                ],
                sources: [],
                notes: '',
              },
            ],
          },
        };
      }
      return { ok: true };
    };
    probe.read(`
      state.sessionsLoaded = true;
      state.sessionsCache = [
        { sessionId: 'ser_5', type: 'serial', port: 'COM5', baudrate: 115200, state: 'connected' },
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', baudrate: 921600, state: 'connected' },
      ];
      state.sessionId = 'ser_5';
    `);

    await probe.call('openAiChat', 'chat_port');

    assert.equal(probe.read('state.aiChat.targetSessionId'), 'ser_6');
    assert.equal(nodes.target.value, 'ser_6');
    assert.match(nodes.target.title, /COM6 @ 921600/);
    const answer = probe.read('state.aiChat.messages[1]');
    assert.equal(answer.sessionId, 'ser_6');
    assert.equal(answer.commands[1].sentAt, '2026-12-23T10:00:00.000Z');

    const rendered = nodes.messages.children[nodes.messages.children.length - 1];
    const firstButton = rendered.children[2].children[0].children[2];
    const secondButton = rendered.children[2].children[1].children[2];
    assert.equal(firstButton.textContent, 'Send to COM6 @ 921600');
    assert.equal(firstButton.disabled, false);
    assert.equal(secondButton.textContent, 'Sent to COM6 @ 921600');
    assert.equal(secondButton.disabled, true);
  } finally {
    probe.cleanup();
  }
});

test('refreshing sessions enables restored command actions without reopening the chat', async () => {
  const { nodes } = aiElements();
  const probe = bootRenderer({
    createElement: (tag) => fakeNode(tag),
    elements: aiElementMap(nodes),
  });
  try {
    await delay(60);
    probe.sandbox.Option = FakeOption;
    probe.read(`
      state.sessionsLoaded = true;
      state.sessionsCache = [];
      state.sessionId = 'ser_6';
      state.aiChat.messages = [{
        role: 'assistant',
        tool: 'local',
        sessionId: 'ser_6',
        targetLabel: 'COM6 @ 921600',
        text: 'Run AT+CSQ.',
        commands: [{ cmd: 'AT+CSQ', desc: 'query signal', risk: 'safe' }],
        sources: [],
        notes: '',
      }];
    `);
    probe.call('renderAiChat');
    const disabledButton = () => {
      const rendered = nodes.messages.children[nodes.messages.children.length - 1];
      return rendered.children[2].children[0].children[2];
    };
    assert.equal(disabledButton().disabled, true);

    probe.read(`
      state.sessionsCache = [
        { sessionId: 'ser_6', type: 'serial', port: 'COM6', baudrate: 921600, state: 'connected' },
      ];
    `);
    await probe.call('renderSessions', probe.read('state.sessionsCache'));
    assert.equal(disabledButton().disabled, false);
    assert.equal(disabledButton().textContent, 'Send to COM6 @ 921600');
  } finally {
    probe.cleanup();
  }
});
