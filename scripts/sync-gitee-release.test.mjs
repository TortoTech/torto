import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createArtifactSource, createAssetDownloader, artifactName } from './sync-gitee-release.mjs';
import { isBetaTag, mirrorRelease, requiredAssets, validateRelease, verifyAsset, planAssets, syncRelease, updateManifest, request, uploadAttachment, uploadTimeoutSeconds } from './sync-gitee-release.mjs';
import { gitPushDiagnostics } from './sync-gitee-release.mjs';
import { macosUpdateManifest, androidUpdateManifest } from './sync-gitee-release.mjs';
import { cleanupAttachments, listPages, retentionWindow } from './sync-gitee-release.mjs';

test('git push errors distinguish transport, permission and timeout failures without printing secrets', () => {
  const details = gitPushDiagnostics({status:128, stderr:Buffer.from('error: RPC failed; HTTP 502 curl 92 HTTP/2 stream 3 was not closed cleanly\nfatal: the remote end hung up unexpectedly\nsecret-token https://user:secret-token@example.test/private')});
  for (const expected of ['exit=128', 'http=502', 'curl=92', 'http2-failure', 'rpc-failed', 'remote-disconnected']) assert.ok(details.includes(expected));
  for (const secret of ['secret-token', 'example.test', 'user:']) assert.ok(!details.includes(secret));
  assert.ok(gitPushDiagnostics({status:128,stderr:'fatal: Authentication failed'}).includes('authentication-failed'));
  assert.ok(gitPushDiagnostics({status:128,stderr:'remote: permission denied'}).includes('permission-denied'));
  assert.ok(gitPushDiagnostics({signal:'SIGTERM',code:'ETIMEDOUT',stderr:''}).includes('code=ETIMEDOUT'));
});

const bytes = Buffer.from('installer fixture');
const digest = `sha256:${createHash('sha256').update(bytes).digest('hex')}`;
const release = () => ({
  tag_name: 'v0.7.0', name: 'Torto 0.7.0', body: 'Updated notes', draft: false, prerelease: false,
  assets: requiredAssets('v0.7.0').map(name => ({ name, size: bytes.length, digest,
    browser_download_url: `https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}` })),
});

test('Linux builds and checksums stay on GitHub even across mirror retries', async () => {
  const source = release();
  const other = 'Torto-0.7.0-notes.txt';
  const add = name => source.assets.push({...source.assets[0], name,
    browser_download_url: `https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}`});
  add(other);
  const expected = source.assets.map(a => a.name);
  for (const arch of ['amd64', 'arm64']) {
    for (const suffix of ['AppImage', 'flatpak', 'rpm', 'deb', 'tar.gz', 'sha256']) {
      add(`Torto-0.7.0-linux-${arch}.${suffix}`);
    }
  }
  assert.deepEqual(mirrorRelease(source).assets.map(a => a.name), expected);
  assert.deepEqual(mirrorRelease({assets: [{name: 'Torto-0.12.0-beta.1-linux-arm64.sha256'}]}).assets, []);
  const files = [];
  const api = async (method, _path, data) => {
    if (method === 'GET') return {id: 1};
    if (method === 'LIST') return [...files];
    if (method === 'UPLOAD') files.push(data.asset);
    else assert.equal(method, 'PATCH');
  };
  const download = async asset => {
    assert.doesNotMatch(asset.name, /-linux-/);
    return asset.name === 'torto-update.json' ? updateManifest(source).bytes : bytes;
  };
  await syncRelease(source, api, download);
  await syncRelease(source, api, download);
  assert.deepEqual(files.map(a => a.name).sort(), [...expected, 'torto-update.json'].sort());
  assert.equal(source.assets.length, expected.length + 12);
});

function addAndroidAssets(source) {
  for (const abi of ['arm64-v8a', 'x86_64']) {
    for (const suffix of ['.apk', '.apk.sha256']) {
      const name = `Torto-0.7.0-android-${abi}${suffix}`;
      source.assets.push({...source.assets[0], name,
        browser_download_url:`https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}`});
    }
  }
}

