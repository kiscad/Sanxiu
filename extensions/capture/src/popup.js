import { safeURL } from './policy.js';
const $ = (id) => document.getElementById(id);
const popup = location.pathname === '/popup.html';
const names = { save: '剪藏', undo: '撤销', open: '打开', note: '附言' };
const scopes = { full: '正文', partial: '可见部分', selection: '选段', preview: '预览' };
const ranges = {
  link: '仅存链接',
  full: '已存正文',
  partial: '已存可见部分',
  preview: '仅存预览',
  selection: '已存选段',
};
const errors = {
  host: '未连接到剪藏宿主。请检查浏览器、版本和本机注册。',
  upgrade: '宿主版本不兼容，请更新后再试。',
  unbound: '请先在散修资料收件箱中选择「连接浏览器」。',
  changed: '页面、选区或目标文库已变，请重新确认。',
  disabled: '此网站已停用。可在「最近剪藏」的网站保存范围里恢复。',
  selection: '请选择普通正文，无法保存输入框、隐藏文字或跨框架选区。',
  multiple: '当前页包含多篇文章。请先选中要保留的段落。',
  empty: '没有识别出正文。请选中需要的文字后重试。',
  size: '内容超过上限，请缩小选区或缩短附言。',
  space: '本机空间或待入库队列不足，请先启动散修并检查磁盘。',
  private: '检测到受限地址或疑似私密字段。请改用不带身份信息的公开链接。',
  permissions: '请检查本机剪藏目录的所有者和私有权限。',
  conflict: '请求记录不一致，请在散修中核对。',
  restricted: '此来源只允许保存安全链接，请在桌面补充有权保留的材料。',
  timeout: '尚未收到确认，请先从最近剪藏中查询结果。',
};

function status(title, detail = '') {
  $('status').textContent = title;
  $('detail').textContent = detail;
}
function fail(err) {
  status('未确认保存', errors[err.message] || '请在最近剪藏中核对结果，或复制获准保存的材料到散修。');
  $('retry').hidden = !popup || err.message === 'disabled';
  $('review').hidden = $('consent').hidden = true;
  $('choices').replaceChildren();
}
async function rpc(op, params = {}) {
  const result = await chrome.runtime.sendMessage({ op, ...params });
  if (result?.error) throw Error(result.error);
  if (!result) throw Error('host');
  return result;
}
function button(label, fn) {
  const el = document.createElement('button');
  el.textContent = label;
  el.onclick = async () => {
    el.disabled = true;
    try {
      await fn();
    } catch (err) {
      fail(err);
    } finally {
      el.disabled = false;
    }
  };
  return el;
}
function describe(r) {
  if (r.status === 'committed') {
    if (r.action !== 'save') return { title: names[r.action] + '已处理' };
    return {
      title: (ranges[r.scope] || '已写入散修') + (r.missing ? ' · 缺 ' + r.missing + ' 张图' : ''),
      detail:
        r.scope === 'link'
          ? '离线无法阅读正文。可在散修中补充有权保存的材料。'
          : r.scope === 'partial'
            ? '可见范围尚未核对，请在散修检查原文首尾。'
            : '',
    };
  }
  if (r.status === 'pending')
    return {
      title: r.scope === 'link' ? '仅链接 · 待入库' : '待入库',
      detail: (scopes[r.scope] || '') + '已在本机暂存。启动散修后继续，可关闭浏览器。',
    };
  return {
    title: { failed: '入库失败', cancelled: '已取消' }[r.status] || '正在核对结果',
    detail: '请打开散修检查目标文库，稍后刷新。',
  };
}
function card(r) {
  const el = document.createElement('article');
  const time = document.createElement('small');
  time.textContent = names[r.action] + ' · ' + new Date(r.at).toLocaleString('zh-CN', { hour12: false });
  const desc = describe(r);
  const title = document.createElement('strong');
  title.textContent = desc.title;
  const info = document.createElement('p');
  info.textContent = desc.detail || '';
  if (!popup) el.append(title, info);
  el.append(time);
  const perform = async (op, note) => {
    const { record } = await rpc(op, { id: r.id, note });
    if (op === 'refresh') {
      el.replaceWith(card(record));
      if (!popup) return;
    }
    const next = describe(record);
    status(next.title, next.detail);
  };
  el.append(button('刷新', () => perform('refresh')));
  if (r.action === 'save' && ['committed', 'pending'].includes(r.status)) {
    el.append(button('打开', () => perform('open')));
    const form = document.createElement('form');
    form.hidden = true;
    const input = document.createElement('textarea');
    input.placeholder = '为什么想留这篇？';
    input.maxLength = 4096;
    input.setAttribute('aria-label', '附言');
    const send = button('保存附言', async () => {
      if (!input.value.trim()) return;
      await perform('note', input.value);
      input.value = '';
      form.hidden = true;
    });
    send.type = 'button';
    form.append(input, send);
    el.append(
      button('补一句', () => {
        form.hidden = !form.hidden;
        if (!form.hidden) input.focus();
      }),
    );
    el.append(
      button(r.status === 'pending' ? '取消' : '撤销', () => perform('undo')),
      form,
    );
  }
  return el;
}

