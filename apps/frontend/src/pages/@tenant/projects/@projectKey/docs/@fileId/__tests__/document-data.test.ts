// ドキュメント詳細の SSR data（TASK-657）。本文の取得をテナントの解決と並べて始め、
// メタの確認（.md）までは本文を読まず、どの出口でも本文の取得を止めて解放することを確かめる。
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PageContextServer } from 'vike/types';

vi.mock('@/lib/markup-renderer', () => ({
  renderDescription: vi.fn(async (body: string) => `<p>${body}</p>`),
}));

import { data } from '../+data';

const TENANT_UUID = '11111111-2222-3333-4444-555555555555';
const FILE_UUID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';

type Deferred = { resolve: (response: Response) => void; reject: (error: unknown) => void };

/** URL ごとに保留する fetch。始まった順と、渡された signal を記録する */
function stubDeferredFetch() {
  const started: string[] = [];
  const pending = new Map<string, Deferred>();
  const signals = new Map<string, AbortSignal>();
  vi.stubGlobal(
    'fetch',
    vi.fn(
      (input: RequestInfo | URL, init?: RequestInit) =>
        new Promise<Response>((resolve, reject) => {
          const url = input.toString();
          const key = url.endsWith('/content')
            ? 'content'
            : url.endsWith('/v1/tenants')
              ? 'tenants'
              : 'meta';
          started.push(key);
          if (init?.signal) signals.set(key, init.signal);
          init?.signal?.addEventListener('abort', () => reject(init.signal?.reason));
          pending.set(key, { resolve, reject });
        }),
    ),
  );
  const settle = async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  };
  return { started, pending, signals, settle };
}

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status });
}

/** 読まれたか・解放されたかを見られる本文 */
function trackedText(text: string, status = 200) {
  const state = { cancelled: false, read: false };
  const stream = new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(text));
    },
    cancel() {
      state.cancelled = true;
    },
  });
  const response = new Response(stream, { status });
  const text_ = response.text.bind(response);
  response.text = () => {
    state.read = true;
    return text_();
  };
  return { response, state };
}

function context(fileId = FILE_UUID): PageContextServer {
  return {
    routeParams: { tenant: 'acme', fileId },
    headers: { cookie: 'session=1' },
  } as unknown as PageContextServer;
}