test('Android mirrors require both ABI sets and bind distinct manifests to matching APKs', () => {
  const source = release();
  assert.deepEqual(validateRelease(source), []); // historical desktop releases
  addAndroidAssets(source);
  const all = [...source.assets];
  source.assets.pop();
  assert.deepEqual(validateRelease(source), ['Torto-0.7.0-android-x86_64.apk.sha256']);
  source.assets = all;
  assert.deepEqual(validateRelease(source), []);
  for (const abi of ['arm64-v8a', 'x86_64']) {
    const result = androidUpdateManifest(source, abi);
    const name = `Torto-0.7.0-android-${abi}.apk`;
    assert.equal(result.asset.name, abi === 'arm64-v8a' ? 'torto-android-update.json' : 'torto-android-x86_64-update.json');
    assert.deepEqual(JSON.parse(result.bytes), {version:'0.7.0', tag:'v0.7.0',
      asset:{name, size:bytes.length, sha256:digest.replace('sha256:', '')}});
    verifyAsset(result.asset, result.bytes);
    assert.equal(artifactName({name}), `Torto-0.7.0-android-${abi}`);
    assert.equal(artifactName({name:name+'.sha256'}), `Torto-0.7.0-android-${abi}`);
  }
  assert.throws(() => androidUpdateManifest(source, 'armeabi-v7a'));
  source.assets.find(a => a.name.endsWith('-x86_64.apk')).digest = null;
  assert.throws(() => androidUpdateManifest(source, 'x86_64'));
});

test('Android completion markers follow all remote attachment checks and resume safely', async () => {
  const source = release();
  addAndroidAssets(source);
  const payloads = new Map(source.assets.map(a => [a.name, bytes]));
  const files = [], verified = new Set();
  let corrupt = true;
  const api = async (method, _suffix, data) => {
    if (method === 'GET') return {id:1};
    if (method === 'LIST') return [...files];
    if (method === 'UPLOAD') {
      if (data.asset.name.startsWith('torto-')) assert.equal(verified.size, source.assets.length);
      files.push(data.asset); payloads.set(data.asset.name, data.bytes); return {};
    }
    if (method === 'PATCH') return {};
    throw new Error(`Unexpected operation ${method}`);
  };
  const download = async asset => {
    if (asset.browser_download_url.startsWith('https://gitee.com/') && !asset.name.startsWith('torto-')) {
      if (corrupt && asset.name.endsWith('-x86_64.apk')) return Buffer.alloc(bytes.length);
      verified.add(asset.name);
    }
    return payloads.get(asset.name);
  };
  await assert.rejects(syncRelease(source, api, download), /verification failed/);
  assert.ok(!files.some(a => a.name.startsWith('torto-')));
  corrupt = false;
  await syncRelease(source, api, download);
  await syncRelease(source, api, download);
  assert.equal(files.length, source.assets.length + 3);
  for (const abi of ['arm64-v8a', 'x86_64']) {
    const marker = androidUpdateManifest(source, abi);
    assert.deepEqual(payloads.get(marker.asset.name), marker.bytes);
  }
});

// Golden signature authenticates only the inert string "installer fixture" for
// an old version, never an installable bundle. No private key is needed in tests.
const macSignature = {version:'0.7.0', name:'Torto-0.7.0-macos-arm64.zip', size:17,
  sha256:'b97d800ba8d0420dc6a0342045a15a97d785bd61d4cf9902d0c334ba32ec188b',
  signature:'MBuJ82GTbhIxqMGGBGjjrctJQfjel5jdgKPe4d/QV8XQxzgbArO0X9I5T/a6u4ykClwgz6FSD3WdVODnYoG2CQ=='};

test('portable Windows releases have a distinct verified mirror manifest and reuse the Windows artifact', () => {
  const r = release();
  const name = 'Torto-0.7.0-windows-x86_64-portable.zip';
  const portable = {...r.assets[0], name, browser_download_url:`https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}`};
  r.assets.push(portable);
  assert.deepEqual(validateRelease(r), [name + '.sha256']);
  r.assets.push({...portable, name:name+'.sha256', browser_download_url:portable.browser_download_url+'.sha256'});
  assert.deepEqual(validateRelease(r), []);
  const marker = updateManifest(r, true);
  assert.equal(marker.asset.name, 'torto-windows-portable-update.json');
  assert.deepEqual(JSON.parse(marker.bytes).asset, {name, size:bytes.length, sha256:digest.replace('sha256:','')});
  assert.equal(artifactName(portable), 'Torto-0.7.0-windows-x86_64');
  assert.equal(artifactName({name:name+'.sha256'}), 'Torto-0.7.0-windows-x86_64');
  assert.equal(updateManifest(r).asset.name, 'torto-update.json');
});

