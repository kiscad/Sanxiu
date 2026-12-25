import { dimensions } from './media.js';
const HOST = 'org.sanxiu.capture.' + SANXIU_PROFILE;
const MiB = 1024 * 1024;

function connect() {
  const port = chrome.runtime.connectNative(HOST);
  let pending, gone;
  port.onDisconnect.addListener(() => {
    void chrome.runtime.lastError;
    gone = true;
    pending?.reject(Error('host'));
  });
  port.onMessage.addListener((reply) => {
    if (reply.v !== 1 || reply.error) pending?.reject(Error(reply.error || 'upgrade'));
    else pending?.resolve(reply);
  });
  const rpc = (message) =>
    new Promise((resolve, reject) => {
      if (gone) return reject(Error('host'));
      const timer = setTimeout(() => reject(Error('timeout')), 15000);
      pending = {
        resolve(value) {
          clearTimeout(timer);
          resolve(value);
        },
        reject(err) {
          clearTimeout(timer);
          reject(err);
        },
      };
      port.postMessage({ v: 1, ...message });
    });
  return { rpc, close: () => port.disconnect() };
}

export async function ask(message) {
  const host = connect();
  try {
    return await host.rpc(message);
  } finally {
    host.close();
  }
}

async function transmit(rpc, bytes, slot) {
  const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
  const digest = Array.from(hash, (n) => n.toString(16).padStart(2, '0')).join('');
  await rpc({ op: 'begin', size: bytes.length, digest, slot });
  for (let offset = 0; offset < bytes.length; offset += 256 * 1024) {
    const chunk = bytes.subarray(offset, offset + 256 * 1024);
    let str = '';
    for (let i = 0; i < chunk.length; i += 16384) str += String.fromCharCode(...chunk.subarray(i, i + 16384));
    const ack = await rpc({ op: 'part', offset, data: btoa(str) });
    if (ack.offset !== offset + chunk.length) throw Error('incomplete');
  }
  return rpc({ op: 'seal' });
}

async function readImage(url, signal) {
  const res = await fetch(url, {
    redirect: 'error',
    credentials: 'omit',
    referrerPolicy: 'no-referrer',
    cache: 'no-store',
    signal,
  });
  const type = res.headers.get('content-type')?.split(';')[0].toLowerCase();
  if (
    !res.ok ||
    !['image/png', 'image/jpeg', 'image/webp'].includes(type) ||
    Number(res.headers.get('content-length')) > 12 * MiB
  )
    throw Error('media');
  const reader = res.body.getReader();
  try {
    const parts = [];
    let length = 0;
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.length;
      if (length > 12 * MiB) throw Error('size');
      parts.push(value);
    }
    const bytes = new Uint8Array(await new Blob(parts).arrayBuffer());
    const { w, h } = dimensions(bytes, type);
    const bitmap = await createImageBitmap(new Blob([bytes], { type }), { imageOrientation: 'none' });
    try {
      if (bitmap.width * bitmap.height !== w * h) throw Error('size');
      return bytes;
    } finally {
      bitmap.close();
    }
  } finally {
    await reader.cancel().catch(() => {});
  }
}

export async function submit(envelope, images = [], onPending) {
  const bytes = new TextEncoder().encode(JSON.stringify(envelope));
  if (bytes.length > 4 * MiB) throw Error('size');
  const host = connect();
  try {
    const ack = await transmit(host.rpc, bytes);
    if (ack.status !== 'staged') return ack;
    // The private text draft is durable. A closed port publishes the text and
    // complete image slots. A killed host is recovered on the next handshake.
    const deadline = AbortSignal.timeout(25000);
    let total = 0;
    for (let i = 0; i < images.length && !deadline.aborted; i += 2) {
      const pair = images.slice(i, i + 2);
      const results = await Promise.allSettled(
        pair.map(({ source }) => readImage(source, AbortSignal.any([deadline, AbortSignal.timeout(10000)]))),
      );
      for (const [j, part] of results.entries()) {
        if (part.status !== 'fulfilled' || total + part.value.length > 64 * MiB) continue;
        total += part.value.length;
        await transmit(host.rpc, part.value, pair[j].slot);
      }
    }
    let result = await host.rpc({ op: 'finish' });
    if (result.status === 'pending') await onPending(result);
    // Reuse the same native host for a short receipt check. Reopening the
    // popup or browser isn't required to complete a handoff.
    for (const ms of [120, 230, 300, 330, 250, 220]) {
      if (result.status !== 'pending') break;
      await new Promise((resolve) => setTimeout(resolve, ms));
      result = await host.rpc({ op: 'status', target: envelope.target, id: envelope.request_id });
    }
    return result;
  } finally {
    host.close();
  }
}
