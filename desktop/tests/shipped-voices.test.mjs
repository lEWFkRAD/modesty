import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const SHIPPED = ['desktop/renderer', 'crates/modesty-gateways/src', 'crates/modesty-gateways/assets'];
const SHIPPED_FILES = ['scripts/ghosthand_voice.py'];

function* sources(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) yield* sources(full);
    else if (/\.(js|mjs|rs|html|css|json)$/.test(entry.name)) yield full;
  }
}

test('shipped code names no voice made from a real person or character', () => {
  const people = /mckellen|liv tyler|clooney|jennifer coolidge|bob belcher|jon benjamin|ana de armas|cuban/i;
  const ids = /(['"])(gandalf|arwen|ocean|coolidge|joi)\1/;
  const files = SHIPPED.flatMap((dir) => [...sources(path.join(ROOT, dir))])
    .concat(SHIPPED_FILES.map((file) => path.join(ROOT, file)));
  for (const file of files) {
    fs.readFileSync(file, 'utf8').split('\n').forEach((line, i) => {
      assert.ok(!people.test(line) && !ids.test(line), `${path.relative(ROOT, file)}:${i + 1} names a celebrity voice`);
    });
  }
});