test('macOS mirror manifests bind the pinned publisher signature to the matching ZIP', () => {
  const r = release();
  r.assets.push({...r.assets[0], name:macSignature.name});
  const result = macosUpdateManifest(r, 'arm64', macSignature);
  assert.equal(result.asset.name, 'torto-macos-arm64-update.json');
  assert.deepEqual(JSON.parse(result.bytes).macos_signature, macSignature);
  assert.equal(artifactName({name:macSignature.name + '.sig.json'}), 'Torto-0.7.0-macos-arm64');
  for (const field of ['signature', 'sha256', 'name', 'version', 'size']) {
    const invalid = {...macSignature, [field]:field === 'size' ? 18 : 'invalid'};
    assert.throws(() => macosUpdateManifest(r, 'arm64', invalid));
  }
  assert.throws(() => macosUpdateManifest(r, 'x86_64', macSignature));
  assert.equal(validateRelease(r).length, 5); // both ZIP sets must complete first
  for (const arch of ['arm64','x86_64']) {
    for (const suffix of ['.zip','.zip.sha256','.zip.sig.json']) {
      const name = `Torto-0.7.0-macos-${arch}${suffix}`;
      if (!r.assets.some(a => a.name === name)) r.assets.push({...r.assets[0], name,
        browser_download_url:`https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}`});
    }
  }
  assert.deepEqual(validateRelease(r), []);
});

function temporary(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'torto-source-test-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  return directory;
}

test('verified Release downloads survive upload retries while remote verification bypasses source cache', async t => {
  const asset = release().assets[0];
  const calls = [];
  const download = createAssetDownloader(temporary(t), {
    download: async item => { calls.push(item.browser_download_url); return bytes; }, log: () => {},
  });
  assert.deepEqual(await download(asset), bytes);
  assert.deepEqual(await download(asset), bytes);
  const remote = { ...asset, browser_download_url: 'https://gitee.com/remote.msi' };
  await download(remote);
  await download(remote);
  assert.deepEqual(calls, [asset.browser_download_url, remote.browser_download_url, remote.browser_download_url]);
  assert.deepEqual(download.audit(), [{ name: asset.name, requests: 1, verified: 1, reused: 1, source: 'GitHub Release' }]);
});

test('corrupt downloads are never cached and failed requests remain in accounting', async t => {
  let attempt = 0;
  const download = createAssetDownloader(temporary(t), {
    download: async () => { attempt++; return attempt === 1 ? Buffer.alloc(bytes.length) : bytes; }, log: () => {},
  });
  await assert.rejects(download(release().assets[0]), /verification failed/);
  await download(release().assets[0]);
  assert.equal(attempt, 2);
  assert.equal(download.audit()[0].requests, 2);
  assert.equal(download.audit()[0].verified, 1);
});

test('local build files avoid Release downloads and stale local files fall back to Actions', async t => {
  const directory = temporary(t);
  const local = path.join(directory, 'dist');
  fs.mkdirSync(local);
  const assets = release().assets;
  fs.writeFileSync(path.join(local, assets[0].name), bytes);
  fs.writeFileSync(path.join(local, assets[1].name), Buffer.alloc(bytes.length));
  let artifactCalls = 0;
  const download = createAssetDownloader(path.join(directory, 'cache'), {
    artifactDirectory: local,
    artifactSource: async () => { artifactCalls++; return bytes; },
    download: async () => { throw new Error('Release download must not happen'); }, log: () => {},
  });
  await download(assets[0]);
  await download(assets[1]);
  assert.equal(artifactCalls, 1);
  assert.deepEqual(download.audit().map(row => row.source), ['local build', 'Actions artifact']);
  assert.ok(download.audit().every(row => row.requests === 0));
});

