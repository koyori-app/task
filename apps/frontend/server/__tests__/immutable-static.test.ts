import { describe, expect, it } from 'vitest';

import {
  IMMUTABLE_CACHE_CONTROL,
  immutableStaticHeaders,
  isHashedStaticPath,
} from '../immutable-static';

describe('isHashedStaticPath', () => {
  it('Vite の出力（/assets/ の下の、名前に hash を持つ file）に当たる', () => {
    expect(isHashedStaticPath('/assets/entries/src_pages_index.Cs4qYLFB.js')).toBe(true);
    expect(isHashedStaticPath('/assets/chunks/chunk-CgmABjMJ.js')).toBe(true);
    expect(isHashedStaticPath('/assets/chunks/chunk-B--jeOPs.js')).toBe(true);
    expect(isHashedStaticPath('/assets/chunks/chunk-6_pt7z1l.js')).toBe(true);
    expect(isHashedStaticPath('/assets/static/src_assets_css_tailwind-efb4fb7e.9G3iCtPk.css')).toBe(
      true,
    );
    expect(isHashedStaticPath('/assets/static/logo.Ab12Cd34.svg')).toBe(true);
    expect(isHashedStaticPath('/assets/static/photo.Ab12Cd34.webp')).toBe(true);
  });

  it('中身の hash を名前に入れた字（.<hash10>.woff2）に当たる。道の名には依らぬ', () => {
    expect(
      isHashedStaticPath('/fonts/web/noto-sans-jp-japanese-wght-normal-1.AbCd_fGh-J.woff2'),
    ).toBe(true);
    expect(isHashedStaticPath('/elsewhere/family.0123456789.woff2')).toBe(true);
  });

  it('hash を持たぬ名には当たらぬ', () => {
    expect(isHashedStaticPath('/')).toBe(false);
    expect(isHashedStaticPath('/sw.js')).toBe(false);
    expect(isHashedStaticPath('/favicon-16.png')).toBe(false);
    expect(isHashedStaticPath('/favicon-32.png')).toBe(false);
    expect(isHashedStaticPath('/manifest.webmanifest')).toBe(false);
    expect(isHashedStaticPath('/pwa/icon-maskable-512.png')).toBe(false);
    expect(isHashedStaticPath('/pwa/apple-touch-icon.png')).toBe(false);
    expect(isHashedStaticPath('/fonts/twemoji/twemoji-17.0.3.woff2')).toBe(false);
    expect(isHashedStaticPath('/fonts/twemoji/twemoji-17.0.3.css')).toBe(false);
    expect(isHashedStaticPath('/fonts/web/licenses/noto-sans-jp/LICENSE.txt')).toBe(false);
  });

  it('/pdf-viewer/ の下には当たらぬ（名前が変わらず、中身が変わる）', () => {
    expect(isHashedStaticPath('/pdf-viewer/viewer.html')).toBe(false);
    expect(isHashedStaticPath('/pdf-viewer/viewer.js')).toBe(false);
    expect(isHashedStaticPath('/pdf-viewer/pdfjs/cmaps/90ms-RKSJ-H.bcmap')).toBe(false);
    expect(isHashedStaticPath('/pdf-viewer/pdfjs/build/pdf.worker.mjs')).toBe(false);
    // /assets/ の下でなければ、8 字の hash の形でも付けぬ
    expect(isHashedStaticPath('/pdf-viewer/assets/chunk-CgmABjMJ.js')).toBe(false);
    expect(isHashedStaticPath('/other/chunk-CgmABjMJ.js')).toBe(false);
  });

  it('/assets/ の下でも、名前に hash の形が無ければ当たらぬ', () => {
    expect(isHashedStaticPath('/assets/')).toBe(false);
    expect(isHashedStaticPath('/assets/app.js')).toBe(false);
    expect(isHashedStaticPath('/assets/chunks/chunk-short.js')).toBe(false);
    expect(isHashedStaticPath('/assets/chunks/chunk-CgmABjMJ')).toBe(false);
  });
});

