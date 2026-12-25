import { Readability } from '@mozilla/readability';
import { imageSource, safeURL, sensitive } from './policy.js';

const exclude = [
  'script',
  'style',
  'noscript',
  'template',
  'annotation',
  'annotation-xml',
  'form',
  'input',
  'textarea',
  'select',
  'button',
  'option',
  'datalist',
  '[hidden]',
  '[inert]',
  '[contenteditable]:not([contenteditable=false])',
  '[role=textbox]',
  '[aria-hidden=true]',
  'nav',
  'aside',
  'footer',
  '[role=navigation]',
  '[role=banner]',
  '[role=complementary]',
  '.ad',
  '.advertisement',
  '.sidebar',
  '.recommendations',
  '.newsletter-signup',
  '.share-buttons',
  '[data-paywall]',
  '.paywall',
  '.paid-preview',
  '[data-tracking]',
  '[data-ad-slot]',
  '[data-testid=placementTracking]',
  '[class*=unsubscribe i]',
  'a[href*="/unsubscribe" i]',
  'a[href^="mailto:" i]',
].join(',');
const embedded = 'iframe,object,embed,video,audio,canvas,svg';
const blocks =
  'p,h1,h2,h3,h4,h5,h6,div,section,article,main,li,ol,ul,blockquote,pre,table,figure,figcaption,details,dl,dt,dd,hr,math';
const normalize = (s) => s.replace(/\s+/gu, ' ').trim();
const safeText = (s, max) => {
  const value = normalize(s || '');
  return sensitive(value) || new TextEncoder().encode(value).length > max ? '' : value;
};

// Never attach page nodes, request remote resources or pass string HTML to the reader.
// Keep src/currentSrc separately. Readability gets only opaque local image indices.
function cloneVisible(root, range, base, out, resources, gaps) {
  let count = 0,
    chars = 0,
    inlineBytes = 0;
  const skip = (node) => {
    if (node.matches(exclude)) return true;
    const style = getComputedStyle(node);
    return style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0';
  };
  function visit(node, parent, depth) {
    if (++count > 80000 || depth > 200) throw Error('size');
    if (range && !range.intersectsNode(node)) return;
    if (node.nodeType === Node.TEXT_NODE) {
      const start = range && node === range.startContainer ? range.startOffset : 0;
      const end = range && node === range.endContainer ? range.endOffset : node.length;
      const text = node.data.slice(start, end);
      chars += text.length;
      if (chars > 4 * 1024 * 1024) throw Error('size');
      parent.append(out.createTextNode(text));
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE || skip(node)) return;
    if (node.matches('details:not([open])')) {
      gaps.add('折叠内容未展开');
      return;
    }
    if (node.matches(embedded)) {
      const alt = safeText(node.getAttribute('aria-label'), 1024);
      const el = out.createElement('p');
      el.dataset.gap = 'true';
      el.textContent = alt || '嵌入内容未保存';
      parent.append(el);
      gaps.add('嵌入内容未保存');
      return;
    }
    // A selection grants access to its visible text only. The formula's
    // TeX/MathML source may include unselected terms and hidden annotations.
    if (!range && node.matches('math,[data-tex],.katex')) {
      const el = out.createElement('p');
      el.dataset.math = 'true';
      el.textContent =
        node.dataset.tex ||
        node.querySelector('annotation[encoding="application/x-tex"]')?.textContent ||
        node.getAttribute('alttext') ||
        node.getAttribute('aria-label') ||
        normalize(node.textContent);
      if (!el.textContent) gaps.add('公式未保存');
      parent.append(el);
      return;
    }
    if (node.matches('img')) {
      const width = node.naturalWidth || node.width;
      const height = node.naturalHeight || node.height;
      if (width === 1 || height === 1 || node.matches('[width="1"],[height="1"]')) return;
      if (resources.length >= 100) {
        gaps.add('超过 100 张图');
        return;
      }
      const el = out.createElement('img');
      const raw = node.currentSrc || node.getAttribute('src') || '';
      el.alt = safeText(node.alt, 1024);
      el.dataset.slot = resources.length;
      el.setAttribute('src', 'https://offline.invalid/' + resources.length);
      let safe = imageSource(raw, base);
      // Serialized executeScript results also have a browser-side size limit.
      if (safe.startsWith('data:') && (inlineBytes += safe.length) > 24 * 1024 * 1024) {
        safe = '';
        gaps.add('内嵌图片超过传输上限');
      }
      resources.push(safe);
      parent.append(el);
      return;
    }
    if (node.localName === 'br' && node.closest('pre')) {
      parent.append(out.createTextNode('\n'));
      return;
    }
    const name = node.localName;
    const el = out.createElement(
      node.matches(blocks + ',strong,em,b,i,span,a,br,code,sup,sub,thead,tbody,tr,td,th,tfoot,caption,header')
        ? name
        : 'span',
    );
    if (name === 'a') {
      const href = node.getAttribute('href');
      const safe = href && safeURL(href, base);
      if (safe) el.setAttribute('href', safe);
    }
    if (node.matches('[role=doc-footnote],.footnote,.footnotes,li[id^=fn]')) el.dataset.footnote = 'true';
    parent.append(el);
    for (const child of node.childNodes) visit(child, el, depth + 1);
  }
  visit(root, out.body, 0);
}

