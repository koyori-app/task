import { describe, expect, it } from 'vitest';

import {
  isOfficeViewerHost,
  officeViewerCsp,
  officeViewerDecision,
  officeViewerStaticHeaders,
  parentHostOf,
} from '../office-viewer-headers';

const TASK = 'task.example:3000';
const OFFICE = 'office-viewer.task.example:3000';
const PAGE = '/office-viewer/0.8.13/index.html';

describe('isOfficeViewerHost', () => {
  it('名の頭が office-viewer. の host だけ（指定が無い時）', () => {
    expect(isOfficeViewerHost(OFFICE, undefined)).toBe(true);
    expect(isOfficeViewerHost(TASK, undefined)).toBe(false);
    expect(isOfficeViewerHost('office-viewer.', undefined)).toBe(false);
    expect(isOfficeViewerHost(null, undefined)).toBe(false);
    // CSP に混ぜられぬ形は office の host と見なさぬ
    expect(isOfficeViewerHost('office-viewer.x; script-src *', undefined)).toBe(false);
  });

  it('OFFICE_VIEWER_HOST があれば、それとだけ比べる', () => {
    expect(isOfficeViewerHost('viewer.example', 'viewer.example')).toBe(true);
    expect(isOfficeViewerHost(OFFICE, 'viewer.example')).toBe(false);
  });

  it('親（task の host）は office-viewer. を外した物', () => {
    expect(parentHostOf(OFFICE, undefined)).toBe(TASK);
    expect(parentHostOf('viewer.example', 'task.example')).toBe('task.example');
  });
});

describe('officeViewerDecision', () => {
  it('task の host では、普段の頁は通し、/office-viewer/ は断る（同じ origin で editor を開かせぬ）', () => {
    expect(officeViewerDecision(TASK, '/')).toEqual({ kind: 'pass' });
    expect(officeViewerDecision(TASK, '/api/v1/auth/me')).toEqual({ kind: 'pass' });
    expect(officeViewerDecision(TASK, PAGE)).toEqual({ kind: 'reject' });
  });

  it('office の host では、/office-viewer/ の外（頁・API）を断る', () => {
    expect(officeViewerDecision(OFFICE, '/')).toEqual({ kind: 'reject' });
    expect(officeViewerDecision(OFFICE, '/api/v1/auth/me')).toEqual({ kind: 'reject' });
    expect(officeViewerDecision(OFFICE, '/office-viewer/../api')).toEqual({ kind: 'reject' });
  });

  it('editor の頁に CSP を付け、版ごとの dir は長く cache する', () => {
    const decision = officeViewerDecision(OFFICE, PAGE);
    expect(decision.kind).toBe('serve');
    if (decision.kind !== 'serve') return;
    expect(decision.headers['Content-Security-Policy']).toBe(officeViewerCsp(TASK));
    expect(decision.headers['Cache-Control']).toBe('public, max-age=31536000, immutable');
    expect(decision.headers['X-Content-Type-Options']).toBe('nosniff');
  });

  it('wasm は application/wasm、字体の一覧は版の外ゆえ cache を毎回確かめる', () => {
    const wasm = officeViewerDecision(OFFICE, '/office-viewer/0.8.13/pkg/ibis_office_app_bg.wasm');
    expect(wasm.kind === 'serve' && wasm.headers['Content-Type']).toBe('application/wasm');
    expect(wasm.kind === 'serve' && wasm.headers['Content-Security-Policy']).toBeUndefined();
    const list = officeViewerDecision(OFFICE, '/office-viewer/resources/font-list.txt');
    expect(list.kind === 'serve' && list.headers['Cache-Control']).toBe('no-cache');
  });
});

describe('officeViewerCsp', () => {
  it('script は自分と wasm だけ、通信は自分だけ、親は task の host だけ', () => {
    const csp = officeViewerCsp(TASK);
    expect(csp).toContain("script-src 'self' 'wasm-unsafe-eval'");
    expect(csp).not.toContain("'unsafe-eval'");
    expect(csp).toContain("connect-src 'self'");
    expect(csp).toContain(`frame-ancestors http://${TASK} https://${TASK}`);
    expect(csp).toContain("form-action 'none'");
  });

  it('親が分からねば、どこにも枠に入れさせぬ', () => {
    expect(officeViewerCsp(null)).toContain("frame-ancestors 'none'");
  });
});

describe('officeViewerStaticHeaders', () => {
  const request = (host: string, path: string) =>
    new Request(`http://${host}${path}`, { headers: { host } });

  it('office の host の /office-viewer/ の外は、次（SSR・API）へ渡さず 404', async () => {
    let called = false;
    const response = await officeViewerStaticHeaders(request(OFFICE, '/'), () => {
      called = true;
      return new Response('page');
    });
    expect(response.status).toBe(404);
    expect(called).toBe(false);
  });

  it('配る file に header を足し、cookie を出さぬ', async () => {
    const response = await officeViewerStaticHeaders(
      request(OFFICE, PAGE),
      () =>
        new Response('<html></html>', {
          status: 200,
          headers: { 'Content-Type': 'text/html', 'Set-Cookie': 'x=1' },
        }),
    );
    expect(response.status).toBe(200);
    expect(response.headers.get('Content-Security-Policy')).toBe(officeViewerCsp(TASK));
    expect(response.headers.get('Set-Cookie')).toBeNull();
  });

  it('無い file に返った SSR の画面は 404 に替える', async () => {
    const response = await officeViewerStaticHeaders(
      request(OFFICE, '/office-viewer/0.8.13/missing.js'),
      () => new Response('<html>not found page</html>', { status: 404 }),
    );
    expect(response.status).toBe(404);
  });

  it('task の host の普段の頁には触れぬ', async () => {
    const response = await officeViewerStaticHeaders(
      request(TASK, '/'),
      () => new Response('page', { status: 200 }),
    );
    expect(await response.text()).toBe('page');
    expect(response.headers.get('Content-Security-Policy')).toBeNull();
  });
});
