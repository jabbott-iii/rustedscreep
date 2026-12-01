// The Steam Workshop page of a release (ADR-034 amendment 1; docs/RELEASE.md).
//
//   node js/tools/workshop.mjs preview
//     Renders .github/workshop/preview.svg to preview.png with a local headless Chrome (the CHROME
//     variable names the program, else the first of google-chrome, google-chrome-stable, chromium
//     and chromium-browser that runs), then checks it. Run it after changing the SVG, and commit
//     both files: the release uploads the PNG and builds nothing.
//
//   node js/tools/workshop.mjs check
//     Checks the committed preview and the description template, filled with long sample values.
//
//   node js/tools/workshop.mjs page --version V --build B --tag T --repo URL --out DIR
//     The release workflow's `check` job: writes DIR/description.txt (the template filled for this
//     release, on one line) and DIR/preview.png, or fails when either would not upload.
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { fail, isMain, run } from './lib/common.mjs';
import {
  DESCRIPTION_TEMPLATE,
  PREVIEW_PNG,
  PREVIEW_SIDE,
  PREVIEW_SVG,
  descriptionProblems,
  fillDescription,
  previewProblems,
} from './lib/workshop.mjs';

const BROWSERS = ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser'];

/** Long sample values: a description that fits with these fits with any real release's. */
export const SAMPLE_VALUES = {
  VERSION: '10.10.10-rc.10',
  BUILD: '0123456789ab-dirty-01234567+profiler+trap-test',
  TAG: 'v10.10.10-rc.10',
  REPO: 'https://github.com/jabbott-iii/rustedscreep',
};

function report(what, problems) {
  if (problems.length) fail(`${what}:\n  ${problems.join('\n  ')}`);
}

function renderPreview() {
  const work = mkdtempSync(join(tmpdir(), 'rustedscreep-workshop-'));
  try {
    const page = join(work, 'page.html');
    const shot = join(work, 'preview.png');
    writeFileSync(
      page,
      `<!doctype html><html><head><style>html,body{margin:0;background:#000}` +
        `img{display:block;width:${PREVIEW_SIDE}px;height:${PREVIEW_SIDE}px}</style></head>` +
        `<body><img src="${pathToFileURL(PREVIEW_SVG).href}"></body></html>\n`,
    );
    const args = [
      '--headless=new',
      '--disable-gpu',
      '--hide-scrollbars',
      '--allow-file-access-from-files',
      `--user-data-dir=${join(work, 'profile')}`,
      `--window-size=${PREVIEW_SIDE},${PREVIEW_SIDE}`,
      `--screenshot=${shot}`,
      pathToFileURL(page).href,
    ];
    const browsers = process.env.CHROME ? [process.env.CHROME] : BROWSERS;
    let rendered = false;
    for (const browser of browsers) {
      const res = run(browser, args, { capture: true });
      if (res.ok) {
        rendered = true;
        break;
      }
    }
    if (!rendered) fail(`no headless Chrome rendered the preview (tried ${browsers.join(', ')}; set CHROME to its program)`);
    const bytes = readFileSync(shot);
    report('the rendered preview', previewProblems(bytes));
    writeFileSync(PREVIEW_PNG, bytes);
    console.log(`wrote ${PREVIEW_PNG} (${bytes.length} bytes)`);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

function checkCommitted() {
  report('the preview', previewProblems(readFileSync(PREVIEW_PNG)));
  const text = fillDescription(readFileSync(DESCRIPTION_TEMPLATE, 'utf8'), SAMPLE_VALUES);
  report('the description with long sample values', descriptionProblems(text));
  console.log(`workshop page ok: preview ${readFileSync(PREVIEW_PNG).length} bytes, description ${Buffer.byteLength(text, 'utf8')} bytes with long sample values`);
}

function writePage(argv) {
  const opts = {};
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i];
    const value = argv[i + 1];
    if (!['--version', '--build', '--tag', '--repo', '--out'].includes(key) || value === undefined) {
      fail(`usage: workshop.mjs page --version V --build B --tag T --repo URL --out DIR (at ${key})`);
    }
    opts[key.slice(2)] = value;
  }
  for (const key of ['version', 'build', 'tag', 'repo', 'out']) if (!opts[key]) fail(`page needs --${key}`);
  const preview = readFileSync(PREVIEW_PNG);
  report('the preview', previewProblems(preview));
  const text = fillDescription(readFileSync(DESCRIPTION_TEMPLATE, 'utf8'), {
    VERSION: opts.version,
    BUILD: opts.build,
    TAG: opts.tag,
    REPO: opts.repo,
  });
  report('the description', descriptionProblems(text));
  mkdirSync(opts.out, { recursive: true });
  writeFileSync(join(opts.out, 'description.txt'), `${text}\n`);
  copyFileSync(PREVIEW_PNG, join(opts.out, 'preview.png'));
  console.log(`wrote the Workshop page to ${opts.out}: description ${Buffer.byteLength(text, 'utf8')} bytes, preview ${preview.length} bytes`);
}

if (isMain(import.meta.url)) {
  const [command, ...rest] = process.argv.slice(2);
  if (command === 'preview') renderPreview();
  else if (command === 'check') checkCommitted();
  else if (command === 'page') writePage(rest);
  else fail('usage: workshop.mjs preview | check | page --version V --build B --tag T --repo URL --out DIR');
}
