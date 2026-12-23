import { describe, expect, it } from 'vitest';

import {
  PDF_VIEWER_PAGE,
  pdfViewerCsp,
  pdfViewerHeaders,
  pdfViewerStaticHeaders,
} from '../pdf-viewer-headers';

const HOST = 'task.example:3000';

describe('pdfViewerHeaders', () => {
  it('viewer の外の道には何も付けない', () => {
    expect(pdfViewerHeaders('/')).toBeNull();
    expect(pdfViewerHeaders('/api/v1/auth/me')).toBeNull();
    expect(pdfViewerHeaders('/assets/app.js')).toBeNull();
    expect(pdfViewerHeaders('/pdf-viewer')).toBeNull();
  });

  it('null の origin の viewer が読めるよう CORS を許し、sniff を止める', () => {
    const headers = pdfViewerHeaders('/pdf-viewer/pdfjs/cmaps/90ms-RKSJ-H.bcmap');
    expect(headers?.['Access-Control-Allow-Origin']).toBe('*');
    expect(headers?.['X-Content-Type-Options']).toBe('nosniff');
    expect(headers?.['Content-Security-Policy']).toBeUndefined();
  });

  it('拡張子から Content-Type を決める（本番の静的な配りが知らぬ物）', () => {
    expect(pdfViewerHeaders('/pdf-viewer/pdfjs/wasm/openjpeg.wasm')?.['Content-Type']).toBe(
      'application/wasm',
    );
    expect(pdfViewerHeaders('/pdf-viewer/pdfjs/pdf.min.mjs')?.['Content-Type']).toBe(
      'text/javascript; charset=utf-8',
    );
    expect(pdfViewerHeaders('/pdf-viewer/pdfjs/cmaps/UniJIS-UTF16-H.bcmap')?.['Content-Type']).toBe(
      'application/octet-stream',
    );
  });

  it('viewer の頁にだけ CSP を付ける', () => {
    expect(pdfViewerHeaders(PDF_VIEWER_PAGE, HOST)?.['Content-Security-Policy']).toBe(
      pdfViewerCsp(HOST),
    );
    expect(pdfViewerHeaders('/pdf-viewer/viewer.js')?.['Content-Security-Policy']).toBeUndefined();
  });
});

describe('pdfViewerCsp', () => {
  const csp = pdfViewerCsp(HOST);
  const directives = new Map(
    csp.split('; ').map((part) => {
      const [name, ...values] = part.split(' ');
      return [name, values.join(' ')] as const;
    }),
  );

  it('origin を null に保ち、allow-same-origin を付けない', () => {
    expect(directives.get('sandbox')).toBe('allow-scripts');
    expect(csp).not.toContain('allow-same-origin');
  });

  it('何も許さぬ所から始め、script と通信をこの server だけに絞る', () => {
    expect(directives.get('default-src')).toBe("'none'");
    expect(directives.get('script-src')).toBe("'self' 'wasm-unsafe-eval'");
    expect(directives.get('frame-ancestors')).toBe("'self'");
  });

  it('通信は、この server の pdfjs の置き場だけ（task の API には接続させぬ。self も使わぬ）', () => {
    // scheme を明示する（scheme の無い host の指名を、WebKit は合致させぬ）。TLS を手前で終える配備に備え、両方
    expect(directives.get('connect-src')).toBe(
      'http://task.example:3000/pdf-viewer/pdfjs/ https://task.example:3000/pdf-viewer/pdfjs/',
    );
    expect(pdfViewerCsp('[::1]:3000')).toContain(
      'connect-src http://[::1]:3000/pdf-viewer/pdfjs/ ',
    );
    expect(pdfViewerCsp('localhost')).toContain('connect-src http://localhost/pdf-viewer/pdfjs/ ');
  });

  it('Host が安全な形でなければ self に戻し、CSP に混ぜぬ', () => {
    for (const host of [
      null,
      '',
      'a b',
      'a;b',
      "a'b",
      'a,b',
      'evil.example; script-src *',
      'a/b',
    ]) {
      const connect = pdfViewerCsp(host)
        .split('; ')
        .find((part) => part.startsWith('connect-src'));
      expect(connect).toBe("connect-src 'self'");
      expect(pdfViewerCsp(host)).not.toContain('evil.example');
    }
  });

  it('文字列の実行・inline の script・外の host を許さぬ', () => {
    expect(csp).not.toContain("'unsafe-eval'");
    expect(csp).not.toContain("'unsafe-inline'");
    expect(csp).not.toContain('*');
    // 通信の許しは、この server の host だけ（他の host は出ぬ）
    expect(csp.match(/https?:\/\/[^/ ]+/g)?.every((origin) => origin.endsWith(HOST))).toBe(true);
  });
});

