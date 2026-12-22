import { test } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import { mkdir, mkdtemp, writeFile, chmod, rm, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, delimiter } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync, spawn, spawnSync } from 'node:child_process';

const script = fileURLToPath(new URL('../files/ncut-autologin.sh', import.meta.url));
const windows = process.platform === 'win32';
const busybox = process.env.NCUT_TEST_SHELL === 'busybox';
const shell = busybox
  ? execFileSync('/bin/sh', ['-c', 'command -v busybox'], { encoding: 'utf8' }).trim()
  : windows ? 'C:/Program Files/Git/bin/sh.exe' : '/bin/sh';
const username = 's+中文&= 123';
const password = 'secret&=+"\'\\ 密碼';

async function putScript(bin, name, source) {
  const path = join(bin, name);
  await writeFile(path, '#!/bin/sh\n' + source + '\n');
  await chmod(path, 0o755);
}

// Functions take precedence over built-in applets on BusyBox versions that
// run sleep directly. All requests and portal parsing still use the real commands.
const monitorSetup = String.raw`
cut() { cat "$TEST_CLOCK"; }
logger() { :; }
sleep() {
  now=$(cat "$TEST_CLOCK")
  if [ "$now" -ge "$TEST_STOP" ]; then
    kill -TERM "$$"
    return
  fi
  printf '%s\n' "$1" >> "$TEST_DELAYS"
  printf '%s\n' "$((now + $1))" > "$TEST_CLOCK"
}
script=$1
shift
. "$script"`;

