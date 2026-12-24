import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const SHIPPED = ['desktop/renderer', 'crates/modesty-gateways/src', 'crates/modesty-gateways/assets'];

function* sources(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) yield* sources(full);
    else if (/\.(js|mjs|rs|html|css|json)$/.test(entry.name)) yield full;
  }
}

test('shipped code names no voice made from a real person or character', () => {
  const people = /mckellen|liv tyler|clooney|jennifer coolidge|bob belcher|jon benjamin/i;
  const ids = /(['"])(gandalf|arwen|ocean|coolidge)\1/;
  for (const dir of SHIPPED) {
    for (const file of sources(path.join(ROOT, dir))) {
      fs.readFileSync(file, 'utf8').split('\n').forEach((line, i) => {
        assert.ok(!people.test(line) && !ids.test(line), `${path.relative(ROOT, file)}:${i + 1} names a celebrity voice`);
      });
    }
  }
});
