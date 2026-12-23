// Copies the third-party browser libraries the workbench loads into src/vendor,
// so the Tauri frontend is a self-contained static directory (no node_modules
// lookups at runtime, no bundler).
import { copyFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const files = [
  ['node_modules/@xterm/xterm/lib/xterm.js', 'src/vendor/xterm/xterm.js'],
  ['node_modules/@xterm/xterm/css/xterm.css', 'src/vendor/xterm/xterm.css'],
  ['node_modules/@xterm/addon-fit/lib/addon-fit.js', 'src/vendor/xterm/addon-fit.js'],
  ['node_modules/@xterm/addon-canvas/lib/addon-canvas.js', 'src/vendor/xterm/addon-canvas.js'],
  ['node_modules/@xterm/addon-webgl/lib/addon-webgl.js', 'src/vendor/xterm/addon-webgl.js'],
  ['node_modules/@xterm/xterm/LICENSE', 'src/vendor/xterm/LICENSE'],
];
for (const [from, to] of files) {
  mkdirSync(dirname(join(root, to)), { recursive: true });
  copyFileSync(join(root, from), join(root, to));
  console.log(`vendored ${to}`);
}