async function fixture(mode, operation = 'login', options = {}) {
  const unavailableChallenge = ['stale_http', 'stale_js', 'closed_challenge', 'malformed_challenge'].includes(mode);
  let online = ['online', 'monitor', 'disabled', 'unconfirmed'].includes(mode) ||
    (unavailableChallenge && operation === 'run');
  const gateway = ['direct', 'closed_post', 'monitor', 'disabled', 'unconfirmed', 'pin_origin',
    'gateway_offline', 'pinned_unavailable', 'pinned_redirect', 'foreign_keepalive', 'foreign_redirect'].includes(mode);
  const campusForm = gateway || ['campus_http', 'campus_js', 'cache_refresh'].includes(mode);
  const attempts = [];
  const clockAtLogin = [];
  const challengePaths = [];
  const requests = [];
  let keepalives = 0;
  let connectivityAttempts = 0;
  let refreshGateway = false;
  let fixtureError;
  const work = await mkdtemp(join(tmpdir(), 'ncut-fixture-'));
  const bin = join(work, 'bin');
  await mkdir(bin);
  const clock = join(work, 'clock');
  const delays = join(work, 'delays');
  const gatewayFile = join(work, 'gateway');
  await putScript(bin, 'uci', String.raw`
case "$*" in
    *.username) printf '%s' "$TEST_USERNAME" ;;
    *.password) printf '%s' "$TEST_PASSWORD" ;;
    *.interval) printf '%s' "$TEST_INTERVAL" ;;
    *.portal_url) printf '%s' "$TEST_GATEWAY" ;;
    *.renewal_minutes) printf '%s' "$TEST_RENEWAL" ;;
esac`);
  // jsonfilter is part of the OpenWrt base system. Match its Status queries on
  // hosts that run these HTTP fixtures without the OpenWrt userspace.
  const jsonfilter = join(work, 'jsonfilter.cjs');
  await writeFile(jsonfilter, `
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const [inputFlag, file, typeFlag, typePath, valueFlag, valuePath] = process.argv.slice(2);
assert.deepEqual([inputFlag, typeFlag, typePath, valueFlag, valuePath], ['-i', '-t', '@.Status', '-e', '@.Status']);
try {
  const status = JSON.parse(readFileSync(file, 'utf8')).Status;
  if (status == null) process.exit(1);
  console.log(Number.isInteger(status) ? 'int' : typeof status);
  console.log(status);
} catch (error) {
  if (!(error instanceof SyntaxError)) throw error;
  process.exit(1);
}
`);
  await putScript(bin, 'jsonfilter', 'exec node "$TEST_JSONFILTER" "$@"');
  const paths = [bin];
  if (busybox) {
    const applets = join(work, 'applets');
    await mkdir(applets);
    const result = spawnSync(shell, ['--install', '-s', applets]);
    assert.equal(result.status, 0, result.stderr.toString());
    paths.push(applets);
  }
  if (windows) {
    // Native curl needs Windows paths for file arguments embedded after '@'.
    await putScript(bin, 'curl', heredocCurl());
    await putScript(bin, 'hexdump', 'exec xxd -p -l 8 /dev/urandom');
    paths.push('C:/Program Files/Git/mingw64/bin');
  }
  if (operation === 'run') {
    await writeFile(clock, '0\n');
    await writeFile(delays, '');
  }

  const server = http.createServer(async (request, response) => {
    try {
      const gatewayHost = `localhost:${response.socket.localPort}`;
      const origin = `http://${request.headers.host}`;
      const url = new URL(request.url, origin);
      requests.push(`${request.method} ${url.pathname}`);
      if (url.pathname === '/dns-query') {
        connectivityAttempts += 1;
        assert.equal(request.method, 'GET');
        assert.equal(url.search, '?name=example.com&type=A');
        assert.equal(request.headers.accept, 'application/dns-json');
        assert.equal(request.headers.cookie, undefined);
        assert.equal(request.headers.authorization, undefined);
        if (mode === 'closed_post' && connectivityAttempts === 2) { response.writeHead(503).end(); return; }
        if (mode === 'monitor' && attempts.length === 1 && keepalives === 1 &&
            Number(await readFile(clock, 'utf8')) >= 65) online = false;
        if (mode === 'learned_monitor' && attempts.length === 0 &&
            Number(await readFile(clock, 'utf8')) >= 120) online = false;
        if (unavailableChallenge && operation === 'run' && connectivityAttempts === 2) online = false;
        if (mode === 'doh_redirect') { response.writeHead(302, { Location: '/steal' }).end(); return; }
        if (mode === 'doh_wrong_type') { response.end('{"Status":0}'); return; }
        response.setHeader('Content-Type', 'Application/DNS-JSON; charset=utf-8');
        if (mode === 'doh_bad_json') { response.end('{"Status":0'); return; }
        if (mode === 'doh_bad_status') { response.end('{"Status":2}'); return; }
        if (mode === 'doh_string_status') { response.end('{"Status":"0"}'); return; }
        if (online) { response.end('{"Status":0,"Answer":[{"data":"192.0.2.2"}]}'); return; }
        response.writeHead(503).end();
        return;
      }
      if (url.pathname === '/probe') {
        if (online || mode.startsWith('doh_')) { response.writeHead(204).end(); return; }
        if (mode === 'unrelated') { response.end('<title>Other network</title>'); return; }
        if (mode === 'direct' || mode === 'gateway_offline') { request.socket.destroy(); return; }
        if (gateway && !['pin_origin', 'pinned_unavailable', 'pinned_redirect'].includes(mode)) { response.writeHead(503).end(); return; }
        const path = campusForm && mode !== 'campus_js' && mode !== 'pin_origin'
          ? '/login?url-token' : '/fgtauth?url-token';
        const differentOrigin = unavailableChallenge || refreshGateway ||
          ['campus_js', 'pin_origin', 'pinned_unavailable', 'pinned_redirect'].includes(mode);
        const target = differentOrigin ? `http://${gatewayHost}${path}` : path;
        if (mode === 'campus_js' || mode === 'stale_js') {
          response.end(`<html><head><script>window.location="${target}";</script></head></html>`);
        } else if (mode === 'js') {
          response.end(`<script>window.location.replace('${target}');</script>`);
        } else {
          response.writeHead(302, { Location: mode === 'closed_challenge' ? '/redirect' : target }).end();
        }
        return;
      }
      if (url.pathname === '/redirect' && mode === 'closed_challenge') {
        response.writeHead(302, { Location: `http://${gatewayHost}/fgtauth?url-token` }).end();
        return;
      }
      if (url.pathname === '/fgtauth' || url.pathname === '/login') {
        challengePaths.push(request.url);
        if (unavailableChallenge || mode === 'campus_js') assert.equal(url.host, gatewayHost);
        if (['pinned_unavailable', 'pinned_redirect'].includes(mode) && url.host !== gatewayHost) {
          if (mode === 'pinned_redirect') response.writeHead(302, { Location: `http://${gatewayHost}/steal` }).end();
          else response.writeHead(503).end();
          return;
        }
        if (mode === 'gateway_offline') { response.writeHead(503).end(); return; }
        if (refreshGateway && url.host !== gatewayHost) { response.end('<title>Old gateway</title>'); return; }
        if (unavailableChallenge && url.pathname === '/fgtauth') {
          if (mode === 'closed_challenge') request.socket.destroy();
          else if (mode === 'malformed_challenge') response.end('<title>國立勤益科技大學</title><form><input name="username"></form>');
          else response.writeHead(410).end();
          return;
        }
        const campus = url.pathname === '/login' || mode === 'campus_js';
        if (url.pathname === '/login' && (gateway || unavailableChallenge)) {
          assert.match(url.search, /^\?[0-9a-f]{16}$/);
        }
        const title = mode === 'wrong_title' ? 'Other network' : '國立勤益科技大學';
        const action = mode === 'foreign_form' ? 'http://example.com/steal' : campus ? '/' : '/auth';
        const token = campus ? `fixture-${challengePaths.length}` : 'token&amp;special';
        response.setHeader('Set-Cookie', 'session=fixture; Path=/');
        response.end(`<title>${title}</title>
          <form action='/unrelated'><input name='username'></form>
          <form action='${action}' method='post'>
            ${campus ? `<input type='hidden' name='4Tredir' value='${url.href}'>` : ''}
            <input value='${token}' name='magic' type='hidden'>
            <input name='username'><input name='password'>
          </form>`);
        return;
      }
      if (request.method === 'POST' && (url.pathname === '/auth' || url.pathname === '/')) {
        const formUrl = new URL(request.headers.referer);
        attempts.push(request.url);
        if (operation === 'run') clockAtLogin.push(Number(await readFile(clock, 'utf8')));
        let body = '';
        for await (const chunk of request) body += chunk;
        const form = new URLSearchParams(body);
        assert.equal(form.get('username'), username);
        assert.equal(form.get('password'), password);
        assert.equal(request.headers.origin, origin);
        assert.match(request.headers.cookie ?? '', /session=fixture/);
        if (url.pathname === '/') {
          assert.equal(form.get('magic'), `fixture-${challengePaths.length}`);
          assert.equal(form.get('4Tredir'), formUrl.href);
        } else {
          assert.equal(form.get('magic'), 'token&special');
          assert.equal(form.get('4Tredir'), `${origin}/dns-query?name=example.com&type=A`);
        }
        if (mode === 'reject') { response.end('invalid password'); return; }
        if (mode === 'post_redirect' || mode === 'foreign_redirect') {
          response.writeHead(307, { Location: `http://localhost:${response.socket.localPort}/steal` }).end();
          return;
        }
        online = mode !== 'false_success';
        if (mode === 'closed_post') { request.socket.destroy(); return; }
        if (mode === 'unconfirmed') { response.end('<title>請重新登入</title>'); return; }
        if (mode === 'foreign_keepalive') {
          response.end(`<script>location='http://localhost:${response.socket.localPort}/steal?session';</script>`);
          return;
        }
        response.end(`<script>window.location='/keepalive?session-${attempts.length}';</script>`);
        return;
      }
      if (url.pathname === '/keepalive') {
        assert.equal(request.method, 'GET');
        assert.equal(url.search, `?session-${attempts.length}`);
        keepalives += 1;
        response.end("<title>國立勤益科技大學</title>你已成功登入<a href='/logout?session-token'>登出</a>");
        return;
      }
      if (url.pathname === '/logout' || url.pathname === '/steal') {
        assert.fail(`unexpected ${url.pathname} request`);
      }
      response.writeHead(404).end();
    } catch (error) {
      fixtureError ??= error;
      response.writeHead(500).end();
    }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const url = `http://127.0.0.1:${server.address().port}`;
  const learnedOrigin = url.replace('127.0.0.1', 'localhost');
  const posix = path => path.replaceAll('\\', '/');
  try {
    if (options.savedGateway) {
      await writeFile(gatewayFile, options.savedGateway.replace('{origin}', url).replace('{learnedOrigin}', learnedOrigin));
    }
    const env = {
      ...process.env,
      NCUT_TEST_BIN: bin,
      TMPDIR: posix(work),
      NCUT_CONNECTIVITY_URL: `${url}/dns-query?name=example.com&type=A`,
      NCUT_PROBE: `${url}/probe`,
      NCUT_GATEWAY_FILE: posix(gatewayFile),
      TEST_JSONFILTER: posix(jsonfilter),
      TEST_USERNAME: username,
      TEST_PASSWORD: password,
      TEST_INTERVAL: options.interval ?? '5',
      TEST_GATEWAY: gateway ? url : '',
      TEST_RENEWAL: options.renewal ?? '1',
      TEST_CLOCK: posix(clock),
      TEST_DELAYS: posix(delays),
      TEST_STOP: options.stop ?? '70',
    };
    const pathKey = Object.keys(env).find(key => key.toLowerCase() === 'path') || 'PATH';
    env[pathKey] = [...paths, env[pathKey]].join(delimiter);
    const pathSetup = windows ? 'export PATH="$(cygpath -u "$NCUT_TEST_BIN"):$PATH"\n' : '';
    const steps = [];
    for (const step of options.steps ?? [{ operation }]) {
      online = step.online ?? online;
      refreshGateway = step.refreshGateway ?? refreshGateway;
      if (step.manualGateway != null) env.TEST_GATEWAY = step.manualGateway.replace('{origin}', url);
      const initialRequest = requests.length;
      const result = await runCommand(step.operation, env, pathSetup, delays, step.count);
      assert.ifError(fixtureError);
      let savedGateway = '';
      try {
        savedGateway = await readFile(gatewayFile, 'utf8');
      } catch (error) {
        if (error.code !== 'ENOENT') throw error;
      }
      steps.push({ ...result, requests: requests.slice(initialRequest), savedGateway });
    }
    return { ...steps.at(-1), url, steps, attempts, keepalives, challengePaths, clockAtLogin };
  } finally {
    await new Promise(resolve => server.close(resolve));
    await rm(work, { recursive: true, force: true });
  }
}

async function runCommand(operation, env, pathSetup, delays, count = 1) {
  const results = await Promise.all(Array.from({ length: count }, () => spawnCommand(operation, env, pathSetup, delays)));
  for (const result of results.slice(1)) assert.deepEqual(result, results[0]);
  return results[0];
}

async function spawnCommand(operation, env, pathSetup, delays) {
  const setup = operation === 'run' ? monitorSetup : 'exec /bin/sh "$@"';
  const args = operation === 'run' || windows
    ? ['-c', pathSetup + setup, 'fixture', script.replaceAll('\\', '/'), operation]
    : [script, operation];
  if (busybox) args.unshift('sh');
  const child = spawn(shell, args, { env, windowsHide: true });
  const timer = setTimeout(() => child.kill(), 40_000);
  try {
    let output = '', error = '';
    child.stdout.on('data', chunk => output += chunk);
    child.stderr.on('data', chunk => error += chunk);
    const code = await new Promise((resolve, reject) => {
      child.on('error', reject);
      child.on('close', resolve);
    });
    assert.equal(error, '');
    const sleepDelays = operation !== 'run' ? [] :
      (await readFile(delays, 'utf8')).trim().split('\n').filter(Boolean).map(Number);
    return { code, output: output.trim(), sleepDelays };
  } finally {
    clearTimeout(timer);
  }
}

function heredocCurl() {
  return [
    'for arg do',
    '  case "$arg" in *@/*) prefix=${arg%%@*}; path=${arg#*@}; arg="$prefix@$(cygpath -w "$path")" ;; esac',
    '  shift',
    '  set -- "$@" "$arg"',
    'done',
    "exec '/c/Program Files/Git/mingw64/bin/curl.exe' \"$@\"",
  ].join('\n');
}

test('OpenWrt accepts both portal paths and preserves the original challenge and cookies', async () => {
  for (const mode of ['http', 'js', 'campus_http', 'campus_js']) {
    const result = await fixture(mode);
    assert.equal(result.code, 0);
    assert.equal(result.output, 'online');
    assert.equal(result.challengePaths.length, 1);
    assert.equal(result.attempts.length, 1);
    assert.equal(result.keepalives, 1);
  }
});

test('OpenWrt refreshes an unavailable login page with the gateway setting blank', async t => {
  for (const mode of ['stale_http', 'stale_js', 'closed_challenge', 'malformed_challenge']) {
    await t.test(mode, async () => {
      const result = await fixture(mode);
      assert.equal(result.output, 'online');
      assert.equal(result.code, 0);
      assert.match(result.challengePaths[0], /^\/fgtauth\?url-token$/);
      assert.match(result.challengePaths[1], /^\/login\?[0-9a-f]{16}$/);
      assert.deepEqual(result.attempts, ['/']);
      assert.equal(result.keepalives, 1);
    });
  }
});

test('OpenWrt uses the local gateway when the external probe cannot open a connection', async () => {
  for (const mode of ['direct', 'closed_post', 'pin_origin']) {
    const result = await fixture(mode);
    assert.equal(result.code, 0);
    assert.equal(result.output, 'online');
    assert.equal(result.challengePaths.filter(path => path.startsWith('/login?')).length, 1);
    assert.deepEqual(result.attempts, ['/']);
    assert.equal(result.keepalives, mode === 'closed_post' ? 0 : 1);
    assert.deepEqual(result.requests.slice(0, 3), ['GET /dns-query', 'GET /login', 'POST /']);
    assert.ok(!result.requests.includes('GET /probe'));
    assert.equal(result.savedGateway, '');
  }
});

test('OpenWrt refuses unrelated pages, cross-origin requests, and false success', async () => {
  for (const mode of ['unrelated', 'wrong_title', 'foreign_form', 'reject', 'false_success',
    'post_redirect', 'foreign_redirect', 'gateway_offline']) {
    const result = await fixture(mode);
    assert.equal(result.code, 1);
    assert.equal(result.output, ['unrelated', 'gateway_offline'].includes(mode) ? 'unstable' : 'login_failed');
    if (['unrelated', 'wrong_title', 'foreign_form', 'gateway_offline'].includes(mode)) assert.equal(result.savedGateway, '');
    if (['unrelated', 'wrong_title', 'foreign_form', 'gateway_offline'].includes(mode)) {
      assert.deepEqual(result.attempts, []);
    }
  }
});

test('OpenWrt ignores a keepalive destination on another origin', async () => {
  const result = await fixture('foreign_keepalive');
  assert.equal(result.output, 'online');
  assert.equal(result.keepalives, 0);
});

test('OpenWrt one-shot check never submits credentials', async () => {
  for (const [mode, code, status] of [
    ['http', 1, 'needs_login'], ['online', 0, 'online'], ['direct', 1, 'needs_login'],
  ]) {
    const result = await fixture(mode, 'check');
    assert.equal(result.code, code);
    assert.equal(result.output, status);
    assert.deepEqual(result.attempts, []);
  }
});

test('OpenWrt uses the validated Cloudflare response for connectivity', async t => {
  const online = await fixture('online', 'check');
  assert.equal(online.output, 'online');
  assert.deepEqual(online.requests, ['GET /dns-query']);
  for (const mode of ['doh_bad_json', 'doh_bad_status', 'doh_string_status', 'doh_wrong_type', 'doh_redirect']) {
    await t.test(mode, async () => {
      const result = await fixture(mode, 'check');
      assert.equal(result.code, 1);
      assert.equal(result.output, 'unstable');
      assert.deepEqual(result.requests, ['GET /dns-query', 'GET /probe']);
    });
  }
});

test('OpenWrt reuses the saved gateway across process launches', async () => {
  const result = await fixture('campus_http', 'login', { steps: [
    { operation: 'login' }, { operation: 'gateway' }, { operation: 'login', online: false },
  ] });
  const [learn, show, reuse] = result.steps;
  assert.equal(learn.output, 'online');
  assert.equal(learn.savedGateway, `${result.url}\n`);
  assert.deepEqual(learn.requests, ['GET /dns-query', 'GET /probe', 'GET /login', 'POST /', 'GET /keepalive', 'GET /dns-query']);
  assert.equal(show.output, result.url);
  assert.deepEqual(show.requests, []);
  assert.equal(reuse.output, 'online');
  assert.equal(reuse.savedGateway, learn.savedGateway);
  assert.deepEqual(reuse.requests, ['GET /dns-query', 'GET /login', 'POST /', 'GET /keepalive', 'GET /dns-query']);
  assert.match(result.challengePaths[1], /^\/login\?[0-9a-f]{16}$/);
});

test('OpenWrt discovers a replacement when the saved gateway stops returning a valid form', async () => {
  const result = await fixture('cache_refresh', 'check', { steps: [
    { operation: 'check' }, { operation: 'login', refreshGateway: true }, { operation: 'login', online: false },
  ] });
  const [learn, update, reuse] = result.steps;
  assert.equal(learn.output, 'needs_login');
  assert.equal(learn.savedGateway, `${result.url}\n`);
  assert.equal(update.output, 'online');
  assert.deepEqual(update.requests, ['GET /dns-query', 'GET /login', 'GET /probe', 'GET /login', 'POST /', 'GET /keepalive', 'GET /dns-query']);
  assert.equal(update.savedGateway, learn.savedGateway.replace('127.0.0.1', 'localhost'));
  assert.equal(reuse.savedGateway, update.savedGateway);
  assert.equal(reuse.output, 'online');
  assert.deepEqual(reuse.requests, ['GET /dns-query', 'GET /login', 'POST /', 'GET /keepalive', 'GET /dns-query']);
});

test('OpenWrt keeps the manual gateway pinned when discovery points to another origin', async () => {
  for (const mode of ['pinned_unavailable', 'pinned_redirect']) {
    const result = await fixture(mode, 'login', { savedGateway: '{learnedOrigin}\n', steps: [
      { operation: 'login' }, { operation: 'gateway' }, { operation: 'gateway', manualGateway: '' },
      { operation: 'check' },
    ] });
    const [manual, hidden, shown, automatic] = result.steps;
    assert.equal(manual.code, 1);
    assert.equal(manual.output, 'unstable');
    assert.deepEqual(manual.requests, ['GET /dns-query', 'GET /login', 'GET /probe']);
    assert.equal(hidden.output, '');
    assert.equal(shown.output, result.url.replace('127.0.0.1', 'localhost'));
    assert.equal(automatic.savedGateway, `${shown.output}\n`);
    assert.equal(automatic.output, 'needs_login');
    assert.deepEqual(automatic.requests, ['GET /dns-query', 'GET /login']);
  }
});

test('OpenWrt concurrent checks publish a complete local gateway file', async () => {
  const result = await fixture('http', 'check', { steps: [
    { operation: 'check', count: 2 }, { operation: 'gateway' },
  ] });
  assert.equal(result.steps[0].output, 'needs_login');
  assert.equal(result.steps[0].savedGateway, `${result.url}\n`);
  assert.equal(result.output, result.url);
  assert.deepEqual(result.attempts, []);
});

test('OpenWrt ignores a cached value containing a login path or token', async () => {
  const result = await fixture('campus_http', 'check', { savedGateway: '{origin}/login?url-token\n' });
  assert.deepEqual(result.requests, ['GET /dns-query', 'GET /probe', 'GET /login']);
  assert.equal(result.output, 'needs_login');
  assert.equal(result.savedGateway, `${result.url}\n`);
});

test('OpenWrt renews on schedule and recovers when the monitored connection drops', async () => {
  const result = await fixture('monitor', 'run', { interval: '17', stop: '94' });
  assert.equal(result.code, 0);
  assert.equal(result.output, 'online\nrenewed');
  assert.deepEqual(result.clockAtLogin, [60, 77]);
  assert.deepEqual(result.sleepDelays, [17, 17, 17, 9, 17, 17]);
  assert.equal(result.keepalives, 2);
  assert.notEqual(result.challengePaths[0], result.challengePaths[1]);
});

test('OpenWrt monitoring uses a learned gateway once connectivity fails', async () => {
  const result = await fixture('learned_monitor', 'run', { interval: '60', stop: '120', steps: [
    { operation: 'check' }, { operation: 'run', online: true },
  ] });
  assert.equal(result.steps[0].savedGateway, `${result.url}\n`);
  assert.equal(result.output, 'online');
  assert.deepEqual(result.clockAtLogin, [120]);
  assert.deepEqual(result.requests, ['GET /dns-query', 'GET /dns-query', 'GET /dns-query', 'GET /login', 'POST /', 'GET /keepalive', 'GET /dns-query']);
  assert.deepEqual(result.attempts, ['/']);
  assert.equal(result.keepalives, 1);
});

test('OpenWrt background monitoring reconnects through a discovered gateway', async () => {
  const result = await fixture('stale_js', 'run', { stop: '10' });
  assert.equal(result.code, 0);
  assert.equal(result.output, 'online');
  assert.deepEqual(result.clockAtLogin, [5]);
  assert.equal(result.keepalives, 1);
});

test('OpenWrt reports an unconfirmed online renewal and leaves a disabled renewal idle', async () => {
  const unconfirmed = await fixture('unconfirmed', 'run', { interval: '60', stop: '60' });
  assert.equal(unconfirmed.code, 0);
  assert.equal(unconfirmed.output, 'online\nrenewal_unconfirmed');
  assert.deepEqual(unconfirmed.clockAtLogin, [60]);
  const disabled = await fixture('disabled', 'run', { interval: '120', renewal: '0', stop: '120' });
  assert.equal(disabled.code, 0);
  assert.equal(disabled.output, 'online');
  assert.deepEqual(disabled.attempts, []);
});

test('OpenWrt keeps its check interval while offline and spaces out rejected logins', async () => {
  const offline = await fixture('unrelated', 'run', { interval: '17', stop: '50' });
  assert.equal(offline.output, 'unstable');
  assert.deepEqual(offline.sleepDelays, [17, 17, 17]);
  assert.deepEqual(offline.attempts, []);
  // Each rejected login also waits one second twice to verify connectivity.
  const rejected = await fixture('reject', 'run', { stop: '90' });
  assert.equal(rejected.output, 'login_failed');
  assert.deepEqual(rejected.sleepDelays, [1, 1, 30, 1, 1, 60]);
  assert.deepEqual(rejected.clockAtLogin, [0, 32, 94]);
});
