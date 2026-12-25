// All input is synthetic. A fresh Chrome for Testing profile receives browser
// toolbar actions through its local automation pipe. No existing tabs are used.
import { chromium } from 'playwright';
import { mkdtemp, rm, writeFile, readFile, readdir } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import assert from 'node:assert/strict';
import { until, popupSession } from './popup-driver.mjs';
import { createHash } from 'node:crypto';
import { articles, exceptions, png } from '../../../tests/fixtures/capture/browser/articles.mjs';
import { compare } from './compare.mjs';

const work = await mkdtemp(path.join(tmpdir(), 'sanxiu-browser-'));
const env = {
  ...process.env,
  HOME: work,
  XDG_CONFIG_HOME: path.join(work, 'settings'),
  XDG_DATA_HOME: path.join(work, 'data'),
  XDG_CACHE_HOME: path.join(work, 'cache'),
  SANXIU_PROFILE: 'dev',
  WRITER_DATA_DIR: path.join(work, 'vault'),
};
const spool = path.join(env.XDG_CONFIG_HOME, 'sanxiu-dev', 'capture-v1');
const extension = path.resolve('build/dev');
const writer = process.argv[2] && path.resolve(process.argv[2]);
const cli = (...args) => {
  const offline = process.env.SANXIU_TEST_DENY_NETWORK === '1';
  const trace = path.join(work, 'network.trace');
  const params = offline
    ? ['-f', '-qq', '-e', 'trace=socket,connect', '-e', 'inject=socket:error=EACCES', '-o', trace, writer]
    : [];
  const output = execFileSync(offline ? 'strace' : writer, [...params, 'capture', ...args], {
    env,
    encoding: 'utf8',
    maxBuffer: 10 * 1024 * 1024,
  });
  if (offline) assert.doesNotMatch(readFileSync(trace, 'utf8'), /AF_INET|AF_INET6/);
  return JSON.parse(output);
};
const queue = () =>
  readdir(path.join(spool, 'pending')).then((names) => names.filter((n) => n.endsWith('.json')));
const load = (file) => readFile(path.join(spool, 'pending', file), 'utf8').then(JSON.parse);

