window.probexTheme = (() => {
  const APPEARANCES = ['dark', 'light'];
  const palettes = {
    dark: {
      default: '0, 214, 178',
      red: '248, 113, 113',
      orange: '251, 146, 60',
      yellow: '250, 204, 21',
      green: '74, 222, 128',
      blue: '56, 189, 248',
      indigo: '129, 140, 248',
      violet: '192, 132, 252',
    },
    light: {
      default: '0, 133, 113',
      red: '190, 48, 63',
      orange: '184, 83, 16',
      yellow: '146, 64, 14',
      green: '21, 128, 61',
      blue: '3, 105, 161',
      indigo: '67, 56, 202',
      violet: '109, 40, 217',
    },
  };
  const blue = { dark: '0, 167, 230', light: '3, 105, 161' };
  const violet = { dark: '139, 108, 255', light: '109, 40, 217' };
  let appearance = 'dark';
  let currentTheme = 'default';

  function normalize(value) {
    if (typeof value === 'string' && Object.hasOwn(palettes[appearance], value)) return value;
    if (value != null) console.warn('[app] Unknown theme; using default:', value);
    return 'default';
  }

  function normalizeAppearance(value) {
    if (APPEARANCES.includes(value)) return value;
    if (value != null) console.warn('[app] Unknown appearance; using dark:', value);
    return 'dark';
  }

  function apply(value) {
    currentTheme = normalize(value);
    const root = document.documentElement;
    root.dataset.appearance = appearance;
    root.dataset.theme = currentTheme;
    root.style.setProperty('--accent-rgb', palettes[appearance][currentTheme]);
    root.style.setProperty(
      '--accent-blue-rgb',
      currentTheme === 'default' ? blue[appearance] : palettes[appearance][currentTheme]
    );
    root.style.setProperty(
      '--accent-violet-rgb',
      currentTheme === 'default' ? violet[appearance] : palettes[appearance][currentTheme]
    );
    return currentTheme;
  }

  function applyAppearance(value) {
    appearance = normalizeAppearance(value);
    apply(currentTheme);
    return appearance;
  }

  function colorFor(value) {
    return palettes[appearance][normalize(value)];
  }

  applyAppearance(window.probexDesktop?.initialAppearance);
  apply(window.probexDesktop?.initialTheme);
  return {
    appearances: APPEARANCES,
    normalize,
    normalizeAppearance,
    apply,
    applyAppearance,
    colorFor,
    get colors() { return palettes[appearance]; },
    get appearance() { return appearance; },
  };
})();
