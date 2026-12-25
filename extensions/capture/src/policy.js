// Applied before capturing a document and again before publishing its fields.
const privateField =
  /(?:[?#&;]|\b)(?:[\w.-]{0,48}token|authorization|api[_-]?key|access_key|secret|password|sessionid|signature|credential|subscriber[_-]?id|x-amz-[\w-]+|x-goog-[\w-]+)\s*[=:]|[?#&;](?:auth|key|pass|session|sid|sig|code|jwt|ticket|e?mail|uid|access|unsubscribe)=|\/(?:unsubscribe|magic-link|account\/login)(?:[\/#?]|$)|https?:\/\/[^/\s]*@|(?:authorization|cookie)\s*:|\bbearer\s+[\w.-]{10,}/i;

export function sensitive(text) {
  if (privateField.test(text)) return true;
  try {
    const unescaped = decodeURIComponent(text);
    return privateField.test(unescaped) || /[?&#][^#&\s]*=[^#&\s]*@/.test(unescaped);
  } catch {
    return false;
  }
}

function localHost(hostname) {
  const host = hostname.replace(/\.+$/, '');
  return (
    /(^|\.)(localhost|localhost\.localdomain|local|internal|lan|home|arpa)$/i.test(host) ||
    /^(?:0|10|127)\.|^169\.254\.|^192\.168\.|^172\.(?:1[6-9]|2\d|3[01])\.|^\[/.test(host)
  );
}

export function safeURL(value, base) {
  try {
    const url = new URL(value, base);
    if (
      !['http:', 'https:'].includes(url.protocol) ||
      url.href.length > 8192 ||
      url.username ||
      url.password ||
      sensitive(url.href) ||
      localHost(url.hostname)
    )
      return '';
    return url.href;
  } catch {
    return '';
  }
}

export function platform(host) {
  const name = host.toLowerCase().replace(/\.+$/, '');
  for (const [site, domains] of [
    ['x', ['x.com', 'twitter.com', 't.co']],
    ['weibo', ['weibo.com', 'weibo.cn', 't.cn']],
    ['substack', ['substack.com', 'substack.net', 'substackcdn.com']],
  ])
    if (domains.some((d) => name === d || name.endsWith('.' + d))) return site;
  return 'web';
}

// Passive, public, same-origin resources only. Never grant wildcard permission for CDNs.
export function imageSource(value, base) {
  if (!value || value.length > 16 * 1024 * 1024 + 64) return '';
  if (/^data:image\/(png|jpeg|webp);base64,[A-Za-z0-9+/]+=*$/i.test(value)) return value;
  const url = safeURL(value, base);
  if (!url) return '';
  const u = new URL(url);
  const name = u.hostname.replace(/\.+$/, '');
  if (
    u.protocol !== 'https:' ||
    u.origin !== new URL(base).origin ||
    u.port ||
    !name.includes('.') ||
    /(^|\.)(localhost|local|internal|lan|home|test|invalid|arpa)$/i.test(name) ||
    /^[\d.]+$/.test(name) ||
    name.includes(':') ||
    platform(name) !== 'web'
  )
    return '';
  return u.href;
}

export function checked(item) {
  if (!safeURL(item.url) || (item.platform !== 'web' && item.scope !== 'link')) throw Error('restricted');
  if (item.scope === 'link') return;
  for (const val of [item.title, item.author, item.published, ...item.blocks.map((b) => b.text)]) {
    if (val && sensitive(val)) throw Error('private');
  }
  for (const b of item.blocks) if (b.url && !safeURL(b.url)) throw Error('private');
}