describe('immutableStaticHeaders', () => {
  const HASHED = 'http://localhost/assets/chunks/chunk-CgmABjMJ.js';
  const js = (init?: ResponseInit) =>
    new Response('export {}', {
      headers: { 'Content-Type': 'text/javascript; charset=utf-8', ETag: 'W/"1"' },
      ...init,
    });

  it('hash を持つ file の 200 に、1 年の immutable を付ける', async () => {
    const res = await immutableStaticHeaders(new Request(HASHED), () => js());

    expect(res.status).toBe(200);
    expect(res.headers.get('Cache-Control')).toBe('public, max-age=31536000, immutable');
    expect(IMMUTABLE_CACHE_CONTROL).toBe('public, max-age=31536000, immutable');
    expect(res.headers.get('ETag')).toBe('W/"1"');
    expect(await res.text()).toBe('export {}');
  });

  it('HEAD、Range の 206、条件付きの 304 にも付ける', async () => {
    const head = await immutableStaticHeaders(new Request(HASHED, { method: 'HEAD' }), () => js());
    expect(head.headers.get('Cache-Control')).toBe(IMMUTABLE_CACHE_CONTROL);

    const partial = await immutableStaticHeaders(new Request(HASHED), () =>
      js({ status: 206, headers: { 'Content-Range': 'bytes 0-3/9' } }),
    );
    expect(partial.headers.get('Cache-Control')).toBe(IMMUTABLE_CACHE_CONTROL);
    expect(partial.headers.get('Content-Range')).toBe('bytes 0-3/9');

    const notModified = await immutableStaticHeaders(
      new Request(HASHED, { headers: { 'If-None-Match': 'W/"1"' } }),
      () => new Response(null, { status: 304, headers: { ETag: 'W/"1"' } }),
    );
    expect(notModified.status).toBe(304);
    expect(notModified.headers.get('Cache-Control')).toBe(IMMUTABLE_CACHE_CONTROL);
  });

  it('404 には付けぬ（後でその名の file が置かれても、古い 404 が残らぬように）', async () => {
    const res = await immutableStaticHeaders(
      new Request('http://localhost/assets/chunks/chunk-NoSuchFl.js'),
      () => new Response('not found', { status: 404 }),
    );

    expect(res.status).toBe(404);
    expect(res.headers.get('Cache-Control')).toBeNull();
  });

  it('500 や 301 にも付けぬ', async () => {
    for (const status of [301, 403, 416, 500]) {
      const res = await immutableStaticHeaders(
        new Request(HASHED),
        () => new Response(null, { status }),
      );
      expect(res.headers.get('Cache-Control')).toBeNull();
    }
  });

  it('無い file に SSR が HTML を 200 で返した時には付けぬ', async () => {
    const res = await immutableStaticHeaders(
      new Request(HASHED),
      () =>
        new Response('<html></html>', { headers: { 'Content-Type': 'text/html;charset=utf-8' } }),
    );

    expect(res.headers.get('Cache-Control')).toBeNull();
  });

  it('hash を持たぬ道には付けぬ（HTML・/sw.js・favicon・manifest・/pdf-viewer/）', async () => {
    for (const path of [
      '/',
      '/sw.js',
      '/favicon-16.png',
      '/manifest.webmanifest',
      '/pdf-viewer/viewer.js',
      '/fonts/twemoji/twemoji-17.0.3.woff2',
    ]) {
      const res = await immutableStaticHeaders(new Request(`http://localhost${path}`), () => js());
      expect(res.headers.get('Cache-Control'), path).toBeNull();
    }
  });

  it('GET と HEAD 以外には付けぬ', async () => {
    const res = await immutableStaticHeaders(new Request(HASHED, { method: 'POST' }), () => js());

    expect(res.headers.get('Cache-Control')).toBeNull();
  });

  it('応答が既に Cache-Control を持つ時は、それを残す', async () => {
    const res = await immutableStaticHeaders(new Request(HASHED), () =>
      js({ headers: { 'Content-Type': 'text/javascript', 'Cache-Control': 'no-store' } }),
    );

    expect(res.headers.get('Cache-Control')).toBe('no-store');
  });

  it('Content-Encoding・Vary・ETag・Content-Type には触れぬ', async () => {
    const res = await immutableStaticHeaders(
      new Request(HASHED),
      () =>
        new Response('x', {
          headers: {
            'Content-Type': 'text/javascript; charset=utf-8',
            'Content-Encoding': 'br',
            Vary: 'Accept-Encoding',
            ETag: 'W/"1-br"',
          },
        }),
    );

    expect(res.headers.get('Content-Encoding')).toBe('br');
    expect(res.headers.get('Vary')).toBe('Accept-Encoding');
    expect(res.headers.get('ETag')).toBe('W/"1-br"');
    expect(res.headers.get('Content-Type')).toBe('text/javascript; charset=utf-8');
  });

  it('応答に直に書き足し、body を包み直さぬ', async () => {
    const original = js();
    const res = await immutableStaticHeaders(new Request(HASHED), () => original);

    expect(res).toBe(original);
  });

  it('header が書き換えられぬ応答の時だけ、body と header を保って包み直す', async () => {
    const original = js();
    original.headers.set = () => {
      throw new TypeError('immutable');
    };
    const res = await immutableStaticHeaders(new Request(HASHED), () => original);

    expect(res).not.toBe(original);
    expect(res.status).toBe(200);
    expect(res.headers.get('Cache-Control')).toBe(IMMUTABLE_CACHE_CONTROL);
    expect(res.headers.get('ETag')).toBe('W/"1"');
    expect(await res.text()).toBe('export {}');
  });
});