test('Actions selection rejects stale rebuilds, skips expired artifacts and extracts a group only once', async t => {
  const assets = release().assets.slice(1, 3);
  const name = artifactName(assets[0]);
  assert.equal(name, 'Torto-0.7.0-macos-arm64');
  assert.equal(artifactName(release().assets[0]), 'Torto-0.7.0-windows-x86_64');
  let lists = 0;
  const extracted = [];
  const source = createArtifactSource(temporary(t), 'test-token', {
    list: async () => { lists++; return { artifacts: [
      { id: 3, name, expired: true, workflow_run: { id: 30 } },
      { id: 2, name, expired: false, workflow_run: { id: 20 } },
      { id: 1, name, expired: false, workflow_run: { id: 10 } },
    ] }; },
    extract: async (artifact, destination) => {
      extracted.push(artifact.id);
      fs.mkdirSync(destination, { recursive: true });
      for (const asset of assets) fs.writeFileSync(path.join(destination, asset.name), artifact.id === 2 ? Buffer.alloc(bytes.length) : bytes);
    }, log: () => {},
  });
  assert.deepEqual(await source(assets[0]), bytes);
  assert.deepEqual(await source(assets[1]), bytes);
  assert.equal(lists, 1);
  assert.deepEqual(extracted, [2, 1]);
});

test('Gitee timeouts cover slow APK transfers and stay bounded for each attempt', () => {
  assert.equal(uploadTimeoutSeconds(512), 3600);
  assert.equal(uploadTimeoutSeconds(40 * 1024 * 1024), 5120);
  const apkBytes = 60_742_936;
  assert.ok(uploadTimeoutSeconds(apkBytes) > apkBytes / 11_778);
  assert.equal(uploadTimeoutSeconds(apkBytes), 7200);
  assert.equal(uploadTimeoutSeconds(512 * 1024 * 1024), 7200);
});

