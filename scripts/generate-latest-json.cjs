// CI 脚本：生成 latest.json（Tauri v2 updater 清单）
const fs = require('fs')
const path = require('path')
const { execSync } = require('child_process')

const TAG = process.env.TAG
if (!TAG) { console.error('Missing TAG env var'); process.exit(1) }

const VERSION = TAG.replace(/^v/, '')
const NOTES = execSync('git log -1 --format=%b HEAD', { encoding: 'utf-8' }).trim()
const PUB_DATE = new Date().toISOString()

const PLATFORM_BASE = `https://github.com/LaoYueHanNi/cc-switch-analyzer/releases/download/${TAG}`

const platforms = {}

function findFilesRecursive(dir, predicate) {
  const results = []
  if (!fs.existsSync(dir)) return results
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name)
    if (entry.isDirectory()) {
      results.push(...findFilesRecursive(fullPath, predicate))
    } else if (entry.isFile() && predicate(entry.name)) {
      results.push(fullPath)
    }
  }
  return results
}

// Windows MSI
const msiFiles = findFilesRecursive(path.join('artifacts', 'windows-msi'), f => f.endsWith('.msi'))
if (msiFiles.length > 0) {
  const msiPath = msiFiles[0]
  const msiName = path.basename(msiPath)
  const sigPath = msiPath + '.sig'
  const signature = fs.existsSync(sigPath) ? fs.readFileSync(sigPath, 'utf-8').trim() : ''
  const size = fs.statSync(msiPath).size
  const url = `${PLATFORM_BASE}/${msiName.replace(/ /g, '.')}`
  console.log(`Windows MSI: ${msiName} (${(size / 1024 / 1024).toFixed(1)} MB)`)
  console.log(`  URL: ${url}`)
  console.log(`  Signature: ${signature ? 'OK' : 'MISSING'}`)
  platforms['windows-x86_64'] = { url, size, signature }
}

// macOS (.tar.gz for Tauri v2 updater; upload-artifact preserves dmg/ and macos/ subdirs)
const tarFiles = findFilesRecursive(path.join('artifacts', 'macos-dmg'), f => f.endsWith('.tar.gz'))
for (const filePath of tarFiles) {
  const file = path.basename(filePath)
  const sigPath = filePath + '.sig'
  const signature = fs.existsSync(sigPath) ? fs.readFileSync(sigPath, 'utf-8').trim() : ''
  const size = fs.statSync(filePath).size
  const url = `${PLATFORM_BASE}/${file.replace(/ /g, '.')}`
  const platformKey = (file.includes('x86_64') || file.includes('x64')) ? 'darwin-x86_64' : 'darwin-aarch64'
  console.log(`macOS ${platformKey}: ${file} (${(size / 1024 / 1024).toFixed(1)} MB)`)
  console.log(`  URL: ${url}`)
  console.log(`  Signature: ${signature ? 'OK' : 'MISSING'}`)
  platforms[platformKey] = { url, size, signature }
}

const requiredPlatforms = ['windows-x86_64', 'darwin-aarch64']
for (const key of requiredPlatforms) {
  if (!platforms[key]) {
    console.error(`ERROR: Missing required platform "${key}" in latest.json`)
    process.exit(1)
  }
  if (!platforms[key].signature) {
    console.error(`ERROR: Missing signature for platform "${key}"`)
    process.exit(1)
  }
}

const manifest = {
  version: VERSION,
  notes: NOTES,
  pub_date: PUB_DATE,
  platforms,
}

fs.writeFileSync('latest.json', JSON.stringify(manifest, null, 2))
console.log('\nGenerated latest.json:')
console.log(JSON.stringify(manifest, null, 2))
