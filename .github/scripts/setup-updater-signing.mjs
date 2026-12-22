import { randomBytes } from 'node:crypto';
import { access, mkdir, readFile, writeFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { resolve } from 'node:path';

function run(command, args, options = {}) {
  const result = spawnSync(command, args, { encoding: 'utf8', windowsHide: true, ...options });
  if (result.status !== 0) throw new Error(`${command} failed: ${result.stderr || 'see build environment'}`);
  return result.stdout;
}
const repository = 'apple050620312/NCUTInternetAutoLogin';
const names = ['TAURI_SIGNING_PRIVATE_KEY', 'TAURI_SIGNING_PRIVATE_KEY_PASSWORD'];
const secrets = JSON.parse(run('gh', ['secret', 'list', '--repo', repository, '--json', 'name'])).map(secret => secret.name);
if (names.some(name => secrets.includes(name))) {
  if (!names.every(name => secrets.includes(name))) throw new Error('Updater signing is partially configured; preserve the existing key.');
  console.log('Updater signing is already configured; existing key preserved.');
} else {
  const directory = resolve('.tools/updater-signing');
  const keyPath = resolve(directory, 'updater.key');
  const credentialsPath = resolve(directory, 'credentials.json');
  await mkdir(directory, { recursive: true });
  if (!await access(keyPath).then(() => true, () => false)) {
    const password = randomBytes(32).toString('hex');
    await writeFile(credentialsPath, JSON.stringify({ password }), { mode: 0o600 });
    run(process.execPath, [resolve('Desktop/node_modules/@tauri-apps/cli/tauri.js'), 'signer', 'generate', '--ci', '--password', password, '--write-keys', keyPath]);
  }
  const { password } = JSON.parse(await readFile(credentialsPath, 'utf8'));
  run('gh', ['secret', 'set', names[0], '--repo', repository], { input: (await readFile(keyPath, 'utf8')).trim() });
  run('gh', ['secret', 'set', names[1], '--repo', repository], { input: password });
  console.log('Updater signing key configured in GitHub Actions secrets. Back up .tools/updater-signing (ignored by Git).');
  console.log(`Public key for Desktop/src-tauri/tauri.conf.json:\n${(await readFile(`${keyPath}.pub`, 'utf8')).trim()}`);
}
