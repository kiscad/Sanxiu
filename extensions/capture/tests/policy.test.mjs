import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { platform, safeURL, sensitive, imageSource } from '../src/policy.js';
import { dimensions } from '../src/media.js';
import { png } from '../../../tests/fixtures/capture/browser/articles.mjs';

test('Fixture set fixed before holdout replay', async () => {
  const bytes = await readFile('../../tests/fixtures/capture/browser/articles.mjs');
  assert.equal(
    createHash('sha256').update(bytes).digest('hex'),
    '46ade24f5aae04d1ac4a4b9c0066a4c36df6d4871533e16806c2b3b1c21ec8e7',
  );
});
test('No standing website, cookie, clipboard or network permission', async () => {
  const keys = new Set();
  for (const profile of ['dev', 'daily']) {
    const m = JSON.parse(await readFile('build/' + profile + '/manifest.json'));
    assert.equal(m.manifest_version, 3);
    assert.deepEqual(m.permissions.sort(), [
      'activeTab',
      'contextMenus',
      'nativeMessaging',
      'scripting',
      'storage',
    ]);
    assert.equal(m.host_permissions, undefined);
    assert.equal(m.content_scripts, undefined);
    keys.add(m.key);
  }
  assert.equal(keys.size, 2);
});
test('Restricted domains use exact host boundaries', () => {
  for (const host of ['X.COM.', 'M.twitter.com', 't.co', 'twitter.com']) assert.equal(platform(host), 'x');
  for (const host of ['weibo.cn', 'm.weibo.com', 't.cn']) assert.equal(platform(host), 'weibo');
  assert.equal(platform('newsletter.substack.com'), 'substack');
  assert.equal(platform('notsubstack.com'), 'web');
});
test('Unsafe documents, private fields and sensitive links are rejected', () => {
  for (const value of [
    'javascript:void(0)',
    'chrome://settings',
    'file:///tmp/a',
    'writer-local://notes/1',
    'https://us:pw@site.org/',
    'https://site.org/?access_token=1',
    'https://site.org/#id_token=2',
    'https://site.org/?%74oken=1',
    'https://site.org/unsubscribe/me',
    'https://site.org/?signature=1',
  ])
    assert.equal(safeURL(value), '', value);
  assert.equal(safeURL('https://site.org/docs?v=2#hello'), 'https://site.org/docs?v=2#hello');
  assert(sensitive('cookie: private'));
});
test('Images have separate permission and format checks', () => {
  const base = 'https://a.example.org/docs/';
  assert.equal(imageSource('fig.png', base), base + 'fig.png');
  for (const url of [
    'http://site.org/img',
    'https://127.0.0.1/a',
    'https://[::1]/a',
    'https://app.local/a',
    'https://localhost/x',
    'data:image/svg+xml,abc',
    'data:text/plain,hello',
  ])
    assert.equal(imageSource(url, url), '');
  assert.equal(imageSource('https://cdn.example.org/photo', base), '');
  assert.equal(imageSource('img?access_token=x', base), '');
  const bytes = Buffer.from(png, 'base64');
  assert.deepEqual(dimensions(bytes, 'image/png'), { w: 10, h: 10 });
  assert.throws(() => dimensions(bytes, 'image/jpeg'));
  bytes.writeUInt32BE(999999, 16);
  assert.throws(() => dimensions(bytes, 'image/png'));
});
