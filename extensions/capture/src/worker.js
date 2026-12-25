import { checked, safeURL, platform, imageSource } from './policy.js';
import { ask, submit } from './native.js';

const hostInfo = () => ask({ op: 'hello' });
const newId = () => crypto.randomUUID().replaceAll('-', '');
chrome.storage.local.setAccessLevel({ accessLevel: 'TRUSTED_CONTEXTS' });
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    for (const [id, title, contexts] of [
      ['selection', '保存选段到散修', ['selection']],
      ['article', '保存当前文章到散修', ['page', 'selection']],
      ['link', '仅存当前页链接', ['page', 'selection']],
      ['recent', '查看最近剪藏', ['action']],
    ])
      chrome.contextMenus.create({ id, title, contexts });
  });
});

async function badge(text, title) {
  await Promise.all([
    chrome.action.setBadgeBackgroundColor({ color: text === '!' ? '#ae4227' : '#326854' }),
    chrome.action.setBadgeText({ text }),
    chrome.action.setTitle({ title }),
  ]);
}

async function activeTab(id) {
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  if (!tab || (id != null && id !== tab.id)) throw Error('changed');
  if (!safeURL(tab.url)) throw Error('private');
  return tab;
}

// Never match a single-page navigation solely by tab ID. This runs in an
// extension-isolated world and sends no page text back until consent.
function probe(href, key) {
  if (location.href !== href) return null;
  const restricted = () =>
    !!document.querySelector(
      'meta[name=generator i][content*=substack i],meta[property="og:site_name"][content="Substack" i],link[rel=canonical][href*="substack.com/" i],meta[name="twitter:app:name:iphone"][content=Substack i],link[href*="substackcdn.com/"],script[src*="substackcdn.com/"]',
    );
  const s = getSelection();
  const [a, b, i, j] = [s?.anchorNode, s?.focusNode, s?.anchorOffset, s?.focusOffset];
  const anchor = document.querySelector('article,[role=article],main,[role=main]') || document.body;
  const focus = document.activeElement;
  let unchanged = true;
  globalThis.sanxiuStop?.();
  const observer = new MutationObserver(() => {
    unchanged = false;
    observer.disconnect();
  });
  const multiple = document.querySelectorAll('article,[role=article]').length > 1;
  if (anchor)
    observer.observe(multiple ? document.body : anchor, {
      subtree: true,
      childList: true,
      characterData: true,
      attributes: multiple,
    });
  const timer = setTimeout(() => {
    unchanged = false;
    observer.disconnect();
  }, 60000);
  globalThis.sanxiuStop = () => {
    clearTimeout(timer);
    observer.disconnect();
  };

  globalThis.sanxiuUnchanged = () =>
    unchanged &&
    key === globalThis.sanxiuProbe &&
    location.href === href &&
    focus === document.activeElement &&
    anchor?.isConnected &&
    (document.querySelector('article,[role=article],main,[role=main]') || document.body) === anchor &&
    !restricted() &&
    s?.anchorNode === a &&
    s?.focusNode === b &&
    s?.anchorOffset === i &&
    s?.focusOffset === j;
  globalThis.sanxiuProbe = key;
  return { restricted: restricted() };
}

async function plan(id, mode = 'auto') {
  const tab = await activeTab(id);
  const url = new URL(tab.url);
  const {
    trusted = [],
    bound,
    linksOnly = [],
    disabled = [],
  } = await chrome.storage.local.get(['trusted', 'bound', 'linksOnly', 'disabled']);
  if (disabled.includes(url.origin)) throw Error('disabled');
  const review = mode === 'review';
  let site = platform(url.hostname);
  if (linksOnly.includes(url.origin)) mode = 'link';
  const key = newId();
  let documentId;
  if (site === 'web' && mode !== 'link') {
    const [result] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: probe,
      args: [url.href, key],
    });
    if (!result?.result) throw Error('changed');
    if (result.result.restricted) site = 'substack';
    documentId = result.documentId;
  }
  const { target, label } = await hostInfo();
  const needsTarget = target !== bound;
  const needsSite = site === 'web' && mode !== 'link' && !trusted.includes(url.origin);
  const spec = {
    id: tab.id,
    url: url.href,
    origin: url.origin,
    key,
    mode,
    site,
    documentId,
    target,
    label,
    needsTarget,
    needsSite,
  };
  if (needsTarget || needsSite || (review && (site !== 'web' || mode === 'link'))) return { confirm: spec };
  return capture(spec);
}

