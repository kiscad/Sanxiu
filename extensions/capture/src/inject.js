import { extract, visibleArticles } from './extract.js';
import { checked } from './policy.js';

const limit = 8;
async function fingerprint(result) {
  const bytes = new TextEncoder().encode(JSON.stringify(result));
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  return Array.from(hash, (n) => n.toString(16).padStart(2, '0')).join('');
}
function preview({ input }, index, digest) {
  const { title, author, scope, blocks } = input;
  const first =
    blocks.find((b) => b.kind === 'paragraph' && b.text && b.text !== author) ||
    blocks.find((b) => b.text && !['heading', 'image', 'gap'].includes(b.kind));
  const clip = (s, n) =>
    Array.from((s || '').slice(0, 2 * n))
      .slice(0, n)
      .join('');
  return {
    index,
    digest,
    title: clip(title, 60),
    author: clip(author, 45),
    scope,
    first: clip(first?.text || title, 116).split(/(?<=[。！？])|(?<=[.!?])\s/u, 1)[0],
    images: blocks.filter((b) => b.kind === 'image').length,
  };
}

// Review is ephemeral. Only short, checked summaries of ambiguous articles
// leave the isolated world. No resources are fetched until a choice is made.
async function read(mode, choice) {
  const articles = visibleArticles(document);
  const feed = !!document.querySelector('[role=feed]');
  const multiple = articles.length > 1 || feed;
  const selection = document.getSelection();
  const range =
    mode !== 'article' && selection?.rangeCount === 1 && !selection.isCollapsed
      ? selection.getRangeAt(0)
      : null;
  if (!multiple && mode !== 'review' && !choice) {
    return extract(document, mode, null, null, articles);
  }
  if (multiple && !articles.length && !range) throw Error('multiple');
  const items =
    multiple && articles.length ? articles.filter((a) => !range || range.intersectsNode(a)) : [null];
  if (!items.length) throw Error('selection');
  const get = (index) => {
    if (index < 0 || index >= items.length || index >= limit) throw Error('changed');
    const result = extract(document, mode, null, items[index], articles);
    // An index page supplies provenance, not a shared article identity.
    // Include this decision in the digest checked after user confirmation.
    if (multiple) result.separate = true;
    checked(result.input);
    return result;
  };
  if (choice) {
    const result = get(choice.index);
    if ((await fingerprint(result)) !== choice.digest) throw Error('changed');
    return result;
  }
  const choices = [];
  for (let i = 0; i < Math.min(items.length, limit); i++) {
    try {
      const result = get(i);
      choices.push(preview(result, i, await fingerprint(result)));
    } catch (err) {
      if (!multiple || !['empty', 'selection', 'private', 'size'].includes(err.message)) throw err;
    }
  }
  if (!choices.length) throw Error('empty');
  return { review: { choices, multiple, selection: !!range, omitted: items.length - choices.length } };
}

// Loaded only in the isolated world of the confirmed top-level document.
globalThis.sanxiuExtract = async (mode, choice) => {
  if (!globalThis.sanxiuUnchanged?.()) return { error: 'changed' };
  let reviewing = false;
  try {
    const result = await read(mode, choice);
    if (!globalThis.sanxiuUnchanged()) return { error: 'changed' };
    reviewing = !!result.review;
    return result;
  } catch (err) {
    return {
      error: ['size', 'selection', 'multiple', 'empty', 'changed', 'private'].includes(err.message)
        ? err.message
        : 'extract',
    };
  } finally {
    if (!reviewing) globalThis.sanxiuStop?.();
  }
};
