// MV3 service workers support createImageBitmap, but do not expose ImageDecoder.
// Reject animated or oversized images before decoding. Also check decoded dimensions.
export function dimensions(bytes, type) {
  const header = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const tag = (p) => String.fromCharCode(...bytes.subarray(p, p + 4));
  const check = (w, h) => {
    if (!(w > 1 && h > 1 && w <= 16384 && h <= 16384 && w * h <= 24000000)) throw Error('size');
    return { w, h };
  };
  if (
    type === 'image/png' &&
    header.getUint32(0) === 0x89504e47 &&
    header.getUint32(4) === 0x0d0a1a0a &&
    tag(12) === 'IHDR'
  ) {
    for (let p = 8; p + 12 <= bytes.length; p += header.getUint32(p) + 12) {
      if (tag(p + 4) === 'acTL') throw Error('media');
      if (tag(p + 4) === 'IDAT') return check(header.getUint32(16), header.getUint32(20));
    }
  }
  if (type === 'image/jpeg' && header.getUint16(0) === 0xffd8) {
    let p = 2;
    while (p < bytes.length && bytes[p++] === 0xff) {
      while (bytes[p] === 0xff) p++;
      const marker = bytes[p++],
        size = header.getUint16(p);
      if (size < 2 || marker === 0xda || marker === 0xd9) break;
      if ([0xc0, 0xc1, 0xc2].includes(marker)) return check(header.getUint16(p + 5), header.getUint16(p + 3));
      p += size;
    }
  }
  if (type === 'image/webp' && tag(0) === 'RIFF' && tag(8) === 'WEBP') {
    const tagName = tag(12),
      le24 = (i) => header.getUint16(i, true) + (bytes[i + 2] << 16);
    if (tagName === 'VP8X' && !(bytes[20] & 2)) return check(le24(24) + 1, le24(27) + 1);
    if (tagName === 'VP8L' && bytes[20] === 0x2f) {
      const bits = header.getUint32(21, true);
      return check((bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1);
    }
    if (tagName === 'VP8 ' && le24(23) === 0x2a019d)
      return check(header.getUint16(26, true) & 0x3fff, header.getUint16(28, true) & 0x3fff);
  }
  throw Error('media');
}
