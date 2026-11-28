import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { ROOT } from './lib/common.mjs';

function assertSameFile(left, right) {
  const leftBytes = readFileSync(join(ROOT, left));
  const rightBytes = readFileSync(join(ROOT, right));
  assert.ok(leftBytes.equals(rightBytes), `${left} and ${right} differ`);
}

function listFiles(directory, include = () => true) {
  const root = join(ROOT, directory);
  return readdirSync(root, { recursive: true })
    .filter(name => include(name) && statSync(join(root, name)).isFile())
    .sort();
}

function assertSameFiles(left, right, include) {
  const names = listFiles(left, include);
  assert.deepEqual(listFiles(right, include), names);
  for (const name of names) assertSameFile(join(left, name), join(right, name));
}

function readText(path) {
  return readFileSync(join(ROOT, path), 'utf8').replaceAll('\r\n', '\n');
}

function assertSameSubagent(claudeFile, codexFile) {
  // The repository uses single-line metadata and a multiline prompt in both formats.
  const claude = /^---\n([\s\S]+?)\n---\n([\s\S]+)$/.exec(readText(claudeFile));
  assert.ok(claude, `${claudeFile} needs frontmatter and a prompt`);
  const [, frontmatter, claudePrompt] = claude;

  const codexText = readText(codexFile);
  const codex = /^developer_instructions[ \t]*=[ \t]*("""|''')\n([\s\S]*?)\1[ \t]*$/m.exec(codexText);
  assert.ok(codex, `${codexFile} needs multiline developer_instructions`);
  const [promptBlock, delimiter, codexPrompt] = codex;
  const metadata = codexText.replace(promptBlock, '');

  for (const field of ['name', 'description']) {
    const claudeValue = new RegExp('^' + field + ':[ \\t]+(.+)$', 'm').exec(frontmatter)?.[1];
    const codexValue = new RegExp('^' + field + '[ \\t]*=[ \\t]*(.+)$', 'm').exec(metadata)?.[1];
    assert.ok(claudeValue, `${claudeFile} needs ${field}`);
    const literalMatches = !claudeValue.includes("'") && codexValue === "'" + claudeValue + "'";
    assert.ok(literalMatches || codexValue === JSON.stringify(claudeValue), `${codexFile} ${field} differs from ${claudeFile}`);
  }

  const prompt = claudePrompt.trim();
  assert.ok(prompt, `${claudeFile} needs a prompt`);
  const expectedPrompt = delimiter === '"""' ? prompt.replaceAll('\\', '\\\\').replaceAll('"""', '\\"""') : prompt;
  assert.equal(codexPrompt.trim(), expectedPrompt, `${codexFile} instructions differ from ${claudeFile}`);
}

test('Claude and Codex have identical project instructions', () => {
  assertSameFile('CLAUDE.md', 'AGENTS.md');
});

test('Claude and Codex have the same Markdown rules and path patterns', () => {
  assertSameFiles('.claude/rules', '.codex/rules', name => name.endsWith('.md'));
});

test('Claude and Codex have identical skills and supporting files', () => {
  assertSameFiles('.claude/skills', '.agents/skills');
});

test('Claude and Codex define the same subagent roles', () => {
  const claude = '.claude/agents';
  const codex = '.codex/agents';
  const roleNames = (directory, extension) => listFiles(directory, name => name.endsWith(extension))
    .map(name => name.slice(0, -extension.length));
  const roles = roleNames(claude, '.md');
  assert.deepEqual(roleNames(codex, '.toml'), roles);
  for (const role of roles) assertSameSubagent(join(claude, `${role}.md`), join(codex, `${role}.toml`));
});
