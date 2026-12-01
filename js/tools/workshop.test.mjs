import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  DESCRIPTION_MAX_BYTES,
  DESCRIPTION_TEMPLATE,
  PLACEHOLDERS,
  PREVIEW_MAX_BYTES,
  PREVIEW_PNG,
  PREVIEW_SIDE,
  descriptionProblems,
  fillDescription,
  pngSize,
  previewProblems,
} from './lib/workshop.mjs';
import { SAMPLE_VALUES } from './workshop.mjs';

const template = () => readFileSync(DESCRIPTION_TEMPLATE, 'utf8');

// V497: a preview must be under 1 MB; this repository renders a square of PREVIEW_SIDE.
test('the committed preview is a square PNG under the Workshop limit', () => {
  const bytes = readFileSync(PREVIEW_PNG);
  assert.deepEqual(previewProblems(bytes), []);
  assert.ok(bytes.length < PREVIEW_MAX_BYTES);
  assert.deepEqual(pngSize(bytes), { width: PREVIEW_SIDE, height: PREVIEW_SIDE });
});

test('a preview that is no PNG, too large or not square is refused', () => {
  const png = readFileSync(PREVIEW_PNG);
  assert.match(previewProblems(Buffer.from('GIF89a not a png at all')).join(), /not a PNG/);
  assert.match(previewProblems(Buffer.concat([png, Buffer.alloc(PREVIEW_MAX_BYTES)])).join(), /not under/);
  const wide = Buffer.from(png);
  wide.writeUInt32BE(PREVIEW_SIDE * 2, 16);
  assert.match(previewProblems(wide).join(), /not the/);
});

// V499: 8000 bytes of UTF-8; V501: no quote, backslash or line break in the item file's value.
test('the committed description fits with long sample values and names only known placeholders', () => {
  const text = fillDescription(template(), SAMPLE_VALUES);
  assert.deepEqual(descriptionProblems(text), []);
  assert.ok(Buffer.byteLength(text, 'utf8') <= DESCRIPTION_MAX_BYTES);
  const named = [...template().matchAll(/\{\{([A-Z_]+)\}\}/g)].map((m) => m[1]);
  assert.ok(named.length > 0);
  for (const name of named) assert.ok(PLACEHOLDERS.includes(name), name);
  for (const value of Object.values(SAMPLE_VALUES)) assert.ok(text.includes(value), value);
});

test('the description is one line, its lines trimmed and joined with spaces', () => {
  const values = { VERSION: '1.2.3', BUILD: 'b', TAG: 'v1.2.3', REPO: 'https://example.invalid/r' };
  const text = fillDescription('[h1]t[/h1]\n  version {{VERSION}}  \n\n[url={{REPO}}]{{TAG}}[/url] {{BUILD}}\r\n', values);
  assert.equal(text, '[h1]t[/h1] version 1.2.3 [url=https://example.invalid/r]v1.2.3[/url] b');
  assert.throws(() => fillDescription('{{VERSION}}', { ...values, VERSION: '' }), /no value for \{\{VERSION\}\}/);
});

test('a description the item file could not carry is refused', () => {
  const ok = '[h1]t[/h1] [list][*]a[/list]';
  assert.deepEqual(descriptionProblems(ok), []);
  assert.match(descriptionProblems(`${ok} say "hi"`).join(), /double quote/);
  assert.match(descriptionProblems(`${ok} C:\\path`).join(), /backslash/);
  assert.match(descriptionProblems(`${ok}\nmore`).join(), /line break/);
  assert.match(descriptionProblems(`${ok} {{BUILD}}`).join(), /placeholders left/);
  assert.match(descriptionProblems('[h2]open').join(), /\[h2\] opened 1 times and closed 0/);
  assert.match(descriptionProblems('[url=https://x]x').join(), /\[url\]/);
  assert.match(descriptionProblems('x'.repeat(DESCRIPTION_MAX_BYTES + 1)).join(), new RegExp(`over the ${DESCRIPTION_MAX_BYTES}`));
  // Bytes, not characters: fewer three-byte characters than the limit, but more bytes.
  const arrows = Math.floor(DESCRIPTION_MAX_BYTES / 3) + 1;
  assert.ok(arrows < DESCRIPTION_MAX_BYTES);
  assert.match(descriptionProblems('→'.repeat(arrows)).join(), new RegExp(`^${arrows * 3} bytes`));
});