test('curl uploads authenticated multipart bytes, reports metrics and redacts HTTP errors', async () => {
  let status = 200;
  const asset = { ...release().assets[0], name: 'installer with spaces.msi' };
  const server = createServer(async (req, res) => {
    assert.equal(req.headers.authorization, undefined);
    assert.match(req.headers['content-type'], /^multipart\/form-data; boundary=/);
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const body = Buffer.concat(chunks).toString();
    assert.match(body, /filename="installer with spaces.msi"/);
    assert.match(body, /name="access_token"\r\n\r\nsecret-token/);
    assert.ok(body.includes(bytes.toString()));
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(status === 200 ? '{"id":123}' : 'secret-token private response');
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const logs = [];
  const url = `http://127.0.0.1:${server.address().port}/upload`;
  try {
    assert.deepEqual(await uploadAttachment(url, 'secret-token', { asset, bytes }, { log: line => logs.push(line) }), { id: 123 });
    assert.ok(logs.some(line => /http_code=200; size_upload=\d+; speed_upload=/.test(line)));
    status = 401;
    await assert.rejects(uploadAttachment(url, 'secret-token', { asset, bytes }, { log: line => logs.push(line) }), error => {
      assert.match(error.message, /http_code=401/);
      assert.doesNotMatch(error.message, /secret-token|private response/);
      return true;
    });
    assert.doesNotMatch(logs.join('\n'), /secret-token|Authorization|private response/);
  } finally { await new Promise(resolve => server.close(resolve)); }
});

test('uses Gitee Bearer authentication and retains GitHub token authentication', async () => {
  const originalFetch = globalThis.fetch;
  const authorization = [];
  globalThis.fetch = async (_url, options) => {
    authorization.push(options.headers.Authorization);
    return { ok: true, status: 200, json: async () => ({}) };
  };
  try {
    await request('https://gitee.com/api/v5/user', { token: 'fixture-token' });
    await request('https://api.github.com/user', { token: 'fixture-token' });
    assert.deepEqual(authorization, ['Bearer fixture-token', 'token fixture-token']);
  } finally { globalThis.fetch = originalFetch; }
});

test('curl timeout reports actual bytes sent when the server withholds its response', async () => {
  let received = 0;
  const server = createServer(async req => {
    for await (const chunk of req) received += chunk.length;
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  try {
    await assert.rejects(uploadAttachment(`http://127.0.0.1:${server.address().port}/upload`, 'secret-token',
      { asset: release().assets[0], bytes }, { timeoutSeconds: 0.3, log: () => {} }), error => {
      assert.match(error.message, /curl_exit=28/);
      assert.match(error.message, /http_code=000/);
      assert.ok(Number(/size_upload=(\d+)/.exec(error.message)[1]) >= bytes.length);
      return true;
    });
    assert.ok(received >= bytes.length);
  } finally { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
});

test('reports nested transport failures without leaking credentials or arbitrary messages', async () => {
  const originalFetch = globalThis.fetch;
  const cause = Object.assign(new Error('secret-token in transport message'), {
    code: 'UND_ERR_HEADERS_TIMEOUT', headers: { Authorization: 'secret-token' },
  });
  cause.cause = cause; // Cycles must not break diagnostic reporting.
  globalThis.fetch = async () => { throw new TypeError('secret-token', { cause }); };
  try {
    await assert.rejects(request('https://example.com/upload?access_token=secret-token', {
      token: 'secret-token', method: 'POST', form: new FormData(),
    }), error => {
      assert.match(error.message, /phase=waiting-for-response-headers/);
      assert.match(error.message, /elapsed_ms=\d+; timeout_ms=3600000/);
      assert.match(error.message, /UND_ERR_HEADERS_TIMEOUT/);
      assert.doesNotMatch(error.message, /secret-token|access_token|Authorization/);
      return true;
    });
  } finally { globalThis.fetch = originalFetch; }
});

test('distinguishes response body failures and aggregate connection errors', async () => {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async () => ({
    status: 200, ok: true,
    json: async () => { throw Object.assign(new Error('private response'), { code: 'UND_ERR_BODY_TIMEOUT' }); },
  });
  try {
    await assert.rejects(request('https://example.com/api'), /HTTP 200; phase=reading-response-body;.*UND_ERR_BODY_TIMEOUT/);
    globalThis.fetch = async () => {
      throw new TypeError('private URL', { cause: new AggregateError([
        Object.assign(new Error('private address'), { code: 'ECONNREFUSED' }),
        Object.assign(new Error('private address'), { code: 'ENETUNREACH' }),
      ]) });
    };
    await assert.rejects(request('https://example.com/api'), error => {
      assert.match(error.message, /ECONNREFUSED/);
      assert.match(error.message, /ENETUNREACH/);
      assert.doesNotMatch(error.message, /private/);
      return true;
    });
  } finally { globalThis.fetch = originalFetch; }
});

test('does not mirror incomplete multi-platform releases', () => {
  const source = release();
  assert.deepEqual(validateRelease(source), []);
  source.assets.pop();
  assert.equal(validateRelease(source).length, 1);
  assert.throws(() => validateRelease({ ...release(), draft: true }));
});

test('beta builds skip all mirror operations, including tag aliases and attachment cleanup', async () => {
  const unexpected = () => assert.fail('beta sync must not access assets or Gitee');
  for (const tag_name of ['v0.12.0-beta.3', '0.13.0-beta.1', 'v1.0.0-beta.49']) {
    assert.equal(isBetaTag(tag_name), true);
    await syncRelease({tag_name, prerelease: true}, unexpected, unexpected, [{}]);
  }
  for (const tag of ['v0.12.0', 'v0.12.0-rc.1', 'latest']) assert.equal(isBetaTag(tag), false);
});

test('prereleases require the full platform set and retain their artifact versions', () => {
  const tag = 'v0.11.0-beta.2';
  const version = tag.slice(1);
  const source = { ...release(), tag_name: tag, name: tag, prerelease: true,
    assets: requiredAssets(tag).map(name => ({name, size: bytes.length, digest,
      browser_download_url: `https://github.com/TortoTech/torto/releases/download/${tag}/${name}`})) };
  assert.equal(validateRelease(source).length, 12);
  assert.throws(() => validateRelease({...source, prerelease: false}));
  assert.throws(() => validateRelease({...source, draft: true}));
  for (const name of validateRelease(source)) source.assets.push({name, size: bytes.length, digest,
    browser_download_url: `https://github.com/TortoTech/torto/releases/download/${tag}/${name}`});
  assert.deepEqual(validateRelease(source), []);
  assert.equal(JSON.parse(updateManifest(source).bytes).version, version);
  assert.equal(artifactName({name: `Torto-${version}-macos-arm64.zip.sig.json`}), `Torto-${version}-macos-arm64`);
  assert.equal(artifactName({name: `Torto-${version}-android-arm64-v8a.apk`}), `Torto-${version}-android-arm64-v8a`);
  assert.equal(artifactName({name: `Torto-${version}-x86_64.msi`}), `Torto-${version}-windows-x86_64`);
});

test('rejects unverified metadata and unsafe URLs or names', () => {
  for (const change of [{ digest: null }, { size: 0 }, { name: '../escape.msi' },
    { browser_download_url: 'https://example.com/installer' }]) {
    const source = release();
    source.assets.push({ ...source.assets[0], ...change });
    assert.throws(() => validateRelease(source));
  }
  assert.throws(() => requiredAssets('--option'));
});

test('rejects same-size corrupted downloads and attachment conflicts', () => {
  const asset = release().assets[0];
  verifyAsset(asset, bytes);
  assert.throws(() => verifyAsset(asset, Buffer.alloc(bytes.length)));
  assert.throws(() => planAssets([asset], [{ name: asset.name, size: 1 }]));
  assert.throws(() => planAssets([asset], [asset, asset]));
});

test('resumes partial uploads without duplicate files and propagates edited notes', async () => {
  const source = release();
  const files = [];
  let target = null, fail = true, patches = 0, creates = 0;
  const api = async (method, suffix, data) => {
    if (method === 'GET') return target;
    if (method === 'POST') { creates++; target = { id: 123 }; return target; }
    if (method === 'LIST') return [...files];
    if (method === 'UPLOAD') {
      files.push({ name: data.asset.name, size: data.asset.size });
      // Simulate a lost upload response: server accepted the file before disconnecting.
      if (fail) { fail = false; throw new Error('Disconnected'); }
      return {};
    }
    if (method === 'PATCH') { assert.equal(data.body, 'Updated notes'); patches++; return target; }
    throw new Error(`Unexpected operation ${method} ${suffix}`);
  };
  const download = async asset => asset.name === 'torto-update.json' ? updateManifest(source).bytes : bytes;
  await assert.rejects(syncRelease(source, api, download));
  assert.equal(patches, 0);
  await syncRelease(source, api, download);
  await syncRelease(source, api, download);
  assert.equal(creates, 1);
  assert.equal(files.length, source.assets.length + 1);
  assert.equal(patches, 2);
});

test('does not mark a mirror verified when remote content is corrupt', async () => {
  const source = release();
  const api = async method => {
    if (method === 'GET') return { id: 1 };
    if (method === 'LIST') return source.assets;
    throw new Error('Must not update notes on failed verification');
  };
  await assert.rejects(syncRelease(source, api, async () => Buffer.alloc(bytes.length)), /verification failed/);
});

test('macOS completion markers follow remote verification and resume without duplicate uploads', async () => {
  const source = release(), payloads = new Map(source.assets.map(a => [a.name, bytes]));
  for (const arch of ['arm64', 'x86_64']) {
    const sig = {...macSignature, name:`Torto-0.7.0-macos-${arch}.zip`};
    if (arch === 'x86_64') sig.signature = 'iRv52/c5Igt1yPooZXTLoFuZIHE1FhndvnNKSUb/8iiUbF1hDDcNfYHb14/B1bwnYzTnITAHfNDIuE13WUWnDg==';
    for (const [name, content] of [[sig.name, bytes], [sig.name + '.sha256', bytes], [sig.name + '.sig.json', Buffer.from(JSON.stringify(sig))]]) {
      payloads.set(name, content);
      source.assets.push({name, size:content.length, digest:`sha256:${createHash('sha256').update(content).digest('hex')}`,
        browser_download_url:`https://github.com/TortoTech/torto/releases/download/v0.7.0/${name}`});
    }
  }
  assert.deepEqual(validateRelease(source), []);
  const files = [], verified = new Set();
  const api = async (method, _suffix, data) => {
    if (method === 'GET') return {id:1};
    if (method === 'LIST') return [...files];
    if (method === 'UPLOAD') {
      if (data.asset.name.startsWith('torto-')) assert.equal(verified.size, source.assets.length);
      files.push(data.asset); payloads.set(data.asset.name, data.bytes); return {};
    }
    if (method === 'PATCH') return {};
    throw new Error(`Unexpected operation ${method}`);
  };
  const download = async asset => {
    if (asset.browser_download_url.startsWith('https://gitee.com/') && !asset.name.startsWith('torto-')) verified.add(asset.name);
    return payloads.get(asset.name);
  };
  await syncRelease(source, api, download);
  await syncRelease(source, api, download);
  assert.equal(files.length, source.assets.length + 3);
  for (const arch of ['arm64','x86_64']) {
    const marker = JSON.parse(payloads.get(`torto-macos-${arch}-update.json`));
    assert.equal(marker.macos_signature.name, `Torto-0.7.0-macos-${arch}.zip`);
  }
});

function history() {
  const source = ['v0.7.0', 'v0.8.0', 'v0.9.0-beta.1', 'v0.9.0-rc.1', 'v0.9.0'].map((tag_name, i) => ({
    id: i + 1, tag_name, published_at: `2026-10-0${i + 1}T01:00:00Z`, draft: false,
    prerelease: tag_name.includes('-'), assets: release().assets,
  }));
  const mirrors = source.slice(0, 4).map(r => ({
    id: r.id + 10, tag_name: r.tag_name,
    assets: [{ browser_download_url: `https://gitee.com/TortoTech/torto/releases/download/${r.tag_name}/torto-update.json` }],
  }));
  return { source, mirrors };
}

test('unmirrored betas do not displace older Gitee downloads', () => {
  const { source, mirrors } = history();
  const withoutBeta = mirrors.filter(m => !isBetaTag(m.tag_name));
  const plan = retentionWindow(source, withoutBeta, 'v0.9.0', 3);
  assert.deepEqual(plan.retained, ['v0.9.0', 'v0.9.0-rc.1', 'v0.8.0']);
  assert.deepEqual(plan.expired.map(r => r.target.id), [11]);
});

test('retention still accounts for historical beta mirrors in publication order', () => {
  const { source, mirrors } = history();
  const incoming = source.at(-1).tag_name;
  const plan = retentionWindow(source.reverse(), mirrors.reverse(), incoming, 3);
  assert.deepEqual(plan.retained, ['v0.9.0', 'v0.9.0-rc.1', 'v0.9.0-beta.1']);
  assert.deepEqual(plan.expired.map(r => r.target.id), [11, 12]);
  const old = retentionWindow(source, mirrors, 'v0.7.0', 3);
  assert.deepEqual(old.retained, ['v0.9.0-rc.1', 'v0.9.0-beta.1', 'v0.8.0']);
  assert.throws(() => retentionWindow(source, mirrors, incoming, 0), /retention count/);
  assert.throws(() => retentionWindow(source, mirrors, 'v0.1.0', 3), /Inconsistent/);
  assert.throws(() => retentionWindow(source, [...mirrors, mirrors[0]], incoming, 3), /Duplicate/);
});

test('drafts, unknown tags and generated source archives never become deletion targets', () => {
  const { source, mirrors } = history();
  source[0].draft = true;
  mirrors[1].assets = [{ browser_download_url: 'https://gitee.com/TortoTech/torto/archive/refs/tags/v0.8.0.zip' }];
  mirrors.push({ ...mirrors[0], id: 900, tag_name: 'v0.1.0' });
  assert.deepEqual(retentionWindow(source, mirrors, 'v0.9.0', 2).expired.map(r => r.target.id), [13]);
});

test('release and attachment pagination rejects repeated pages and unsafe IDs', async () => {
  const rows = Array.from({length: 100}, (_, i) => ({id: i + 1}));
  const result = await listPages(async page => page === 1 ? rows : [{ id: 101 }]);
  assert.equal(result.length, 101);
  await assert.rejects(listPages(async () => rows), /repeated/);
  await assert.rejects(listPages(async () => [{id: '../tags'}]), /Invalid/);
});

test('preview and retries preserve unrelated files, delete markers first and resume after lost responses', async () => {
  const { source, mirrors } = history();
  const expired = retentionWindow(source, mirrors, 'v0.8.0', 3).expired;
  const msi = source[0].assets[0];
  let files = [
    { ...msi, id: 1 }, { name: 'torto-update.json', size: 170, id: 2 },
    { name: 'README.txt', size: 10, id: 3 },
    { ...source[0].assets[1], size: 1234, id: 4 },
    { name: 'Torto-0.7.0-android-x86_64.apk', size: 1234, id: 5 },
    { name: 'Torto-0.8.0-x86_64.msi', size: 100, id: 6 },
  ];
  const removed = [];
  const api = async (method, path) => {
    if (method === 'LIST') {
      assert.equal(path, '/releases/11/attach_files');
      return files;
    }
    assert.equal(method, 'DELETE');
    assert.match(path, /^\/releases\/11\/attach_files\/[12]$/);
    const id = Number(path.split('/').pop());
    removed.push(id);
    files = files.filter(file => file.id !== id);
    if (id === 2) throw new Error('Response lost');
  };
  const logs = [];
  const clean = preview => cleanupAttachments(expired, api, preview, line => logs.push(line));
  await clean(true);
  assert.deepEqual(removed, []);
  assert.ok(logs.some(l => l.includes('Would remove v0.7.0/torto-update.json')));
  await assert.rejects(clean(false), /Response lost/);
  await clean(false);
  await clean(false);
  assert.deepEqual(removed, [2, 1]);
  assert.deepEqual(files.map(f => f.id), [3, 4, 5, 6]);
});

test('a 204 deletion succeeds without parsing an empty JSON body and a 403 fails closed', async t => {
  let status = 204;
  t.mock.method(globalThis, 'fetch', async (_, options) => {
    assert.equal(options.method, 'DELETE');
    assert.equal(options.headers.Authorization, 'Bearer test-token');
    return new Response(null, {status});
  });
  const remove = () => request('https://gitee.com/api/v5/repos/TortoTech/torto/releases/11/attach_files/1',
    {method: 'DELETE', token: 'test-token'});
  assert.equal(await remove(), null);
  status = 403;
  await assert.rejects(remove(), /HTTP 403/);
});

test('the incoming release and old mirror survive conflicting IDs or invalid new installers', async () => {
  const { source, mirrors } = history();
  const incoming = release();
  const expired = [{source: source[1], target: mirrors[1]}];
  const api = async (method, path) => {
    if (method === 'GET') return { id: 11 };
    if (method === 'LIST' && path === '/releases/11/attach_files') return [];
    throw new Error('Unexpected cleanup or upload');
  };
  await assert.rejects(syncRelease(incoming, api, async () => Buffer.alloc(0), expired), /verification failed/);
  expired[0].target.id = 11;
  await assert.rejects(syncRelease(incoming, api, async () => bytes, expired), /Refusing to clean/);
});

test('sync stages all new inputs before cleanup and verifies removals before uploading', async () => {
  const incoming = release();
  const expired = [{
    source: { tag_name: 'v0.6.0', assets: [] },
    target: { id: 6, tag_name: 'v0.6.0' },
  }];
  const staged = new Set();
  const uploads = [];
  let old = [{id: 21, name: 'torto-update.json', size: 170}];
  let checked = false;
  const api = async (method, path, data) => {
    if (method === 'GET') return { id: 7 };
    if (method === 'LIST' && path === '/releases/6/attach_files') {
      if (!old.length) checked = true;
      return old;
    }
    if (method === 'DELETE') {
      assert.equal(path, '/releases/6/attach_files/21');
      assert.equal(staged.size, incoming.assets.length);
      old = [];
      return null;
    }
    if (method === 'LIST') return [...uploads];
    if (method === 'UPLOAD') {
      assert.ok(checked);
      assert.equal(path, '/releases/7/attach_files');
      uploads.push(data.asset);
      return {};
    }
    assert.equal(method, 'PATCH');
  };
  await syncRelease(incoming, api, async asset => {
    if (!uploads.length) staged.add(asset.name);
    return asset.name === 'torto-update.json' ? updateManifest(incoming).bytes : bytes;
  }, expired);
  assert.equal(uploads.length, incoming.assets.length + 1);
  assert.equal(uploads.at(-1).name, 'torto-update.json');
});
