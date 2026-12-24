const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const appRoot = path.resolve(__dirname, '..', 'src');

function loadI18n({ initialLanguage, withDom = false } = {}) {
  const asked = [];
  const window = {
    probexDesktop: { initialLanguage },
    confirm: (message) => { asked.push(message); return true; },
  };
  window.window = window;
  let document = {};
  let element = null;
  let Node = undefined;
  let NodeFilter = undefined;
  if (withDom) {
    const textNode = { nodeType: 3, nodeValue: '', parentElement: null };
    element = {
      nodeType: 1,
      get firstChild() { return textNode; },
      get textContent() { return textNode.nodeValue; },
      set textContent(value) { textNode.nodeValue = String(value ?? ''); },
      getAttribute() { return null; },
      setAttribute() {},
      matches() { return false; },
      closest() { return null; },
    };
    textNode.parentElement = element;
    document = {
      documentElement: { lang: '', dataset: {} },
      body: element,
      createTreeWalker() {
        let done = false;
        return { nextNode() { if (done) return null; done = true; return textNode; } };
      },
    };
    Node = { ELEMENT_NODE: 1, TEXT_NODE: 3, DOCUMENT_NODE: 9 };
    NodeFilter = { SHOW_ELEMENT: 1, SHOW_TEXT: 4, FILTER_ACCEPT: 1, FILTER_REJECT: 2 };
  }
  const context = vm.createContext({ window, document, Node, NodeFilter, console });
  for (const file of ['i18n-zh.js', 'i18n.js']) {
    vm.runInContext(fs.readFileSync(path.join(appRoot, file), 'utf8'), context, { filename: file });
  }
  return { i18n: window.probexI18n, window, asked, element };
}

test('unknown languages fall back to English, which passes text through', () => {
  const { i18n } = loadI18n({ initialLanguage: 'fr' });
  assert.equal(i18n.language, 'en');
  assert.equal(i18n.t('Settings'), 'Settings');
});

test('Chinese keeps surrounding whitespace and leaves unknown text alone', () => {
  const { i18n } = loadI18n();
  i18n.apply('zh');
  assert.equal(i18n.t('  Settings\n'), '  设置\n');
  assert.equal(i18n.t('Interface   language'), '界面语言');
  assert.equal(i18n.t('/dev/ttyUSB0'), '/dev/ttyUSB0');
  assert.equal(i18n.t(''), '');
});

test('messages with runtime values are translated through patterns, dialogs included', () => {
  const { i18n, window, asked } = loadI18n({ initialLanguage: 'zh' });
  assert.equal(i18n.t('Chinese glyphs use MiSans from Xiaomi HyperOS; English letters and numbers use JetBrains Mono. Font licenses:'),
    '汉字使用小米 HyperOS 的 MiSans 字体，英文字母和数字使用 JetBrains Mono。字体许可：');
  assert.equal(i18n.t('Markers 12'), '标记 12');
  assert.equal(i18n.t('Delete 3 items? Folders are removed with everything inside them.'),
    '删除 3 项？文件夹及其中的所有内容都将被删除。');
  assert.equal(i18n.t('Paste this into the agent; it connects itself'), '粘贴到智能体；它会自行连接');
  assert.equal(i18n.t('Alternative: register the MCP server yourself'), '替代方式：自行注册 MCP 服务器');
  assert.equal(i18n.t('ProbeTerm v0.6.0 is available. You are using v0.5.3.'), 'ProbeTerm v0.6.0 已发布，当前版本为 v0.5.3。');
  assert.equal(i18n.t('Could not check for updates: network offline'), '无法检查更新：network offline');
  assert.equal(i18n.t('Update now'), '立即更新');
  assert.equal(i18n.t('Downloading ProbeTerm v0.6.0… 40% (4.0 MB of 10.0 MB)'), '正在下载 ProbeTerm v0.6.0… 40%（4.0 MB / 10.0 MB）');
  window.confirm('Discard unsaved changes to /etc/hosts?');
  assert.deepEqual(asked, ['放弃对 /etc/hosts 的未保存更改？']);
});

test('dynamically written text keeps its English source when switching back', () => {
  const { i18n, element } = loadI18n({ initialLanguage: 'zh', withDom: true });
  i18n.setText(element, 'Settings');
  assert.equal(element.textContent, '设置');
  i18n.apply('en');
  assert.equal(element.textContent, 'Settings');
  i18n.setText(element, 'Storage used: 1.50 GB · automatic cleanup: 30 days / 1.00 GB');
  i18n.apply('zh');
  assert.equal(element.textContent, '已用存储：1.50 GB · 自动清理：30 天 / 1.00 GB');
  i18n.apply('en');
  assert.equal(element.textContent, 'Storage used: 1.50 GB · automatic cleanup: 30 days / 1.00 GB');
});