describe('pdfViewerStaticHeaders', () => {
  const request = (path: string) => new Request(`http://localhost${path}`);

  it('viewer の外の道の応答は、そのまま返す', async () => {
    const response = new Response('x');
    expect(await pdfViewerStaticHeaders(request('/'), () => response)).toBe(response);
  });

  it('header は応答に直に足し、body を包み直さぬ（包み直すと本番の server が例外を log に残す）', async () => {
    const original = new Response('bytes', {
      headers: { 'Content-Type': 'application/octet-stream' },
    });
    const response = await pdfViewerStaticHeaders(
      request('/pdf-viewer/pdfjs/wasm/openjpeg.wasm'),
      () => original,
    );
    expect(response).toBe(original);
    expect(response.headers.get('Content-Type')).toBe('application/wasm');
  });

  it('header が書き換えられぬ応答は、包み直して返す', async () => {
    const original = new Response('bytes', {
      headers: { 'Content-Type': 'application/octet-stream' },
    });
    original.headers.set = () => {
      throw new TypeError('immutable');
    };
    const response = await pdfViewerStaticHeaders(
      request('/pdf-viewer/pdfjs/wasm/openjpeg.wasm'),
      () => original,
    );
    expect(response).not.toBe(original);
    expect(response.headers.get('Content-Type')).toBe('application/wasm');
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*');
    expect(await response.text()).toBe('bytes');
  });

  it('見つかった file に header を足し、中身は変えない', async () => {
    const response = await pdfViewerStaticHeaders(
      request('/pdf-viewer/pdfjs/wasm/openjpeg.wasm'),
      () => new Response('bytes', { headers: { 'Content-Type': 'application/octet-stream' } }),
    );
    expect(response.headers.get('Content-Type')).toBe('application/wasm');
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*');
    expect(await response.text()).toBe('bytes');
  });

  it('viewer の頁には CSP を付ける', async () => {
    const response = await pdfViewerStaticHeaders(
      new Request(`http://${HOST}${PDF_VIEWER_PAGE}`),
      () => new Response('<html></html>', { headers: { 'Content-Type': 'text/html' } }),
    );
    expect(response.headers.get('Content-Security-Policy')).toBe(pdfViewerCsp(HOST));
  });

  it('無い file（404）や、SSR が返した HTML には触らない', async () => {
    const missing = new Response('no', { status: 404 });
    expect(await pdfViewerStaticHeaders(request('/pdf-viewer/pdfjs/none.mjs'), () => missing)).toBe(
      missing,
    );
    const page = new Response('<html></html>', { headers: { 'Content-Type': 'text/html' } });
    expect(await pdfViewerStaticHeaders(request('/pdf-viewer/pdfjs/none.mjs'), () => page)).toBe(
      page,
    );
  });

  it('304 には Content-Type を付けぬ', async () => {
    const response = await pdfViewerStaticHeaders(
      request('/pdf-viewer/pdfjs/pdf.min.mjs'),
      () => new Response(null, { status: 304 }),
    );
    expect(response.status).toBe(304);
    expect(response.headers.get('Content-Type')).toBeNull();
    expect(response.headers.get('Access-Control-Allow-Origin')).toBe('*');
  });
});