function semantic(root, resources) {
  const result = [],
    images = [];
  let buffer = '',
    link = '',
    kind = 'paragraph',
    level;
  function flush() {
    const text = normalize(buffer);
    if (text) result.push({ kind, text, ...(level ? { level } : {}), ...(link ? { url: link } : {}) });
    link = buffer = '';
  }
  function visit(node) {
    if (node.nodeType === Node.TEXT_NODE) {
      buffer += node.data;
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    if (node.matches('img')) {
      flush();
      const slot = node.getAttribute('data-slot');
      if (slot !== null && resources[slot]) images.push({ slot: result.length, source: resources[slot] });
      result.push({ kind: 'image', text: node.alt || '' });
      return;
    }
    if (node.matches('pre,table')) {
      flush();
      if (node.matches('pre')) {
        result.push({ kind: 'code', text: node.textContent });
      } else {
        if (node.caption) result.push({ kind: 'paragraph', text: normalize(node.caption.textContent) });
        const text = Array.from(node.rows, (r) =>
          Array.from(r.cells, (c) => normalize(c.textContent)).join('\t'),
        ).join('\n');
        if (text) result.push({ kind: 'table', text });
        node.querySelectorAll('img').forEach(visit);
      }
      return;
    }
    const boundary = node.matches(blocks);
    const old = [kind, level];
    if (boundary) {
      flush();
      if (node.dataset.footnote) kind = 'footnote';
      else if (node.dataset.math) kind = 'formula';
      else if (node.dataset.gap) kind = 'gap';
      else if (/^H[1-6]$/.test(node.tagName)) {
        kind = 'heading';
        level = Number(node.localName[1]);
      } else if (node.matches('li') && kind !== 'footnote') kind = 'list';
      else if (node.matches('blockquote')) kind = 'quote';
    }
    if (node.matches('br')) buffer += ' ';
    if (node.matches('a[href]')) {
      if (link) flush();
      link = node.getAttribute('href');
    }
    for (const child of node.childNodes) visit(child);
    if (boundary) {
      flush();
      [kind, level] = old;
    }
  }
  visit(root);
  flush();
  return { blocks: result, images };
}

export const articleSelector = 'article,[role=article]';

export function visibleArticles(doc) {
  return [...doc.querySelectorAll(articleSelector)].filter(
    (a) => !a.parentElement.closest(articleSelector) && a.getClientRects().length && !a.closest(exclude),
  );
}

export function extract(doc, mode = 'auto', compare = null, item = null, candidates = null) {
  const url = safeURL(doc.location.href),
    selection = doc.getSelection();
  const selected = mode !== 'article' && selection?.rangeCount === 1 && !selection.isCollapsed;
  if (mode === 'selection' && !selected) throw Error('selection');
  const range = selected ? selection.getRangeAt(0) : null;
  if (
    doc.activeElement?.matches(
      'iframe,frame,input,textarea,[role=textbox],[contenteditable]:not([contenteditable=false])',
    )
  )
    throw Error('selection');
  let root;
  if (item) {
    // A choice in a feed can never widen a selection to the entire post.
    if (item.closest(exclude) || (range && !range.intersectsNode(item))) throw Error('selection');
    root = item;
  } else if (selected) {
    root = range.commonAncestorContainer;
    if (root.nodeType !== Node.ELEMENT_NODE) root = root.parentElement;
    if (root.closest(exclude) || root.closest('details:not([open])')) throw Error('selection');
    // Never silently combine a selection spanning multiple independent posts.
    const selectedArticles = [...root.querySelectorAll(articleSelector)].filter((node) =>
      range.intersectsNode(node),
    );
    if (selectedArticles.length > 1) throw Error('multiple');
    root = root.closest('pre') || root;
  } else {
    const articles = candidates || visibleArticles(doc);
    if (articles.length > 1) throw Error('multiple');
    root = articles[0] || doc.querySelector('main,[role=main]') || doc.body;
    if (root.closest(exclude)) throw Error('selection');
  }
  for (let ancestor = root; ancestor; ancestor = ancestor.parentElement) {
    const style = getComputedStyle(ancestor);
    if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0')
      throw Error('selection');
  }
  const gaps = new Set(),
    resources = [];
  // An index page's author or title doesn't identify the author of each item.
  const visible = (selector) => {
    const el = root.querySelector(selector);
    if (!el || el.closest(exclude) || !el.getClientRects().length) return '';
    for (let node = el; node !== root; node = node.parentElement) {
      const style = getComputedStyle(node);
      if (style.visibility === 'hidden' || style.opacity === '0') return '';
    }
    return el.innerText;
  };
  const title = safeText(item ? visible('h1,h2,h3,[role=heading]') : doc.title, 4096);
  const author = safeText(
    (!item && doc.querySelector('meta[name=author]')?.content) || visible('[rel~=author],[itemprop=author]'),
    1024,
  );
  const published = safeText(
    (!item && doc.querySelector('meta[property="article:published_time"]')?.content) ||
      root.querySelector('time[datetime]')?.dateTime,
    256,
  );
  const out = doc.implementation.createHTMLDocument(title);
  cloneVisible(root, range, url, out, resources, gaps);
  const raw = semantic(out.body, resources);
  let chosen = raw;
  const preview =
    !selected &&
    !!doc.querySelector(
      '[data-paywall],.paywall,.paid-preview,[data-preview=true],meta[name=access][content=preview]',
    );
  let scope = selected ? 'selection' : preview ? 'preview' : 'partial';
  if (!selected) {
    if (
      root.querySelector(
        '[aria-expanded=false][aria-controls],.read-more,[data-truncated=true],[data-collapsed=true]',
      )
    )
      gaps.add('部分内容可能折叠');
    const parsed = compare
      ? compare(out.cloneNode(true))
      : new Readability(out.cloneNode(true), {
          serializer: (el) => el,
          charThreshold: 80,
          maxElemsToParse: 80000,
        }).parse()?.content;
    if (!parsed && root === doc.body) throw Error('empty');
    if (parsed) {
      const candidate = semantic(parsed, resources);
      // Reader-view libraries routinely demote or remove the article title.
      // Restore the observed heading only when its text matches the page title.
      const original = raw.blocks[0];
      if (original?.kind === 'heading' && original.level === 1 && original.text === title) {
        const top = candidate.blocks[0];
        if (top?.kind === 'heading' && top.text === title) top.level = 1;
        else if (top && top.text === raw.blocks[1]?.text) {
          candidate.blocks.unshift(original);
          for (const image of candidate.images) image.slot++;
        }
      }
      const equivalent = JSON.stringify(candidate.blocks) === JSON.stringify(raw.blocks);
      // A specific article is stronger evidence than a parser heuristic. Never discard
      // code, footnotes or closing paragraphs just because a heuristic pruned them.
      if ((equivalent && candidate.images.length === raw.images.length) || root === doc.body || compare)
        chosen = candidate;
      if (compare) return candidate;
      if (!item && root !== doc.body && !preview && !gaps.size && equivalent) scope = 'full';
    }
    if (scope === 'partial') gaps.add('可见部分，范围未核对');
    if (preview) gaps.add('仅存预览，后续内容未取得');
  }
  if (!chosen.blocks.length || !chosen.blocks.some((b) => b.kind !== 'gap' && b.text)) throw Error('empty');
  const input = {
    url,
    platform: 'web',
    title,
    author,
    published,
    scope,
    blocks: chosen.blocks,
    gaps: [...gaps],
  };
  return { input, images: chosen.images };
}
