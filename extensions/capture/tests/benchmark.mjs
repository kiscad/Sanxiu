// Launched only by benchmark.py under a disposable, already running X11 writer.
import { chromium } from 'playwright';
import { watch, readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { cpus, totalmem } from 'node:os';
import { setTimeout as pause } from 'node:timers/promises';
import path from 'node:path';
import assert from 'node:assert/strict';
import { until, popupSession } from './popup-driver.mjs';

const env = process.env;
assert(env.SANXIU_TEST_CHROME && env.SANXIU_TEST_WRITER_PID && env.SANXIU_PROFILE === 'dev');
const spool = path.join(env.XDG_CONFIG_HOME, 'sanxiu-dev', 'capture-v1');
const vault = env.WRITER_DATA_DIR;
const extension = path.resolve('build/dev');
const disk = () => Number(execFileSync('du', ['-sb', vault], { encoding: 'utf8' }).split(/\s/)[0]);
const memory = (pid, field) => {
  try {
    return Number(
      readFileSync('/proc/' + pid + '/status', 'utf8').match(new RegExp(field + ':\\s+(\\d+)'))[1],
    );
  } catch {
    return 0;
  }
};
const now = () => performance.timeOrigin + performance.now();
const round = (value) => Math.round(value * 10) / 10;
const pub = new Map(),
  ack = new Map();
const observers = [
  ['pending', pub],
  ['receipts', ack],
].map(([folder, map]) =>
  watch(path.join(spool, folder), (evt, name) => {
    if (evt === 'rename' && /^[a-f0-9]{32}\.json$/.test(name) && !map.has(name)) map.set(name, now());
  }),
);
const launched = now();
const context = await chromium.launchPersistentContext(
  path.join(env.XDG_CONFIG_HOME, 'google-chrome-for-testing'),
  {
    executablePath: env.SANXIU_TEST_CHROME,
    headless: false,
    args: [
      '--disable-extensions-except=' + extension,
      '--load-extension=' + extension,
      '--enable-unsafe-extension-debugging',
      '--disable-background-networking',
      '--host-resolver-rules=MAP * ~NOTFOUND',
      '--disable-gpu',
    ],
  },
);
try {
  const browser = context.browser();
  const page = context.pages()[0];
  const service = context.serviceWorkers()[0] || (await context.waitForEvent('serviceworker'));
  const id = new URL(service.url()).hostname;
  const control = await browser.newBrowserCDPSession();
  const {
    targetInfos: [{ targetId }],
  } = await control.send('Target.getTargets', { filter: [{ type: 'tab' }] });
  const shortcut = env.SANXIU_TEST_ENTRY.startsWith('shortcut');
  const pinned = await service.evaluate(async () => (await chrome.action.getUserSettings()).isOnToolbar);
  assert.equal(pinned, env.SANXIU_TEST_ENTRY.endsWith('-pinned'));
  const xdo = (...args) => execFileSync('xdotool', args, { encoding: 'utf8' }).trim();
  let windowId;
  if (shortcut) {
    const { processInfo } = await control.send('SystemInfo.getProcessInfo');
    const browserPid = processInfo.find((p) => p.type === 'browser').id;
    windowId = xdo('search', '--onlyvisible', '--pid', String(browserPid)).split('\n')[0];
  }
  const report = {
    entry: env.SANXIU_TEST_ENTRY,
    pinned,
    browser: browser.version(),
    cpu: cpus()[0].model,
    memMiB: Math.round(totalmem() / 2 ** 20),
    browserStartupMs: round(now() - launched),
    articleBytes: 51200,
    raw: [],
  };
  let peak = 0;
  await context.route('**/*', (route) => {
    if (!route.request().url().startsWith('https://learning.example.org/')) return route.abort();
    const num = route.request().url().split('/').at(-1);
    const body = Array.from({ length: 200 }, (_, i) => {
      const prefix = 'Article ' + num + ' paragraph ' + i + '. ';
      const text = (
        prefix + 'This independent sample illustrates the effect of measurement error. '.repeat(5)
      ).slice(0, 256);
      return '<p>' + text + '</p>';
    }).join('');
    return route.fulfill({
      contentType: 'text/html;charset=utf-8',
      body: '<title>Notes ' + num + '</title><article>' + body + '</article>',
    });
  });
  const initial = disk();
  for (let n = 0; n <= 30; n++) {
    await page.goto('https://learning.example.org/article/' + n);
    assert.equal(await page.locator('article').evaluate((el) => el.textContent.length), 51200);
    const before = pub.size;
    if (shortcut) xdo('windowfocus', '--sync', windowId);
    const start = now();
    if (shortcut) xdo('key', '--delay', '5', 'alt+shift+s');
    const popup = await popupSession(control, id, shortcut ? undefined : targetId);
    const painted = await until(
      () =>
        popup.evaluate(
          "performance.getEntriesByName('first-contentful-paint')[0]?.startTime+performance.timeOrigin",
        ),
      'first paint',
    );
    let t0 = start;
    if (!n) {
      await popup.has('确认并保存');
      t0 = now();
      report.firstConfirmMs = round(t0 - start);
      await popup.click('确认并保存');
    }
    const file = await until(() => pub.size > before && Array.from(pub.keys()).at(-1), 'queue');
    await until(() => ack.has(file), 'receipt');
    const receipt = JSON.parse(readFileSync(path.join(spool, 'receipts', file)));
    assert.equal(receipt.status, 'committed');
    assert.equal(receipt.scope, 'full');
    const result = await popup.evaluate(`new Promise(resolve=>{
      const node=document.querySelector('#status');
      const observer=new MutationObserver(check);
      function check(){
        if (node.textContent.includes('已存正文') || node.textContent.includes('待入库')) {
          observer.disconnect(); resolve(node.textContent);
        }
      }
      observer.observe(node,{childList:true});check();
    })`);
    const navigation = await popup.evaluate(
      "({origin:performance.timeOrigin,dom:performance.getEntriesByType('navigation')[0].domInteractive})",
    );
    const measured = {
      navigationMs: round(navigation.origin - start),
      interactiveMs: round(navigation.origin + navigation.dom - start),
      firstPaintMs: round(painted - start),
      publishMs: round(pub.get(file) - t0),
      commitMs: round(ack.get(file) - t0),
      observedStatusMs: round(now() - t0),
      popupCommitted: result.includes('已存正文'),
    };
    if (n === 0) report.first = measured;
    else report.raw.push(measured);
    const { processInfo } = await control.send('SystemInfo.getProcessInfo');
    peak = Math.max(
      peak,
      processInfo.reduce((a, b) => a + memory(b.id, 'VmRSS'), 0),
    );
    if (n === 30) {
      if (!measured.popupCommitted) {
        await popup.click('刷新');
        await popup.has('已存正文');
      }
      const prev = pub.size;
      const begin = now();
      await popup.click('撤销');
      const undo = await until(() => pub.size > prev && Array.from(pub.keys()).at(-1), 'undo');
      await until(() => ack.has(undo), 'undo receipt');
      assert.equal(JSON.parse(readFileSync(path.join(spool, 'receipts', file))).status, 'cancelled');
      report.undoMs = round(ack.get(undo) - begin);
    }
    await popup.close();
    await pause((n * 83) % 230);
  }
  for (const field of [
    'navigationMs',
    'interactiveMs',
    'firstPaintMs',
    'publishMs',
    'commitMs',
    'observedStatusMs',
  ]) {
    const values = report.raw.map((r) => r[field]).sort((a, b) => a - b);
    report[field] = { median: round((values[14] + values[15]) / 2), p95: values[28], max: values[29] };
  }
  report.commitDisplayed = report.raw.filter((r) => r.popupCommitted).length;
  report.writerHwmKiB = memory(env.SANXIU_TEST_WRITER_PID, 'VmHWM');
  report.chromeSampledPeakRssKiB = peak;
  report.vaultGrowthBytes = disk() - initial;
  console.log(JSON.stringify(report));
} finally {
  observers.forEach((w) => w.close());
  await context.close();
}
