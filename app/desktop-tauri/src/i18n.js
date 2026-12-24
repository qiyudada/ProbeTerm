// UI language switching. English is the source language written by index.html
// and renderer.js; other languages are applied on top of the DOM from a
// dictionary keyed by the English text. The original English is remembered per
// node so switching back restores it, and a MutationObserver translates
// anything the renderer writes later.
window.probexI18n = (() => {
  const LANGUAGES = ['en', 'zh'];
  const HTML_LANG = { en: 'en', zh: 'zh-CN' };
  const ATTRS = ['title', 'placeholder', 'aria-label'];
  // Device output, code and user-edited content are never translated.
  const SKIP_SELECTOR = 'script, style, code, pre, textarea, kbd, .xterm, [contenteditable="true"], [data-i18n-skip]';

  const dictionaries = {
    zh: { exact: window.probexI18nZh || {}, patterns: window.probexI18nZhPatterns || [] },
  };

  let language = 'en';
  let observer = null;
  // Text node -> { en, out }; element -> { [attr]: { en, out } }.
  const textRecords = new WeakMap();
  const attrRecords = new WeakMap();

  function normalize(value) {
    return LANGUAGES.includes(value) ? value : 'en';
  }

  function lookup(text, lang = language) {
    const dict = dictionaries[lang];
    if (!dict || typeof text !== 'string' || !/[A-Za-z]/.test(text)) return null;
    const key = text.replace(/\s+/g, ' ').trim();
    if (!key) return null;
    let hit = Object.hasOwn(dict.exact, key) ? dict.exact[key] : null;
    if (hit == null) {
      for (const [re, replacement] of dict.patterns) {
        if (re.test(key)) { hit = key.replace(re, replacement); break; }
      }
    }
    if (hit == null) return null;
    const lead = text.match(/^\s*/)[0];
    const trail = text.slice(lead.length).match(/\s*$/)[0];
    return lead + hit + trail;
  }

  function t(text) {
    if (language === 'en') return text;
    return lookup(text) ?? text;
  }

  function skipped(node) {
    const el = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
    return !el || Boolean(el.closest(SKIP_SELECTOR));
  }

  function translateText(node) {
    const cur = node.nodeValue;
    const rec = textRecords.get(node);
    // Anything other than our own last write is fresh English from the app.
    const en = rec && cur === rec.out ? rec.en : cur;
    if (!rec && language === 'en') return;
    const out = t(en);
    textRecords.set(node, { en, out });
    if (cur !== out) node.nodeValue = out;
  }

  /**
   * Write an English source string into an element while keeping the source
   * paired with its translated output. This avoids treating a language's own
   * translated text as the source when a renderer later switches back.
   */
  function setText(element, text) {
    if (!element) return;
    const source = String(text ?? '');
    element.textContent = source;
    const node = element.firstChild;
    if (!node || node.nodeType !== 3) {
      const translated = t(source);
      if (element.textContent !== translated) element.textContent = translated;
      return;
    }
    textRecords.set(node, { en: source, out: source });
    translateText(node);
  }

  function translateAttr(el, attr) {
    const cur = el.getAttribute(attr);
    if (cur == null) return;
    let recs = attrRecords.get(el);
    const rec = recs?.[attr];
    const en = rec && cur === rec.out ? rec.en : cur;
    if (!rec && language === 'en') return;
    const out = t(en);
    if (!recs) { recs = {}; attrRecords.set(el, recs); }
    recs[attr] = { en, out };
    if (cur !== out) el.setAttribute(attr, out);
  }

  function translateTree(root) {
    if (!root) return;
    if (root.nodeType === Node.TEXT_NODE) {
      if (!skipped(root)) translateText(root);
      return;
    }
    if (root.nodeType !== Node.ELEMENT_NODE && root.nodeType !== Node.DOCUMENT_NODE) return;
    if (root.nodeType === Node.ELEMENT_NODE && skipped(root)) return;
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
      acceptNode(node) {
        if (node.nodeType === Node.ELEMENT_NODE && node.matches(SKIP_SELECTOR)) return NodeFilter.FILTER_REJECT;
        return NodeFilter.FILTER_ACCEPT;
      },
    });
    if (root.nodeType === Node.ELEMENT_NODE) ATTRS.forEach((attr) => translateAttr(root, attr));
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.nodeType === Node.TEXT_NODE) translateText(node);
      else ATTRS.forEach((attr) => translateAttr(node, attr));
    }
  }

  function onMutations(mutations) {
    for (const m of mutations) {
      if (m.type === 'childList') m.addedNodes.forEach(translateTree);
      else if (m.type === 'characterData') { if (!skipped(m.target)) translateText(m.target); }
      else if (m.type === 'attributes' && !skipped(m.target)) translateAttr(m.target, m.attributeName);
    }
  }

  function observe() {
    if (observer || typeof MutationObserver !== 'function' || !document.body) return;
    observer = new MutationObserver(onMutations);
    observer.observe(document.body, {
      subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ATTRS,
    });
  }

  function apply(value) {
    language = normalize(value);
    const root = document.documentElement;
    if (root) {
      root.lang = HTML_LANG[language];
      root.dataset.language = language;
    }
    if (document.body) {
      translateTree(document.body);
      // English needs no live translation; keep the observer off its hot path.
      if (language === 'en') { observer?.disconnect(); observer = null; } else observe();
    }
    return language;
  }

  return {
    languages: LANGUAGES,
    normalize,
    apply,
    t,
    lookup,
    setText,
    get language() { return language; },
  };
})();

// Native dialogs bypass the DOM, so their messages are translated on the way in.
for (const name of ['confirm', 'alert']) {
  const original = window[name];
  if (typeof original === 'function') {
    window[name] = (message, ...rest) => original.call(window, window.probexI18n.t(message), ...rest);
  }
}

window.probexI18n.apply(window.probexDesktop?.initialLanguage);
