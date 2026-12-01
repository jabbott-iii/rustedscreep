// The Steam Workshop page of a release (ADR-034 amendment 1): the preview image and the description
// that the release workflow's `workshop` job sends with every upload. Both live in .github/workshop/:
// preview.svg is the source, preview.png the image the release uploads (rendered by
// `node js/tools/workshop.mjs preview`), and description.bbcode the description's template.
import { join } from 'node:path';
import { ROOT } from './common.mjs';

export const WORKSHOP_DIR = join(ROOT, '.github', 'workshop');
export const PREVIEW_SVG = join(WORKSHOP_DIR, 'preview.svg');
export const PREVIEW_PNG = join(WORKSHOP_DIR, 'preview.png');
export const DESCRIPTION_TEMPLATE = join(WORKSHOP_DIR, 'description.bbcode');

/** The preview must be under 1 MB and at least 16 bytes (V497: SubmitItemUpdateResult_t's text). */
export const PREVIEW_MAX_BYTES = 1024 * 1024;
export const PREVIEW_MIN_BYTES = 16;
/** `k_cchPublishedDocumentDescriptionMax`, in bytes of UTF-8 (V499). */
export const DESCRIPTION_MAX_BYTES = 8000;
/** The side of the square preview this repository renders (no size is required, V498). */
export const PREVIEW_SIDE = 1024;

/** The values a description template may name, as `{{NAME}}`. */
export const PLACEHOLDERS = ['VERSION', 'BUILD', 'TAG', 'REPO'];

/** The formatting tags whose openings and closings must pair up (V500 lists them). */
const PAIRED_TAGS = ['h1', 'h2', 'h3', 'b', 'i', 'u', 'strike', 'spoiler', 'noparse', 'code', 'url', 'list', 'olist', 'quote', 'table', 'tr', 'th', 'td'];

/**
 * The description for one release: `template` with each `{{NAME}}` of `values` filled in, its lines
 * trimmed and joined with single spaces into one line. Whether SteamCMD keeps a line break inside a
 * value is not known (V501), so the description has none; its headings and lists still format it.
 */
export function fillDescription(template, values) {
  let text = template;
  for (const name of PLACEHOLDERS) {
    const value = values[name];
    if (typeof value !== 'string' || value === '') throw new Error(`no value for {{${name}}}`);
    text = text.split(`{{${name}}}`).join(value);
  }
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line !== '')
    .join(' ');
}

/** What keeps `text` from being a description the workflow can send (none when it can). */
export function descriptionProblems(text) {
  const problems = [];
  const bytes = Buffer.byteLength(text, 'utf8');
  if (bytes > DESCRIPTION_MAX_BYTES) problems.push(`${bytes} bytes, over the ${DESCRIPTION_MAX_BYTES} a description may have`);
  // The item file's value is a quoted string whose escapes SteamCMD may not read (V501).
  if (text.includes('"')) problems.push('a double quote (it would end the item file\'s quoted value)');
  if (text.includes('\\')) problems.push('a backslash (SteamCMD may read it as an escape)');
  if (/[\r\n]/.test(text)) problems.push('a line break');
  const left = text.match(/\{\{[A-Z_]+\}\}/g);
  if (left) problems.push(`placeholders left: ${[...new Set(left)].join(', ')}`);
  for (const tag of PAIRED_TAGS) {
    const opened = (text.match(new RegExp(`\\[${tag}(=[^\\]]*)?\\]`, 'gi')) ?? []).length;
    const closed = (text.match(new RegExp(`\\[/${tag}\\]`, 'gi')) ?? []).length;
    if (opened !== closed) problems.push(`[${tag}] opened ${opened} times and closed ${closed} times`);
  }
  return problems;
}

/** A PNG's width and height from its header, or null when `bytes` is no PNG. */
export function pngSize(bytes) {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  if (bytes.length < 24 || !bytes.subarray(0, 8).equals(signature)) return null;
  if (bytes.toString('latin1', 12, 16) !== 'IHDR') return null;
  return { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) };
}

/** What keeps `bytes` from being the preview the workflow uploads (none when it can). */
export function previewProblems(bytes) {
  const problems = [];
  if (bytes.length >= PREVIEW_MAX_BYTES) problems.push(`${bytes.length} bytes, not under the ${PREVIEW_MAX_BYTES} a preview may have`);
  if (bytes.length < PREVIEW_MIN_BYTES) problems.push(`${bytes.length} bytes, under the ${PREVIEW_MIN_BYTES} a preview needs`);
  const size = pngSize(bytes);
  if (!size) problems.push('not a PNG');
  else if (size.width !== PREVIEW_SIDE || size.height !== PREVIEW_SIDE) {
    problems.push(`${size.width} x ${size.height}, not the ${PREVIEW_SIDE} x ${PREVIEW_SIDE} square it is rendered at`);
  }
  return problems;
}
