// Verify the updater signatures with the public key shipped in the app, then
// publish them in latest.json. A mismatched key would break every later update.
import { createHash, createPublicKey, verify } from 'node:crypto';
import { readFile, rm, writeFile } from 'node:fs/promises';

const config = JSON.parse(await readFile('Desktop/src-tauri/tauri.conf.json', 'utf8'));
const { version } = config;
const packet = (encoded, line) => Buffer.from(Buffer.from(encoded, 'base64').toString('utf8').split('\n')[line], 'base64');
const publicPacket = packet(config.plugins.updater.pubkey, 1);
const publicKey = createPublicKey({
  key: Buffer.concat([Buffer.from('302a300506032b6570032100', 'hex'), publicPacket.subarray(10)]),
  format: 'der',
  type: 'spki',
});
const files = {
  'windows-x86_64': 'NCUT-Windows.exe',
  'linux-x86_64': 'NCUT-Linux.AppImage',
  'darwin-aarch64': 'NCUT-macOS.app.tar.gz',
  'darwin-x86_64': 'NCUT-macOS.app.tar.gz',
};
const signatures = {};
for (const file of new Set(Object.values(files))) {
  const path = `release-assets/${file}`;
  const signature = (await readFile(`${path}.sig`, 'utf8')).trim();
  const signed = packet(signature, 1);
  const digest = createHash('blake2b512').update(await readFile(path)).digest();
  if (signed.subarray(0, 2).toString() !== 'ED' || !signed.subarray(2, 10).equals(publicPacket.subarray(2, 10)) ||
      !verify(null, digest, publicKey, signed.subarray(10))) throw new Error(`Invalid updater signature: ${file}`);
  signatures[file] = signature;
}
await writeFile('release-assets/latest.json', JSON.stringify({
  version,
  pub_date: new Date().toISOString(),
  platforms: Object.fromEntries(Object.entries(files).map(([platform, file]) => [platform, {
    signature: signatures[file],
    url: `https://github.com/apple050620312/NCUTInternetAutoLogin/releases/download/v${version}/${file}`,
  }])),
}, null, 2));
for (const file of Object.keys(signatures)) await rm(`release-assets/${file}.sig`);
console.log(`Prepared update manifest for ${version}`);