const tenants = () => json([{ id: TENANT_UUID, display_id: 'acme' }]);
const markdownMeta = () =>
  json({ id: FILE_UUID, name: 'notes.md', mime_type: 'text/markdown', folder_id: null });

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('ドキュメント詳細の SSR data', () => {
  it('テナントの解決を待たずに本文を始め、メタはテナントの解決の後に始める', async () => {
    const backend = stubDeferredFetch();
    const result = data(context());
    await backend.settle();
    expect(backend.started).toEqual(['content', 'tenants']);

    backend.pending.get('tenants')!.resolve(tenants());
    await backend.settle();
    expect(backend.started).toEqual(['content', 'tenants', 'meta']);

    backend.pending.get('meta')!.resolve(markdownMeta());
    backend.pending.get('content')!.resolve(new Response('# 見出し'));
    await expect(result).resolves.toEqual({
      descriptionHtml: '<p># 見出し</p>',
      descriptionSource: '# 見出し',
      title: 'notes',
    });
  });

  it('UUID でない fileId では何も取りに行かない', async () => {
    const backend = stubDeferredFetch();
    await expect(data(context('not-a-uuid'))).resolves.toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      title: null,
    });
    expect(backend.started).toEqual([]);
  });

  it('テナントが無ければ本文を止め、届いていた本文は読まずに解放する', async () => {
    const backend = stubDeferredFetch();
    const result = data(context());
    await backend.settle();
    const body = trackedText('秘密');
    backend.pending.get('content')!.resolve(body.response);
    backend.pending.get('tenants')!.resolve(json([]));
    await expect(result).resolves.toMatchObject({ descriptionHtml: null, title: null });
    await backend.settle();
    expect(backend.signals.get('content')!.aborted).toBe(true);
    expect(body.state.read).toBe(false);
    expect(body.state.cancelled).toBe(true);
  });

  it('メタが 404 や .md 以外なら本文を読まない', async () => {
    for (const meta of [
      json({}, 404),
      json({ id: FILE_UUID, name: 'a.png', mime_type: 'image/png', folder_id: null }),
    ]) {
      const backend = stubDeferredFetch();
      const result = data(context());
      await backend.settle();
      const body = trackedText('本文');
      backend.pending.get('content')!.resolve(body.response);
      backend.pending.get('tenants')!.resolve(tenants());
      await backend.settle();
      backend.pending.get('meta')!.resolve(meta);
      await expect(result).resolves.toMatchObject({ descriptionHtml: null, title: null });
      await backend.settle();
      expect(body.state.read).toBe(false);
      expect(body.state.cancelled).toBe(true);
      vi.unstubAllGlobals();
    }
  });

  it('本文が ok でなければ title だけを返し、その本文も解放する', async () => {
    const backend = stubDeferredFetch();
    const result = data(context());
    await backend.settle();
    const body = trackedText('error page', 500);
    backend.pending.get('content')!.resolve(body.response);
    backend.pending.get('tenants')!.resolve(tenants());
    await backend.settle();
    backend.pending.get('meta')!.resolve(markdownMeta());
    await expect(result).resolves.toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      title: 'notes',
    });
    expect(body.state.cancelled).toBe(true);
  });

  it('本文の取得が拒否されても未処理の rejection を残さず title を返す', async () => {
    const unhandled = vi.fn();
    process.on('unhandledRejection', unhandled);
    try {
      const backend = stubDeferredFetch();
      const result = data(context());
      await backend.settle();
      backend.pending.get('content')!.reject(new TypeError('network'));
      await backend.settle();
      backend.pending.get('tenants')!.resolve(tenants());
      await backend.settle();
      backend.pending.get('meta')!.resolve(markdownMeta());
      await expect(result).resolves.toEqual({
        descriptionHtml: null,
        descriptionSource: null,
        title: 'notes',
      });
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      process.off('unhandledRejection', unhandled);
    }
  });

  it('空の本文と上限を超える本文は描画しない', async () => {
    for (const text of ['', 'x'.repeat(65_537)]) {
      const backend = stubDeferredFetch();
      const result = data(context());
      await backend.settle();
      backend.pending.get('content')!.resolve(new Response(text));
      backend.pending.get('tenants')!.resolve(tenants());
      await backend.settle();
      backend.pending.get('meta')!.resolve(markdownMeta());
      await expect(result).resolves.toEqual({
        descriptionHtml: null,
        descriptionSource: null,
        title: 'notes',
      });
      vi.unstubAllGlobals();
    }
  });

  it('上限を超える本文は最後まで読まずに解放し、title だけを返す', async () => {
    const backend = stubDeferredFetch();
    const result = data(context());
    await backend.settle();
    // 1 MiB を超える本文（Content-Length なし）を 16 KiB ずつ出す
    const bytes = new TextEncoder().encode('あ'.repeat(400_000));
    const state = { read: 0, cancelled: false };
    let offset = 0;
    const stream = new ReadableStream<Uint8Array>({
      pull(controller) {
        if (offset >= bytes.length) return controller.close();
        const chunk = bytes.slice(offset, offset + 16 * 1024);
        offset += chunk.length;
        state.read += chunk.length;
        controller.enqueue(chunk);
      },
      cancel() {
        state.cancelled = true;
      },
    });
    backend.pending.get('content')!.resolve(new Response(stream));
    backend.pending.get('tenants')!.resolve(tenants());
    await backend.settle();
    backend.pending.get('meta')!.resolve(markdownMeta());
    await expect(result).resolves.toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      title: 'notes',
    });
    expect(state.cancelled).toBe(true);
    expect(state.read).toBeLessThan(bytes.length);
  });

  it('3 秒の予算を超えたら EMPTY に倒し、本文の取得も止める', async () => {
    vi.useFakeTimers();
    const backend = stubDeferredFetch();
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {});
    const result = data(context());
    await vi.advanceTimersByTimeAsync(3000);
    await expect(result).resolves.toEqual({
      descriptionHtml: null,
      descriptionSource: null,
      title: null,
    });
    expect(backend.signals.get('content')!.aborted).toBe(true);
    errors.mockRestore();
  });
});
