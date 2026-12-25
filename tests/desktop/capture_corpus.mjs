// A real toolbar, isolated profile, fake origins and authored response bodies.
// The caller blocks IP sockets for Chrome, the native host and all CLI readers.
import { createRequire } from 'node:module';
import { readFile, readdir } from 'node:fs/promises';
import path from 'node:path';
import assert from 'node:assert/strict';
import { popupSession, until } from '../../extensions/capture/tests/popup-driver.mjs';

const { chromium } = createRequire(path.resolve('package.json'))('playwright');
const env = process.env;
const spool = path.join(env.XDG_CONFIG_HOME, 'sanxiu-dev/capture-v1');
const profile = path.join(env.XDG_CONFIG_HOME, 'google-chrome-for-testing');
const extension = path.join(path.dirname(env.HOME), 'extension');
const pages = JSON.parse(await readFile(path.join(path.dirname(env.HOME), 'pages.json')));
const launch = () =>
  chromium.launchPersistentContext(profile, {
    executablePath: env.C18_CHROME,
    headless: true,
    env,
    args: [
      '--disable-extensions-except=' + extension,
      '--load-extension=' + extension,
      '--enable-unsafe-extension-debugging',
      '--disable-background-networking',
      '--host-resolver-rules=MAP * ~NOTFOUND',
    ],
  });
let context = await launch();
try {
  const browser = context.browser();
  const service = context.serviceWorkers()[0] || (await context.waitForEvent('serviceworker'));
  const id = new URL(service.url()).hostname;
  const control = await browser.newBrowserCDPSession();
  const {
    targetInfos: [tab],
  } = await control.send('Target.getTargets', { filter: [{ type: 'tab' }] });
  const page = context.pages()[0];
  let current,
    stalled = false;
  const blocked = [];
  await context.route('**/*', (route) => {
    const req = route.request();
    if (req.url() === current?.url)
      return route.fulfill({ contentType: 'text/html;charset=utf-8', body: current.html });
    if (req.url().endsWith('/interrupted.png')) {
      if (req.serviceWorker()) {
        stalled = true;
        return;
      }
      return route.fulfill({ contentType: 'image/png', body: Buffer.from(current.png, 'base64') });
    }
    assert(!req.serviceWorker(), 'unexpected extension fetch');
    blocked.push(req.url());
    return route.abort();
  });
  const requests = {};
  const seen = new Set();
  const next = async () => {
    const name = await until(
      async () =>
        (await readdir(path.join(spool, 'pending'))).find((n) => n.endsWith('.json') && !seen.has(n)),
      'sealed native request',
    );
    seen.add(name);
    return name.slice(0, -5);
  };
  for (const item of pages) {
    current = item;
    await page.goto(item.url);
    const popup = await popupSession(control, id, tab.targetId);
    const stage =
      item.id === 'E10'
        ? ''
        : await until(async () => {
            const result = await popup.evaluate('document.body?.innerText');
            return result && /确认并保存|待入库|未确认保存|疑似私密字段/.test(result) && result;
          }, item.id);
    if (item.id === 'E09-private') {
      assert.match(stage, /疑似私密字段/);
      assert.equal((await readdir(path.join(spool, 'pending'))).length, seen.size);
    } else {
      if (stage.includes('确认并保存')) await popup.click('确认并保存');
      if (item.id === 'E10') {
        const draft = await until(
          async () =>
            stalled && (await readdir(path.join(spool, 'staging'))).find((n) => n.endsWith('.json')),
          'interrupted draft',
        );
        await context.close();
        context = await launch();
        const history = context.pages()[0];
        await history.goto('chrome-extension://' + id + '/recent.html');
        const first = history.locator('article').first();
        await first.getByRole('button', { name: '刷新' }).click();
        await first.getByText('待入库', { exact: true }).waitFor({ timeout: 8000 });
        requests[item.id] = await next();
        assert.equal(draft, requests[item.id] + '.json');
        break;
      }
      await popup.has('待入库');
      requests[item.id] = await next();
    }
    await popup.close();
  }
  const state = await context.pages()[0].evaluate(() => chrome.storage.local.get());
  assert.doesNotMatch(JSON.stringify(state), /NONPUBLIC|unsubscribe|排除表单|writer-local:/);
  console.log(JSON.stringify({ requests, blocked, version: browser.version() }));
} finally {
  await context.close();
}
