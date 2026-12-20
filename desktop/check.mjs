// Cross-platform syntax check for the desktop renderer, widget, and mobile PWA JS files.
import { existsSync, readdirSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { join, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const DESKTOP = dirname(fileURLToPath(import.meta.url));
const REPO = resolve(DESKTOP, '..');
const PWA_DIR = join(REPO, 'crates', 'modesty-gateways', 'assets', 'pwa');

const files = [
  join(DESKTOP, 'widget/widget.js'),
  join(DESKTOP, 'renderer/app.js'),
  ...readdirSync(join(DESKTOP, 'renderer', 'modules'))
    .filter((f) => f.endsWith('.js'))
    .sort()
    .map((f) => join(DESKTOP, 'renderer', 'modules', f)),
  ...(existsSync(PWA_DIR)
    ? readdirSync(PWA_DIR)
        .filter((f) => f.endsWith('.js'))
        .sort()
        .map((f) => join(PWA_DIR, f))
    : []),
];

for (const f of files) {
  const r = spawnSync(process.execPath, ['--check', f], { stdio: 'inherit' });
  if (r.status !== 0) {
    console.error(`syntax check failed: ${f}`);
    process.exit(r.status ?? 1);
  }
}
console.log(`syntax ok: ${files.length} files`);
