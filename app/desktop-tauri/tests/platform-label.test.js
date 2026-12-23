// The bridge uses Node's platform names (win32/darwin/linux); the status bar
// and About dialog show the OS names instead. A hardcoded label is especially
// misleading in a packaged desktop app, so pin every supported host.

const assert = require('node:assert/strict');
const test = require('node:test');

const { bootRenderer } = require('./helpers/boot-renderer.js');

test('footer and About show the host OS instead of the bridge platform key', async (t) => {
  for (const [platform, expected] of [
    ['win32', 'Windows'],
    ['darwin', 'macOS'],
    ['linux', 'Linux'],
  ]) {
    const footer = { textContent: 'Desktop', title: '' };
    const about = { textContent: '' };
    const probe = bootRenderer({
      platform,
      elements: {
        'footer-platform': () => footer,
        'about-platform': () => about,
      },
    });
    t.after(() => probe.cleanup());

    await new Promise((resolve) => setTimeout(resolve, 60));
    assert.deepEqual(probe.failures, [], `${platform}: ${probe.failures.join('\n')}`);
    assert.equal(footer.textContent, expected, platform);
    assert.equal(footer.title, `Desktop platform: ${expected}`, platform);
    probe.call('syncAboutModal');
    assert.equal(about.textContent, expected, platform);
  }
});
