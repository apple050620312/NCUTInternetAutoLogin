// The updater compares these versions with the release, so they must always agree.
import { readFile } from 'node:fs/promises';

const read = path => readFile(path, 'utf8');
const json = async path => JSON.parse(await read(path)).version;
const versions = {
  'Cargo.toml': (await read('Cargo.toml')).match(/\[workspace\.package\]\s+version = "([^"]+)"/)?.[1],
  'OpenWrt/Makefile': (await read('OpenWrt/Makefile')).match(/^PKG_VERSION:=(.+)$/m)?.[1].trim(),
};
for (const app of ['Desktop', 'Android']) {
  for (const file of ['package.json', 'package-lock.json', 'src-tauri/tauri.conf.json']) versions[`${app}/${file}`] = await json(`${app}/${file}`);
}
if (process.env.GITHUB_REF?.startsWith('refs/tags/v')) versions['Git tag'] = process.env.GITHUB_REF.slice('refs/tags/v'.length);
if (new Set(Object.values(versions)).size !== 1) throw new Error(`Versions do not match: ${JSON.stringify(versions, null, 2)}`);
console.log(`Version ${versions['Cargo.toml']}`);
