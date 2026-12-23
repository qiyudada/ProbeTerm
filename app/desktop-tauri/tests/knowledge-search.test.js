const assert = require('assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

function fakeNode(tag) {
  return {
    tagName: String(tag).toUpperCase(),
    className: '',
    children: [],
    _textContent: '',
    get textContent() { return this._textContent; },
    set textContent(value) {
      this._textContent = String(value ?? '');
      this.children = [];
    },
    appendChild(child) { this.children.push(child); return child; },
    append(...nodes) { this.children.push(...nodes); },
  };
}

test('knowledge highlight terms honor ASCII word boundaries', async () => {
  const probe = bootRenderer();
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    const ranges = probe.call('knowledgeHighlightRanges', 'AT+CSQ reports data and status', ['at', 'at+csq']);
    assert.deepEqual(
      Array.from(ranges, (range) => ({ start: range.start, end: range.end, term: range.term })),
      [{ start: 0, end: 6, term: 'at+csq' }],
    );
  } finally {
    probe.cleanup();
  }
});

test('knowledge search renders matching commands and fragments as marks', async () => {
  const host = fakeNode('div');
  const status = {
    textContent: '',
    classList: { toggle() {} },
  };
  const input = { value: 'AT+CSQ', addEventListener() {} };
  const probe = bootRenderer({
    elements: {
      'knowledge-results': () => host,
      'knowledge-status': () => status,
      'knowledge-search-input': () => input,
    },
  });
  try {
    await new Promise((resolve) => setTimeout(resolve, 40));
    probe.sandbox.document.createElement = fakeNode;
    let searched = null;
    probe.sandbox.requestJson = async (url, options) => {
      if (url !== '/api/ai/local/knowledge/search') return { ok: true };
      searched = options.body;
      return {
        query: options.body.query,
        hits: [{
          source: 'modem.md',
          title: 'Modem notes',
          line: 42,
          score: 22,
          text: 'AT+CSQ reports data and signal quality.',
          matched_terms: ['at+csq'],
        }],
      };
    };

    await probe.call('searchKnowledgeDocuments');

    assert.equal(searched.query, 'AT+CSQ');
    assert.equal(probe.read('state.knowledge.query'), 'AT+CSQ');
    const excerpt = host.children[0].children[2];
    const marks = excerpt.children.filter((child) => child.tagName === 'MARK');
    assert.equal(marks.length, 1);
    assert.equal(marks[0].textContent, 'AT+CSQ');
    assert.equal(excerpt.children.map((child) => child.textContent).join(''),
      'AT+CSQ reports data and signal quality.');
  } finally {
    probe.cleanup();
  }
});