function reviewChoices(spec, review) {
  const { multiple, selection, choices, omitted } = review;
  status(
    multiple ? '当前页包含多篇文章，请选择' : '请确认当前内容',
    '存入「' +
      spec.label +
      '」。' +
      (selection ? '仅保存选区中的内容。' : '仅保存你选择的这一篇。') +
      (multiple ? '本次单独收藏，出处为当前页。' : '') +
      (omitted ? '部分内容未列出，可返回网页改选。' : '') +
      '图片数含可能无法保存的图片。',
  );
  for (const [i, entry] of choices.entries()) {
    const el = document.createElement('article');
    const meta = document.createElement('small');
    meta.textContent = [entry.author || '作者未注明', scopes[entry.scope], entry.images + ' 张图'].join(
      ' · ',
    );
    el.append(meta);
    if (entry.title && entry.title !== entry.first) {
      const heading = document.createElement('strong');
      heading.textContent = entry.title;
      el.append(heading);
    }
    const excerpt = document.createElement('p');
    excerpt.textContent = entry.first;
    const { index, digest } = entry;
    el.append(
      excerpt,
      button(choices.length === 1 ? '确认保存' : '保存第 ' + (i + 1) + ' 项', () =>
        run({ spec, choice: { index, digest } }),
      ),
    );
    $('choices').append(el);
  }
  $('review').hidden = false;
  $('reselect').onclick = () => window.close();
  $('justLink').onclick = () => run({ spec: { ...spec, mode: 'link' } }).catch(fail);
}

async function run(params = {}) {
  $('retry').hidden = $('consent').hidden = $('review').hidden = true;
  $('choices').replaceChildren();
  status('正在检查剪藏范围…');
  const { record, confirm, review, spec } = await rpc(
    params.choice ? 'choose' : params.spec ? 'confirm' : 'begin',
    params,
  );
  if (review) return reviewChoices(spec, review);
  if (confirm) {
    const { label, origin, needsSite, site } = confirm;
    status(
      '保存到「' + label + '」',
      needsSite
        ? '确认你有权保存 ' + origin + ' 的当前文章或选段。以后仅在点击剪藏时读取，可在最近剪藏中移除授权。'
        : site !== 'web'
          ? '此来源仅存链接，可在散修补充自己的材料。'
          : origin + ' · 请确认目标文库。',
    );
    $('consent').hidden = false;
    $('allow').textContent =
      site !== 'web' || confirm.mode === 'link'
        ? '确认保存链接'
        : confirm.mode === 'review'
          ? '确认并预览'
          : '确认并保存';
    $('link').hidden = !needsSite;
    $('allow').onclick = () => run({ spec: confirm }).catch(fail);
    $('link').onclick = () => run({ spec: { ...confirm, mode: 'link' } }).catch(fail);
    return;
  }
  const { title, detail } = describe(record);
  status(title, detail);
  $('cards').replaceChildren(card(record));
}

async function changeSite(origin, mode) {
  const keys = ['trusted', 'linksOnly', 'disabled'];
  const old = await chrome.storage.local.get(keys);
  const settings = Object.fromEntries(keys.map((k) => [k, (old[k] || []).filter((s) => s !== origin)]));
  if (mode) settings[mode].push(origin);
  await chrome.storage.local.set(settings);
  location.reload();
}

async function recent() {
  const {
    trusted = [],
    recent = [],
    linksOnly = [],
    disabled = [],
  } = await chrome.storage.local.get(['trusted', 'recent', 'linksOnly', 'disabled']);
  status('最近剪藏', '仅在此浏览器保留最近 20 个请求的编号、时间与处理状态。');
  $('settings').hidden = false;
  $('cards').replaceChildren(...recent.map(card));
  $('disableSite').onsubmit = (event) => {
    event.preventDefault();
    const url = safeURL($('site').value);
    if (!url) return status('请填写公开网址，不要包含身份参数。');
    changeSite(new URL(url).origin, 'disabled').catch(fail);
  };
  for (const origin of [...trusted, ...linksOnly, ...disabled]) {
    const row = document.createElement('div');
    row.className = 'row';
    row.append(origin);
    if (disabled.includes(origin)) {
      row.prepend('已停用 · ');
      row.append(button('恢复', () => changeSite(origin)));
    } else {
      if (trusted.includes(origin)) row.append(button('仅链接', () => changeSite(origin, 'linksOnly')));
      else row.prepend('仅链接 · ');
      row.append(
        button('停用', () => changeSite(origin, 'disabled')),
        button('移除', () => changeSite(origin)),
      );
    }
    $('origins').append(row);
  }
  $('reset').onclick = async () => {
    await chrome.storage.local.remove('bound');
    status('下次剪藏将重新确认文库');
  };
}
$('edition').textContent = SANXIU_PROFILE === 'dev' ? '开发版' : '日用版';
$('history').hidden = !popup;
$('history').onclick = () => chrome.runtime.openOptionsPage();
$('again').onclick = () => run({ mode: 'review' }).catch(fail);
$('only').onclick = () => run({ mode: 'link' }).catch(fail);
if (popup) run().catch(fail);
else recent().catch(fail);