async function capture(spec, allow = false, choice = null) {
  const { id, url, origin, key, site, documentId, target, mode } = spec;
  const tab = await activeTab(id);
  // A manual confirmation can outlive plan()'s handshake. The host always
  // checks the binding again before accepting or publishing any request.
  if (tab.url !== url || ((allow || choice) && (await hostInfo()).target !== target)) throw Error('changed');
  const store = await chrome.storage.local.get(['trusted', 'bound', 'linksOnly', 'disabled']);
  if (store.disabled?.includes(origin)) throw Error('disabled');
  if (store.linksOnly?.includes(origin) && mode !== 'link') throw Error('changed');
  const trusted = new Set(store.trusted);
  if (allow) {
    if (spec.needsSite && site === 'web' && mode !== 'link') trusted.add(origin);
    await chrome.storage.local.set({ bound: target, trusted: [...trusted] });
  } else if (store.bound !== target) throw Error('changed');
  const rid = newId();
  let input = { platform: site, url, scope: 'link' },
    images = [],
    separate = false;
  if (site === 'web' && mode !== 'link') {
    if (!trusted.has(origin)) throw Error('restricted');
    const to = { tabId: id, documentIds: [documentId] };
    await chrome.scripting.executeScript({ target: to, files: ['inject.js'] });
    const [response] = await chrome.scripting.executeScript({
      target: to,
      func: (key, mode, choice) =>
        globalThis.sanxiuProbe === key ? globalThis.sanxiuExtract(mode, choice) : { error: 'changed' },
      args: [key, mode, choice],
    });
    if (!response?.result || response.result.error) throw Error(response?.result?.error || 'extract');
    if ((await activeTab(id)).url !== url) throw Error('changed');
    const now = await chrome.storage.local.get(['trusted', 'bound', 'linksOnly', 'disabled']);
    if (now.disabled?.includes(origin)) throw Error('disabled');
    if (now.bound !== target || !now.trusted?.includes(origin) || now.linksOnly?.includes(origin))
      throw Error('changed');
    if (response.result.review) return { review: response.result.review, spec };
    ({ input, images } = response.result);
    separate = !!choice && response.result.separate === true;
    if (input.url !== url) throw Error('changed');
    images = images.filter(({ source }) => source && imageSource(source, url) === source);
  }
  checked(input);
  return deliver(
    {
      v: 1,
      target,
      request_id: rid,
      action: 'save',
      ...(separate ? { separate: true } : {}),
      input: { request_id: rid, ...input },
    },
    images,
  );
}

let persist = Promise.resolve();
function remember(record) {
  persist = persist
    .catch(() => {})
    .then(async () => {
      const { recent = [] } = await chrome.storage.local.get('recent');
      const index = recent.findIndex((r) => r.id === record.id);
      if (index < 0) recent.unshift(record);
      else recent[index] = record;
      await chrome.storage.local.set({ recent: recent.slice(0, 20) });
    });
  return persist;
}

async function refresh(record) {
  const { id, target } = record;
  const result = await ask({ op: 'status', id, target });
  const next = { ...record, ...result };
  await remember(next);
  return next;
}

async function deliver(envelope, images) {
  const { target, request_id: id, action } = envelope;
  let record = { id, target, action, at: Date.now(), status: 'unknown', scope: envelope.input?.scope || '' };
  await remember(record);
  await badge('…', '正在保存到散修');
  try {
    const result = await submit(envelope, images, async (pending) => {
      record = { ...record, ...pending };
      await remember(record);
    });
    record = { ...record, ...result };
    await remember(record);
    await badge(
      record.status === 'committed' ? '✓' : record.status === 'pending' ? '待' : '!',
      record.status === 'committed' ? '已写入散修' : '打开最近剪藏核对结果',
    );
    return { record };
  } catch (err) {
    // Never resubmit a save under a new ID after an ambiguous disconnect.
    // A status query recovers a dead port's sealed draft if one exists.
    if (['host', 'timeout', 'incomplete'].includes(err.message)) {
      try {
        record = await refresh(record);
      } catch {
        /* retain the original request for later */
      }
      await badge(record.status === 'committed' ? '✓' : '!', '请在最近剪藏中核对结果');
      return { record };
    }
    await badge('!', '请在最近剪藏中核对结果');
    throw err;
  }
}

async function handle(msg) {
  if (msg.op === 'begin') return plan(msg.id, msg.mode);
  if (msg.op === 'confirm') return capture(msg.spec, true);
  if (msg.op === 'choose') return capture(msg.spec, false, msg.choice);
  if (msg.op === 'hello') return hostInfo();
  const { recent = [] } = await chrome.storage.local.get('recent');
  const record = recent.find((r) => r.id === msg.id);
  if (!record) throw Error('changed');
  if (msg.op === 'refresh') return { record: await refresh(record) };
  if (!['open', 'undo', 'note'].includes(msg.op) || record.action !== 'save') throw Error('invalid');
  if ((await hostInfo()).target !== record.target) throw Error('changed');
  const note = msg.note?.trim();
  if (msg.op === 'note' && (!note || new TextEncoder().encode(note).length > 4096)) throw Error('size');
  return deliver({
    v: 1,
    target: record.target,
    request_id: newId(),
    action: msg.op,
    event_id: record.id,
    ...(msg.op === 'note' ? { note } : {}),
  });
}

chrome.runtime.onMessage.addListener((msg, sender, respond) => {
  if (
    sender.id !== chrome.runtime.id ||
    !['popup.html', 'recent.html'].some((page) => chrome.runtime.getURL(page) === sender.url)
  )
    return;
  handle(msg).then(respond, (err) => respond({ error: err.message }));
  return true;
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId === 'recent') return chrome.runtime.openOptionsPage();
  try {
    if (info.frameId) throw Error('selection');
    const result = await plan(tab.id, info.menuItemId);
    if (result.review) await badge('!', '当前页需选择内容，请点击工具栏图标预览');
    else if (result.confirm) await badge('!', '请点击散修工具栏图标，确认文库和网站后重试');
  } catch {
    await badge('!', '剪藏未确认，请点击散修工具栏图标核对');
  }
});
