// Print every failed test (file + assertion + first line of the error) from the vitest JSON reports.
const fs = require('fs')
const path = require('path')
const dir = process.argv[2] || 'D:/cc-workspace/octoagent/_eval/data/test-logs/genoffice'
for (const f of fs.readdirSync(dir).filter((n) => n.endsWith('.json'))) {
  const j = JSON.parse(fs.readFileSync(path.join(dir, f), 'utf8'))
  const bad = j.testResults.filter((r) => r.status !== 'passed')
  if (!bad.length) continue
  console.log(`== ${f}`)
  for (const r of bad) {
    const file = r.name.replace(/\\/g, '/').split('/').slice(-3).join('/')
    const failed = r.assertionResults.filter((a) => a.status === 'failed')
    if (!failed.length) console.log(`  [suite] ${file} :: ${(r.message || '').split('\n')[0].slice(0, 220)}`)
    for (const a of failed) {
      const msg = (a.failureMessages[0] || '').split('\n').find((l) => l.trim()) || ''
      console.log(`  [test]  ${file} :: ${a.title.slice(0, 90)}\n          ${msg.trim().slice(0, 240)}`)
    }
  }
}