let context;
try {
  if (process.platform !== 'linux') throw Error('The automated browser fixture currently targets Linux');
  execFileSync('python3', ['-B', 'host/install.py', '--browser', 'testing'], { env, stdio: 'inherit' });
  if (writer) {
    execFileSync(writer, ['new-sheet'], { env, input: 'Isolated capture test' });
    assert(cli('bind').bound);
  } else {
    console.log('Queue test · simulated desktop binding and one simulated receipt');
    await writeFile(
      path.join(spool, 'binding.json'),
      JSON.stringify({ target: 'a'.repeat(32), label: '隔离文库' }),
      { mode: 0o600 },
    );
  }
  const launch = () =>
    chromium.launchPersistentContext(path.join(env.XDG_CONFIG_HOME, 'google-chrome-for-testing'), {
      env,
      channel: 'chromium',
      headless: true,
      args: [
        '--disable-extensions-except=' + extension,
        '--load-extension=' + extension,
        '--enable-unsafe-extension-debugging',
        '--disable-background-networking',
        '--host-resolver-rules=MAP * ~NOTFOUND',
      ],
    });
  context = await launch();
  const browser = context.browser();
  console.log('Chrome for Testing', browser.version());
  const page = context.pages()[0];
  const client = await context.newCDPSession(page);
  const service = context.serviceWorkers()[0] || (await context.waitForEvent('serviceworker'));
  const id = new URL(service.url()).hostname;
  const origins = [
    ['https://x.com/author/status/123', 'x'],
    ['https://m.weibo.cn/status/456', 'weibo'],
    ['https://news.substack.com/p/a', 'substack'],
    ['https://custom.example.org/p/a', 'substack'],
  ];
  const host = 'https://learning.example.org/';
  const cross = [],
    same = [];
  await context.route('**/*', (route) => {
    const url = route.request().url();
    if (url.startsWith('chrome-extension://' + id + '/')) return route.continue();
    const fixture = articles.find((f) => f.url === url)?.html || exceptions[new URL(url).pathname.slice(1)];
    const restricted =
      origins.some(([u]) => url === u) &&
      '<meta name="generator" content="Substack"><article>Restricted content</article>';
    if (url === 'https://media.example.net/chart.png') cross.push(!!route.request().serviceWorker());
    if (['multiple', 'across', 'next-post'].some((slug) => url === host + slug))
      return route.fulfill({
        contentType: 'text/html;charset=utf-8',
        body:
          '<meta name="author" content="站点编辑"><main role="feed">' +
          '<article><h2>第一篇</h2><div rel="author">江禾</div><p>起点。仅留这一句。</p><img alt="图甲" src="/image.png"></article>' +
          '<article hidden>排除隐藏</article>' +
          '<section role="article"><h2>第二篇</h2><div rel="author">穆弦</div><p>下一次仍未知。</p></section></main>',
      });
    if (url === host + 'editor')
      return route.fulfill({
        contentType: 'text/html;charset=utf-8',
        body: '<article><p>可读正文</p><textarea>用户草稿</textarea></article>',
      });
    if (url === host + 'formula-selection')
      return route.fulfill({
        contentType: 'text/html;charset=utf-8',
        body: '<article><p data-tex="未选中的说明">前文仅选这句尾注</p></article>',
      });
    if (url === host + 'delay')
      return route.fulfill({
        contentType: 'text/html;charset=utf-8',
        body: '<article><p>先保留文字。</p><img alt="未交的图" src="/delay.png"></article>',
      });
    if (url === host + 'delay.png' && route.request().serviceWorker()) return;
    if (url === host + 'image.png' && route.request().serviceWorker()) same.push(route.request().headers());
    if (url === host + 'image.png' || url === host + 'delay.png')
      return route.fulfill({ contentType: 'image/png', body: Buffer.from(png, 'base64') });
    const imageArticle =
      url === host + 'image' &&
      '<article><p>本地验证同源图片。</p><img src="/image.png" alt="同源图"></article>';
    if (fixture || restricted || imageArticle || url.startsWith(host))
      return route.fulfill({
        contentType: 'text/html;charset=utf-8',
        body: fixture || restricted || imageArticle || '<article>拒绝存入凭据</article>',
      });
    return route.abort();
  });
  await compare(page);
  const {
    targetInfos: [{ targetId }],
  } = await client.send('Target.getTargets', { filter: [{ type: 'tab' }] });
  const control = await browser.newBrowserCDPSession();
  const action = () => popupSession(control, id, targetId);
  const seen = new Set();
  const next = async () => {
    const name = await until(async () => (await queue()).find((n) => !seen.has(n)), 'published queue file');
    seen.add(name);
    return load(name);
  };
  await page.goto(articles[0].url);
  let popup = await action();
  await popup.has('确认并保存');
  await page.evaluate(() => history.replaceState(null, '', '/changed'));
  await popup.click('确认并保存');
  await popup.has('重新确认');
  assert.deepEqual(await queue(), []);
  await popup.close();

  // Each sample goes through the actual toolbar gesture, isolated parser, native
  // transport and private queue. S fixtures are independent authorized copies.
  for (const fixture of articles) {
    await page.goto(fixture.url);
    popup = await action();
    if (fixture.id === 'B01') {
      await popup.has('确认并保存');
      await popup.click('确认并保存');
    }
    const item = await next();
    assert.equal(item.separate, undefined);
    assert.equal(item.input.url, fixture.url);
    assert.equal(item.input.scope, 'full');
    assert.deepEqual(
      item.input.blocks.map(({ image, ...rest }) => rest),
      fixture.expected,
      fixture.id,
    );
    for (const b of item.input.blocks) if (b.kind === 'image') assert.equal(b.image, png, fixture.id);
    if (fixture.id === 'B01') {
      await popup.has('待入库');
      if (writer) assert.equal(cli('drain').committed, 1);
      else {
        const name = item.request_id + '.json';
        const ack = {
          target: item.target,
          request_id: item.request_id,
          status: 'committed',
          scope: 'full',
          missing: 0,
          digest: createHash('sha256')
            .update(await readFile(path.join(spool, 'pending', name)))
            .digest('hex'),
        };
        await writeFile(path.join(spool, 'receipts', name), JSON.stringify(ack), { mode: 0o600 });
        await rm(path.join(spool, 'pending', name));
      }
      await popup.click('刷新');
      await popup.has('已存正文');
      await popup.click('补一句');
      await popup.evaluate('document.querySelector("textarea").value="为什么在小样本下会失效"');
      await popup.click('保存附言');
      const note = await next();
      assert.equal(note.event_id, item.request_id);
      assert.equal(note.note, '为什么在小样本下会失效');
    }
    await popup.close();
  }
  console.log('20/20 authored page copies reached the queue, including all images');
  await page.goto(articles[0].url);
  await page.evaluate(() => {
    const r = document.createRange();
    r.selectNodeContents(document.querySelectorAll('article p')[1]);
    const s = getSelection();
    s.removeAllRanges();
    s.addRange(r);
  });
  popup = await action();
  await popup.has('待入库');
  const selected = await next();
  assert.equal(selected.separate, undefined);
  assert.equal(selected.input.scope, 'selection');
  assert.deepEqual(selected.input.blocks, [articles[0].expected[2]]);
  await popup.click('取消');
  const undo = await next();
  assert.equal(undo.action, 'undo');
  assert.equal(undo.event_id, selected.request_id);
  await popup.close();

  for (const [url, platform] of origins) {
    await page.goto(url);
    popup = await action();
    const { input } = await next();
    assert.deepEqual(input, { request_id: input.request_id, platform, scope: 'link', url });
    await popup.close();
  }
  await page.goto(host + '?access_token=NONPUBLIC');
  popup = await action();
  await popup.has('疑似私密字段');
  await popup.close();
  await page.goto(host + 'multiple');
  popup = await action();
  await popup.has('包含多篇文章');
  await popup.has('江禾 · 可见部分 · 1 张图');
  await popup.has('穆弦 · 可见部分 · 0 张图');
  await popup.has('下一次仍未知');
  assert.doesNotMatch(await popup.evaluate('document.body.innerText'), /排除隐藏|站点编辑/);
  assert.equal(same.length, 0);
  const before = (await queue()).length;
  await page.locator('[role=article] p').evaluate((el) => (el.textContent = '已经换篇。'));
  await popup.click('保存第 2 项');
  await popup.has('重新确认');
  assert.equal((await queue()).length, before);
  await popup.click('重新预览当前页');
  await popup.has('已经换篇');
  await popup.click('保存第 2 项');
  const picked = await next();
  assert.equal(picked.separate, true);
  assert.equal(picked.input.author, '穆弦');
  assert.equal(picked.input.title, '第二篇');
  assert.equal(picked.input.scope, 'partial');
  assert.doesNotMatch(JSON.stringify(picked.input), /第一篇|江禾|图甲|下一次仍未知/);
  assert.equal(same.length, 0);
  const annotate = async (request, text) => {
    await popup.has('待入库');
    await popup.click('补一句');
    await popup.evaluate('document.querySelector("textarea").value=' + JSON.stringify(text));
    await popup.click('保存附言');
    const note = await next();
    assert.equal(note.action, 'note');
    assert.equal(note.event_id, request.request_id);
    assert.equal(note.note, text);
  };
  await annotate(picked, '核对第二篇的论据');
  await popup.close();
  // Both articles share a real page address but must not share explanations.
  popup = await action();
  await popup.has('保存第 1 项');
  await popup.click('保存第 1 项');
  const other = await next();
  assert.equal(other.separate, true);
  assert.equal(other.input.url, picked.input.url);
  assert.equal(other.input.url, host + 'multiple');
  assert.equal(other.input.author, '江禾');
  assert.equal(other.input.blocks.at(-1).image, png);
  assert.equal(same.length, 1);
  same.length = 0;
  await annotate(other, '核对第一篇的图表');
  await popup.close();
  const beforeAcross = (await queue()).length;
  await page.goto(host + 'across');
  await page.evaluate(() => {
    const range = document.createRange();
    range.setStart(document.querySelector('article p').firstChild, 3);
    range.setEnd(document.querySelector('[role=article] p').firstChild, 4);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  });
  popup = await action();
  await popup.has('仅留这一句');
  await popup.has('选段 · 1 张图');
  await popup.click('保存第 1 项');
  const clipped = await next();
  assert.equal(clipped.separate, true);
  assert.equal(clipped.input.scope, 'selection');
  assert.equal(clipped.input.author, '江禾');
  assert.deepEqual(
    clipped.input.blocks.map((b) => b.text),
    ['仅留这一句。', '图甲'],
  );
  assert.equal(clipped.input.blocks[1].image, png);
  assert.equal(same.length, 1);
  same.length = 0;
  await popup.close();
  await page.goto(host + 'next-post');
  popup = await action();
  await popup.has('保存第 2 项');
  await page.evaluate(() => {
    history.pushState(null, '', '/updated');
    document.body.innerHTML = '<article><p>当前页面是一篇新文章。</p></article>';
  });
  await popup.click('保存第 2 项');
  await popup.has('重新确认');
  await popup.click('重新预览当前页');
  await popup.has('当前页面是一篇新文章');
  assert.equal((await queue()).length, beforeAcross + 1);
  await popup.click('确认保存');
  const updated = await next();
  assert.equal(updated.separate, undefined);
  assert.equal(updated.input.url, host + 'updated');
  assert.equal(updated.input.blocks[0].text, '当前页面是一篇新文章。');
  await popup.close();
  const settings = await context.newPage();
  await settings.goto('chrome-extension://' + id + '/recent.html');
  await settings.getByLabel('网站地址').fill('https://x.com/', { timeout: 4000 });
  await settings.getByRole('button', { name: '停用此网站' }).click();
  await settings.getByText('已停用 · https://x.com').waitFor({ timeout: 5000 });
  await page.bringToFront();
  await page.goto(origins[0][0]);
  popup = await action();
  await popup.has('此网站已停用');
  assert.equal((await queue()).length, beforeAcross + 2);
  await popup.close();
  await settings.bringToFront();
  await settings.getByRole('button', { name: '恢复' }).click();
  await settings.waitForFunction(async () => !(await chrome.storage.local.get('disabled')).disabled?.length);
  await settings.close();
  await page.bringToFront();
  await page.goto(host + 'formula-selection');
  await page.locator('article p').evaluate((el) => {
    const range = document.createRange();
    range.setStart(el.firstChild, 2);
    range.setEnd(el.firstChild, 6);
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
  });
  popup = await action();
  const math = await next();
  assert.equal(math.separate, undefined);
  assert.equal(math.input.scope, 'selection');
  assert.deepEqual(math.input.blocks, [{ kind: 'paragraph', text: '仅选这句' }]);
  assert.doesNotMatch(JSON.stringify(math), /前文|尾注|未选中的说明/);
  await popup.close();
  console.log(
    'Passed · choose one post, cross-post selection, stale content and SPA review, site disabled and restored',
  );
  await page.goto(host + 'editor');
  await page.locator('textarea').focus();
  popup = await action();
  await popup.has('无法保存输入框');
  await popup.close();
  await context.addCookies([{ name: 'fixture', value: 'NotForTheExtension', url: host }]);
  await page.goto(host + 'image');
  const embedded = await page.evaluate(async () => {
    const c = document.createElement('canvas');
    c.width = 13;
    c.height = 19;
    c.getContext('2d').fillRect(2, 2, 6, 5);
    const bytes = [];
    for (const type of ['image/jpeg', 'image/webp']) {
      const img = new Image();
      img.src = c.toDataURL(type);
      if (!img.src.startsWith('data:' + type + ';')) throw Error('unsupported test encoder');
      await img.decode();
      document.querySelector('article').prepend(img);
      bytes.unshift(img.src.split(',')[1]);
    }
    return bytes;
  });
  popup = await action();
  const image = await next();
  assert.equal(image.input.blocks.at(-1).image, png);
  assert.deepEqual(
    image.input.blocks.slice(0, 2).map((b) => b.image),
    embedded,
  );
  assert.equal(same.length, 1);
  assert(!same[0].cookie && !same[0].referer);
  await popup.close();
  await page.goto(host + 'E04');
  popup = await action();
  const partial = await next();
  assert.equal(partial.input.blocks.filter((b) => b.image).length, 2);
  assert.equal(partial.input.blocks.filter((b) => b.kind === 'image' && !b.image).length, 1);
  assert(!cross.some(Boolean));
  await popup.close();
  console.log(
    'Passed · same-document switch, selection, append, undo, four restricted URLs, private link, same/cross-origin images',
  );
  // Interrupt the browser after the fsynced text draft, during an actual
  // extension fetch. Reopen its isolated profile and query the original request.
  await page.goto(host + 'delay');
  popup = await action();
  const draft = await until(
    async () => (await readdir(path.join(spool, 'staging'))).find((n) => n.endsWith('.json')),
    'sealed text',
  );
  await context.close();
  context = await launch();
  const history = context.pages()[0];
  await history.goto('chrome-extension://' + id + '/recent.html');
  const item = history.locator('article').first();
  await item.getByRole('button', { name: '刷新' }).click();
  await item.getByText('待入库', { exact: true }).waitFor({ timeout: 5000 });
  const recovered = await next();
  assert.equal(draft, recovered.request_id + '.json');
  assert.equal(recovered.input.blocks[0].text, '先保留文字。');
  assert.equal(recovered.input.blocks[1].image, undefined);
  await item.getByRole('button', { name: '刷新' }).click();
  assert(!(await queue()).some((n) => !seen.has(n)));
  const local = await history.evaluate(() => chrome.storage.local.get());
  assert.equal(local.recent.length, 20);
  assert.doesNotMatch(
    JSON.stringify(local),
    /NONPUBLIC|为什么在小样本下会失效|NotForTheExtension|先保留文字|materials\//,
  );
  await history.getByRole('button', { name: '仅链接' }).click();
  await history.waitForFunction(
    async () => (await chrome.storage.local.get('linksOnly')).linksOnly?.length === 1,
  );
  execFileSync('python3', ['-B', 'host/install.py', '--browser', 'testing', '--uninstall'], { env });
  await history.locator('article').first().getByRole('button', { name: '刷新' }).click();
  await history.getByText(/未连接到剪藏宿主/).waitFor({ timeout: 5000 });
  await context.close();
  context = null;
  console.log(
    'Passed · interrupted real browser during image transfer, original request recovered after restart',
  );
  if (writer) {
    const summary = cli('drain');
    assert.equal(summary.failed, 0);
    assert.equal(summary.deferred, 0);
    assert.deepEqual(await queue(), []);
    const receipt = async (req) =>
      JSON.parse(await readFile(path.join(spool, 'receipts', req.request_id + '.json')));
    assert.equal((await receipt(selected)).status, 'cancelled');
    assert.equal((await receipt(undo)).status, 'committed');
    assert.equal((await receipt(image)).missing, 0);
    assert.equal((await receipt(partial)).missing, 1);
    assert.equal((await receipt(recovered)).missing, 1);
    assert.equal(cli('drain').committed, 0);
    const saved = cli('list');
    const siblings = saved.filter((r) => r.url === host + 'multiple');
    assert.equal(siblings.length, 2);
    assert.notEqual(siblings[0].source_id, siblings[1].source_id);
    for (const request of [picked, other, clipped, updated, math]) {
      const row = saved.find((r) => r.request_id === request.request_id);
      assert.equal(row.url, request.input.url);
      assert.equal(row.scope, request.input.scope);
      const article = cli('show', row.source_id);
      if (request === picked) assert.deepEqual(article.notes, ['核对第二篇的论据']);
      if (request === other) assert.deepEqual(article.notes, ['核对第一篇的图表']);
      assert.equal(article.summary.author, request.input.author);
      assert.deepEqual(
        article.blocks.map((b) => b.text),
        request.input.blocks.map((b) => b.text),
      );
    }
    console.log('Passed · two independent articles and notes at one URL, visible formula selection only');
    for (const [url] of origins) assert.equal(saved.find((row) => row.url === url)?.scope, 'link');
    assert.equal(saved.find((row) => row.url === host + 'image').saved_images, 3);
    const exported = path.join(work, 'export');
    const source = saved.find((row) => row.url === host + 'E04');
    assert(cli('export', source.source_id, exported).exported);
    const files = (await readdir(exported)).filter((f) => f.endsWith('.png'));
    assert.equal(files.length, 1);
    assert.equal((await readFile(path.join(exported, files[0]))).toString('base64'), png);
    const markdown = await readFile(path.join(exported, 'article.md'), 'utf8');
    assert.equal(markdown.split(files[0]).length, 3); // two placements, one image
    assert(markdown.includes('缺图'));
    for (const fixture of articles) {
      const entry = saved.find((x) => x.url === fixture.url);
      assert(entry, fixture.id);
      const article = cli('show', entry.source_id);
      assert.equal(article.summary.scope, 'full');
      assert.equal(article.summary.author, fixture.author);
      assert.equal(article.summary.missing_images, 0);
      assert.equal(article.summary.saved_images, fixture.expected.filter((b) => b.kind === 'image').length);
      assert.deepEqual(
        article.blocks.map(({ kind, text, level, url }) => ({
          kind,
          text,
          ...(level ? { level } : {}),
          ...(url ? { url } : {}),
        })),
        fixture.expected,
        fixture.id,
      );
      if (fixture.id === 'B01') assert(article.notes.includes('为什么在小样本下会失效'));
    }
    if (process.env.SANXIU_TEST_DENY_NETWORK === '1')
      console.log('writer capture · sockets denied, no AF_INET or AF_INET6 requests');
    console.log('Browser closed · real writer drain and fresh-process readback 20/20', summary);
  }
} finally {
  await context?.close();
  await rm(work, { recursive: true, force: true });
}
