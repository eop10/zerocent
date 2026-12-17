#!/usr/bin/env bash
# Синхронизирует версию во всех манифестах и ссылках репозитория.
# Использование:
#   ./scripts/bump-version.sh 1.0.0
#   ./scripts/bump-version.sh --check

set -euo pipefail
cd "$(dirname "$0")/.."

if [ "${1:-}" = "--check" ]; then
  node - <<'NODE'
const fs = require('fs');
const cargo = fs.readFileSync('Cargo.toml', 'utf8').match(/^version = "([^"]+)"/m)?.[1];
const rootPkg = JSON.parse(fs.readFileSync('package.json', 'utf8')).version;
const uiPkg = JSON.parse(fs.readFileSync('ui/package.json', 'utf8')).version;
const tauri = JSON.parse(fs.readFileSync('src-tauri/tauri.conf.json', 'utf8')).version;
const pkgbuild = fs.readFileSync('packaging/arch/PKGBUILD', 'utf8').match(/^pkgver=([^\s]+)/m)?.[1];
const bugTpl = fs.readFileSync('.github/ISSUE_TEMPLATE/bug_report.yml', 'utf8').match(/placeholder: "v([^"]+)"/)?.[1];
const handoff = fs.readFileSync('HANDOFF.md', 'utf8').match(/^# Handoff: ZeroCent \(`v([^`]+)`\)/m)?.[1];
const readmeRu = fs.readFileSync('README.md', 'utf8').match(/releases\/tag\/v([^\s")]+)/)?.[1];
const readmeEn = fs.readFileSync('README.en.md', 'utf8').match(/releases\/tag\/v([^\s")]+)/)?.[1];
const versions = {
  'Cargo.toml': cargo,
  'package.json': rootPkg,
  'ui/package.json': uiPkg,
  'src-tauri/tauri.conf.json': tauri,
  'packaging/arch/PKGBUILD': pkgbuild,
  '.github/ISSUE_TEMPLATE/bug_report.yml': bugTpl,
  'HANDOFF.md': handoff,
  'README.md': readmeRu,
  'README.en.md': readmeEn,
};
const uniq = new Set(Object.values(versions));
if (uniq.size !== 1 || !cargo) {
  console.error('Version mismatch:', versions);
  process.exit(1);
}
console.log('Versions aligned:', cargo);
NODE
  exit 0
fi

VER="${1:-}"
if [[ ! "$VER" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Usage: $0 <X.Y.Z | --check>" >&2
  exit 1
fi

VER="$VER" node - <<'NODE'
const fs = require('fs');
const ver = process.env.VER;
const cur = fs.readFileSync('Cargo.toml', 'utf8').match(/^version = "([^"]+)"/m)?.[1];
if (!cur) throw new Error('Current version not found in Cargo.toml');

const updateText = (path, regex, repl) => {
  const src = fs.readFileSync(path, 'utf8');
  if (!regex.test(src)) throw new Error(`Pattern not found in ${path}`);
  fs.writeFileSync(path, src.replace(regex, repl));
};

const replaceExactVersion = (path) => {
  const src = fs.readFileSync(path, 'utf8');
  const escaped = cur.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(escaped, 'g');
  if (!re.test(src)) throw new Error(`Version ${cur} not found in ${path}`);
  fs.writeFileSync(path, src.replace(re, ver));
};

const updateJson = (path) => {
  const obj = JSON.parse(fs.readFileSync(path, 'utf8'));
  obj.version = ver;
  fs.writeFileSync(path, JSON.stringify(obj, null, 2) + '\n');
};

updateText('Cargo.toml', /^version = "[^"]+"/m, `version = "${ver}"`);
updateText('packaging/arch/PKGBUILD', /^pkgver=[^\s]+/m, `pkgver=${ver}`);
updateJson('package.json');
updateJson('ui/package.json');
updateJson('src-tauri/tauri.conf.json');
replaceExactVersion('.github/ISSUE_TEMPLATE/bug_report.yml');
replaceExactVersion('HANDOFF.md');
replaceExactVersion('README.md');
replaceExactVersion('README.en.md');
console.log(`Updated all manifests and docs from ${cur} to ${ver}`);
NODE
