// The companion Python case supplies a private profile, binding and PNG.
// Serve only authored fixtures. All other requests are refused.
import { chromium } from 'playwright';
import { readFile, readdir } from 'node:fs/promises';
import path from 'node:path';
import assert from 'node:assert/strict';
import { popupSession, until } from './popup-driver.mjs';

const env = process.env;
assert.equal(env.SANXIU_PROFILE, 'dev');
assert(env.SANXIU_TEST_CHROME && env.SANXIU_TEST_ROOT);
const root = env.SANXIU_TEST_ROOT;
assert.equal(env.XDG_CONFIG_HOME, path.join(root, 'XDG_CONFIG_HOME'));
const spool = path.join(env.XDG_CONFIG_HOME, 'sanxiu-dev', 'capture-v1', 'pending');
const extension = path.resolve('build/dev');
const fixture = JSON.parse(await readFile(path.join(root, 'article.json')));
const image = await readFile(path.join(root, 'chart.png'));
const html = [
  '<!DOCTYPE html><html lang="zh"><meta charset="utf-8">',
  '<meta name="author" content="' + fixture.author + '">',
  '<title>' + fixture.title + '</title><body><article><h1>' + fixture.title + '</h1>',
  '<p>' + fixture.first + '</p><p>' + fixture.second + '</p>',
  '<img src="/chart.png" alt="分组记录"><p>' + fixture.last + '</p></article></body></html>',
].join('');
const context = await chromium.launchPersistentContext(
  path.join(env.XDG_CONFIG_HOME, 'google-chrome-for-testing'),
  {
    executablePath: env.SANXIU_TEST_CHROME,
    headless: true,
    args: [
      '--disable-extensions-except=' + extension,
      '--load-extension=' + extension,
      '--enable-unsafe-extension-debugging',
      '--disable-background-networking',
      '--host-resolver-rules=MAP * ~NOTFOUND',
    ],
  },
);
try {
  let imageFetches = 0;
  await context.route('**/*', (route) => {
    const request = route.request();
    if (request.url() === fixture.url || request.url() === fixture.tracked)
      return route.fulfill({ contentType: 'text/html; charset=utf-8', body: html });
    if (request.url() === new URL('/chart.png', fixture.url).href) {
      if (request.serviceWorker()) imageFetches++;
      return route.fulfill({ contentType: 'image/png', body: image });
    }
    return route.abort();
  });
  const browser = context.browser();
  const service = context.serviceWorkers()[0] || (await context.waitForEvent('serviceworker'));
  const id = new URL(service.url()).hostname;
  const control = await browser.newBrowserCDPSession();
  const toolbar = async () => {
    const { targetInfos } = await control.send('Target.getTargets', { filter: [{ type: 'tab' }] });
    assert.equal(targetInfos.length, 1);
    return popupSession(control, id, targetInfos[0].targetId);
  };
  const seen = new Set();
  const next = async () => {
    const file = await until(
      async () => (await readdir(spool)).find((name) => /^[0-9a-f]{32}\.json$/.test(name) && !seen.has(name)),
      'private queue',
    );
    seen.add(file);
    return JSON.parse(await readFile(path.join(spool, file)));
  };
  const first = context.pages()[0];
  await first.goto(fixture.url);
  let popup = await toolbar();
  await popup.has('确认并保存');
  await popup.click('确认并保存');
  const full = await next();
  assert.equal(full.input.scope, 'full');
  assert.equal(full.input.blocks.find((block) => block.kind === 'image').image, image.toString('base64'));
  await popup.close();
  // Keep Chrome running without keeping the original document alive.
  const second = await context.newPage();
  await first.close();
  assert(first.isClosed());
  await second.goto(fixture.tracked);
  const selected = await second
    .locator('article p')
    .nth(1)
    .evaluate((p) => {
      const range = document.createRange();
      range.selectNodeContents(p);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      return selection.toString();
    });
  assert.equal(selected, fixture.second);
  popup = await toolbar();
  await popup.has('待入库');
  const selection = await next();
  assert.equal(selection.input.url, fixture.tracked);
  assert.equal(selection.input.scope, 'selection');
  assert.deepEqual(selection.input.blocks, [{ kind: 'paragraph', text: fixture.second }]);
  assert.equal(imageFetches, 1);
  await popup.click('补一句');
  await popup.evaluate('document.querySelector("textarea").value=' + JSON.stringify(fixture.note));
  await popup.click('保存附言');
  const note = await next();
  assert.equal(note.action, 'note');
  assert.equal(note.note, fixture.note);
  assert.equal(note.event_id, selection.request_id);
  await popup.close();
  console.log(
    JSON.stringify({
      browser: browser.version(),
      imageFetches,
      tabClosed: first.isClosed(),
      requests: seen.size,
    }),
  );
} finally {
  await context.close();
}
