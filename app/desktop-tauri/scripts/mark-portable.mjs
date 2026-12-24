// `npm run build:portable` produces the standalone executable with
// `tauri build --no-bundle`. Drop the portable marker beside it so that a
// locally built portable binary actually keeps its data in `<exe dir>/data`
// instead of falling back to the system profile.
import fs from 'node:fs';
import path from 'node:path';

const root = path.resolve(process.cwd(), '..', '..');
const targetRoot = process.env.CARGO_TARGET_DIR
  ? path.resolve(process.env.CARGO_TARGET_DIR)
  : path.join(root, 'target');
const releaseDir = path.join(targetRoot, 'release');
fs.mkdirSync(releaseDir, { recursive: true });
const marker = path.join(releaseDir, 'ProbeTerm.portable');
fs.writeFileSync(marker, 'ProbeTerm portable build\n', 'utf8');
console.log(`Portable marker: ${marker}`);
