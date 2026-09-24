// Builds docs/design/OctoAgent-设计方案.html from the chapter Markdown files.
// The page renders Markdown client-side (marked, pinned on cdnjs) and draws Mermaid diagrams.
// Usage: node tools/docs/build-design-html.mjs
import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const dir = join(root, 'docs', 'design');
const chapters = readdirSync(dir).filter((f) => /^\d\d[a-z]?-.*\.md$/.test(f)).sort()
  .map((f) => ({ file: f, md: readFileSync(join(dir, f), 'utf8') }));
const template = readFileSync(join(root, 'tools', 'docs', 'design-template.html'), 'utf8');
// JSON inside <script>: neutralise "</" so no chapter text can close the tag.
const payload = JSON.stringify(chapters).replace(/<\//g, '<\\/');
const out = template.replace('/*__CHAPTERS__*/[]', payload)
  .replace('__BUILT__', new Date().toISOString().slice(0, 16).replace('T', ' '));
const target = join(dir, 'OctoAgent-设计方案.html');
writeFileSync(target, out, 'utf8');
console.log(`wrote ${target} (${chapters.length} chapters, ${(out.length / 1024).toFixed(0)} KB)`);
