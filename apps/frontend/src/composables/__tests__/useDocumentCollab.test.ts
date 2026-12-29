import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, defineComponent, ref } from 'vue';
import * as Y from 'yjs';

import { toInitialState, toMarkdown } from '@/lib/documents/editor/codec';
import { SCHEMA_VERSION } from '@/lib/documents/editor/schema';
import {
  holdSessionRedirect,
  redirectToSignIn,
  sessionExpired,
  sessionRedirectOnHold,
  sessionRestored,
} from '@/lib/api-vue-query';
import {
  createCollabSession,
  fitsKeepalive,
  fromBase64,
  toBase64,
  useDocumentCollab,
  type CollabSession,
} from '../useDocumentCollab';

const codec = { toInitialState, toMarkdown };
const FILE = {
  id: 'file-1',
  name: 'a.md',
  size: 6,
  mime_type: 'text/markdown',
  url: '/v1/drive/files/file-1/content',
  folder_id: 'root',
  created_at: '2026-12-01T00:00:00Z',
  updated_at: '2026-12-01T00:00:00Z',
  etag: '"e0"',
};

class FakeEventSource {
  readyState = 0;
  closed = false;
  private listeners = new Map<string, ((event: MessageEvent) => void)[]>();
  constructor(
    readonly url: string,
    private server: FakeServer,
  ) {
    server.sources.push(this);
  }
  addEventListener(name: string, listener: (event: MessageEvent) => void) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  emit(name: string, data: unknown = {}) {
    if (this.closed) return;
    for (const listener of this.listeners.get(name) ?? []) {
      listener(new MessageEvent(name, { data: JSON.stringify(data) }));
    }
  }
  open() {
    this.readyState = 1;
    this.emit('open');
  }
  /** 切れて、ブラウザが再接続を待っている */
  drop() {
    this.readyState = 0;
    this.emit('error');
  }
  close() {
    this.closed = true;
    this.readyState = 2;
    this.server.sources = this.server.sources.filter((source) => source !== this);
  }
}

type Route = 'get' | 'init' | 'updates' | 'awareness' | 'flush' | 'content' | 'me';

/** 通信を打ち切られたら、本物の fetch と同じく失敗にする */
function abortable(held: Promise<void> | undefined, signal: AbortSignal) {
  if (!held) return;
  return Promise.race([
    held,
    new Promise<never>((_, reject) =>
      signal.addEventListener('abort', () => reject(signal.reason as Error)),
    ),
  ]);
}

/** サーバーの代役。seq を振って全員の SSE へ流す */
class FakeServer {
  state: Uint8Array | null = null;
  updates: Uint8Array[] = [];
  epoch = 'epoch-1';
  schema = SCHEMA_VERSION;
  seq = 0;
  flushedSeq = 0;
  body = 'hello\n';
  sources: FakeEventSource[] = [];
  calls: { route: Route; body: unknown; user: string | null }[] = [];
  /** 今の Cookie の利用者。null なら比べない（セッションごとに別のブラウザとして扱う） */
  cookie: string | null = null;
  /** 文書を書けない利用者 */
  forbidden = new Set<string>();
  /** `X-Collab-User` を付けずに届いた共同編集の要求（付け忘れの回帰ガード。afterEach で見る） */
  unclaimed: Route[] = [];
  /** 次の要求の応答を差し替える（null は通信の失敗。message を見る試験は物で渡す） */
  overrides = new Map<Route, (number | null | { status: number; message: string })[]>();
  /** 経路ごとの応答までの時間（ms）。待った後で overrides と epoch を見る */
  latency = new Map<Route, number>();
  /**
   * 受理した要求の ID と、そのとき振った seq。`request_id` と `client_id` が揃った要求だけを記録する。
   * 同じ ID の再送は預からず、この seq で中継し直して返す
   */
  requests = new Map<string, number>();
  /** 1 回の更新と、状態 + 更新の合計の上限（バイト）。超えたら 413。記録に当たった再送では数えない */
  maxUpdateBytes = Infinity;
  maxStateBytes = Infinity;
  private held = new Map<Route, Promise<void>>();
  private heldReplies = new Map<Route, Promise<void>>();

  /** 次の要求の応答を、戻り値を呼ぶまで止める。離した後で overrides と epoch を見る */
  hold(route: Route) {
    let release!: () => void;
    this.held.set(route, new Promise((resolve) => (release = resolve)));
    return release;
  }

  /** 次の要求の応答を届いた時点の状態で作り、返すのだけを戻り値を呼ぶまで止める（古い応答を作る） */
  holdReply(route: Route) {
    let release!: () => void;
    this.heldReplies.set(route, new Promise((resolve) => (release = resolve)));
    return release;
  }

  merged() {
    return Y.mergeUpdates([this.state!, ...this.updates]);
  }

  /** 状態と、預かった更新の合計（サーバーは重複した更新の長さもそのまま足す） */
  bytes() {
    return this.updates.reduce((sum, update) => sum + update.length, this.state?.length ?? 0);
  }

  collab() {
    return this.state
      ? {
          epoch: this.epoch,
          schema: this.schema,
          state: toBase64(this.merged()),
          seq: this.seq,
          flushed_seq: this.flushedSeq,
        }
      : null;
  }

  /** 外部の本文更新（状態を消して reset を流す）。deliver が偽なら、SSE が切れていて届かない */
  externalUpdate(body: string, deliver = true) {
    this.body = body;
    this.state = null;
    this.updates = [];
    this.requests.clear();
    this.seq = 0;
    this.flushedSeq = 0;
    this.epoch = `epoch-${Math.random()}`;
    if (!deliver) return;
    for (const source of [...this.sources]) source.emit('reset', { kind: 'reset' });
  }

  route(request: Request): Route {
    const path = new URL(request.url).pathname;
    if (path.endsWith('/auth/me')) return 'me';
    if (path.endsWith('/content')) return 'content';
    if (path.endsWith('/collab/updates')) return 'updates';
    if (path.endsWith('/collab/awareness')) return 'awareness';
    if (path.endsWith('/collab/flush')) return 'flush';
    return request.method === 'GET' ? 'get' : 'init';
  }

  fetch = async (input: Request | string): Promise<Response> => {
    const request = input as Request;
    const route = this.route(request);
    const heldReply = this.heldReplies.get(route);
    this.heldReplies.delete(route);
    const response = await this.respond(request, route);
    await abortable(heldReply, request.signal);
    return response;
  };

  private async respond(request: Request, route: Route): Promise<Response> {
    const body = request.method === 'POST' ? await request.json() : null;
    const user = request.headers.get('X-Collab-User');
    const collab = route !== 'me' && route !== 'content';
    if (collab && !user) this.unclaimed.push(route);
    this.calls.push({ route, body, user });
    const delay = this.latency.get(route);
    if (delay) await new Promise((resolve) => setTimeout(resolve, delay));
    const held = this.held.get(route);
    this.held.delete(route);
    await abortable(held, request.signal);
    // 200 は差し替えずに通す
    const override = this.overrides.get(route);
    if (override?.length) {
      const next = override.shift()!;
      if (next === null) throw new TypeError('Failed to fetch');
      if (next !== 200) {
        const { status, message } =
          typeof next === 'number' ? { status: next, message: 'x' } : next;
        return Response.json({ message }, { status });
      }
    }
    if (collab && this.cookie) {
      // 本物と同じく、利用者の照合は認可より先
      if (user && user !== this.cookie) {
        return Response.json({ message: 'collab-user-mismatch' }, { status: 403 });
      }
      if (this.forbidden.has(this.cookie)) {
        return Response.json({ message: 'forbidden' }, { status: 403 });
      }
    }
    switch (route) {
      case 'me':
        return Response.json({ id: this.cookie ?? 'user-1' });
      case 'content':
        // 本番の Cloudflare は圧縮時に ETag を弱める。init はこれでなく GET の JSON の etag を送る
        return new Response(this.body, { headers: { ETag: 'W/"e0"' } });
      case 'get':
        return Response.json({ collab: this.collab(), file: FILE });
      case 'init': {
        const { state, schema } = body as { state: string; schema: number };
        if (!this.state) {
          this.state = fromBase64(state);
          this.schema = schema;
        }
        return Response.json(this.collab());
      }
      case 'updates': {
        const { epoch, update, request_id, client_id } = body as {
          epoch: string;
          update: string;
          request_id?: string;
          client_id?: string;
        };
        if (epoch !== this.epoch || !this.state) return Response.json({}, { status: 409 });
        // 本物と同じく、両方が揃った要求だけを冪等にする
        const key = typeof client_id === 'string' ? request_id : undefined;
        const done = key === undefined ? undefined : this.requests.get(key);
        if (done !== undefined) {
          for (const source of [...this.sources]) {
            source.emit('update', { epoch: this.epoch, seq: done, data: update });
          }
          return Response.json({ seq: done });
        }
        const bytes = fromBase64(update);
        if (
          bytes.length > this.maxUpdateBytes ||
          this.bytes() + bytes.length > this.maxStateBytes
        ) {
          return Response.json({ message: 'content-too-large' }, { status: 413 });
        }
        this.updates.push(bytes);
        this.seq += 1;
        const seq = this.seq;
        if (key !== undefined) this.requests.set(key, seq);
        for (const source of [...this.sources]) {
          source.emit('update', { epoch: this.epoch, seq, data: update });
        }
        return Response.json({ seq });
      }
      case 'awareness':
        for (const source of [...this.sources]) source.emit('awareness', { data: body.update });
        return new Response(null, { status: 204 });
      case 'flush': {
        const { epoch, seq, markdown } = body as { epoch: string; seq: number; markdown: string };
        if (epoch !== this.epoch) return Response.json({}, { status: 409 });
        if (seq > this.flushedSeq) {
          this.flushedSeq = seq;
          this.body = markdown;
        }
        // ファイルの行と番号は別々に読まれるので、GET の行と揃うとは限らない
        const file = { ...FILE, name: 'flush.md', updated_at: '2026-12-02T00:00:00Z' };
        return Response.json({ file, flushed_seq: this.flushedSeq });
      }
    }
  }

  routes(route: Route) {
    return this.calls.filter((call) => call.route === route);
  }
}

class FakeVisibility {
  visibilityState: DocumentVisibilityState = 'visible';
  private listeners: (() => void)[] = [];
  addEventListener(_name: string, listener: () => void) {
    this.listeners.push(listener);
  }
  removeEventListener() {}
  set(state: DocumentVisibilityState) {
    this.visibilityState = state;
    for (const listener of this.listeners) listener();
  }
}

let server: FakeServer;
const sessions: CollabSession[] = [];

function open(
  options: {
    visibility?: FakeVisibility;
    id?: string;
    followSpread?: number;
    onChange?: () => void;
  } = {},
) {
  const flushed: (string | null)[] = [];
  const session = createCollabSession({
    tenantId: 'tenant-1',
    fileId: 'file-1',
    user: { id: options.id ?? 'user-a', name: options.id ?? 'A' },
    schemaVersion: SCHEMA_VERSION,
    loadCodec: async () => codec,
    apiBase: '/api',
    createEventSource: (url) => new FakeEventSource(url, server) as unknown as EventSource,
    visibility: options.visibility as unknown as Document,
    onChange: options.onChange,
    onFlushed: (markdown) => flushed.push(markdown),
    // 他の人の更新は、揺らぎを除いて 3 秒後（2 秒 + 1 秒）に flush する
    timing: { followSpread: options.followSpread ?? 0 },
  });
  sessions.push(session);
  return { session, flushed };
}

/** 最後に開いた SSE をつなぐ */
async function connectLast() {
  await vi.advanceTimersByTimeAsync(0);
  server.sources.at(-1)!.open();
  await vi.advanceTimersByTimeAsync(0);
}

function paragraphText(session: CollabSession) {
  return toMarkdown(session.snapshot.doc);
}

/** 手元の文書の末尾に段落を足す（エディタの入力の代わり） */
function type(session: CollabSession, text: string) {
  const fragment = session.snapshot.doc.getXmlFragment('default');
  const paragraph = new Y.XmlElement('paragraph');
  paragraph.insert(0, [new Y.XmlText(text)]);
  fragment.push([paragraph]);
}

/** 他の人が段落を足した更新を、サーバーが受理して流す。deliver が偽なら、SSE が切れていて届かない */
function typeAsOther(text: string, deliver = true) {
  const other = new Y.Doc();
  Y.applyUpdate(other, server.merged());
  const before = Y.encodeStateVector(other);
  const paragraph = new Y.XmlElement('paragraph');
  paragraph.insert(0, [new Y.XmlText(text)]);
  other.getXmlFragment('default').push([paragraph]);
  const update = Y.encodeStateAsUpdate(other, before);
  server.updates.push(update);
  server.seq += 1;
  if (!deliver) return;
  for (const source of [...server.sources]) {
    source.emit('update', { epoch: server.epoch, seq: server.seq, data: toBase64(update) });
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  server = new FakeServer();
  vi.stubGlobal('fetch', server.fetch);
});

afterEach(() => {
  for (const session of sessions.splice(0)) session.dispose();
  expect(server.unclaimed).toEqual([]);
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('createCollabSession', () => {
  it('GET /collab が 403 なら readonly で、SSE も POST /collab も呼ばない', async () => {
    // /me が通った後に送り直しても 403 なら、権限が無い
    server.overrides.set('get', [403, 403]);
    const { session } = open();
    await session.start();
    expect(server.routes('get')).toHaveLength(2);
    expect(session.snapshot.status).toBe('readonly');
    expect(server.sources).toHaveLength(0);
    expect(server.routes('init')).toHaveLength(0);
  });

  it('状態が無ければ本文から作って出し、synced になる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    expect(server.routes('init')).toHaveLength(1);
    expect(server.routes('init')[0]!.body).toMatchObject({ schema: SCHEMA_VERSION, etag: '"e0"' });
    expect(session.snapshot.status).toBe('synced');
    expect(paragraphText(session)).toBe('hello\n');
  });

  it('入力を送り、2 秒後に flush して保存済みになる', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    type(session, 'world');
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('updates')).toHaveLength(1);
    expect(server.routes('flush')).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(server.routes('flush')[0]!.body).toMatchObject({ seq: 1, markdown: 'hello\n\nworld\n' });
    expect(server.body).toBe('hello\n\nworld\n');
    expect(session.snapshot.saveState).toBe('saved');
    expect(flushed).toHaveLength(1);
    expect(session.hasUnsaved()).toBe(false);
  });

  it('入力が続いても 10 秒に 1 回は flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    for (let i = 0; i < 12; i += 1) {
      type(session, `t${i}`);
      await vi.advanceTimersByTimeAsync(1000);
    }
    expect(server.routes('flush').length).toBeGreaterThanOrEqual(1);
  });

  it('flush の最中に受理された入力も、flush が終わった後に flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.latency.set('flush', 3000);
    type(session, 'first');
    await vi.advanceTimersByTimeAsync(2000);
    // 1 回目の flush が応答を待っているあいだに入力する
    type(session, 'second');
    await vi.advanceTimersByTimeAsync(9000);
    expect(server.body).toContain('second');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('開いたとき seq > flushed_seq なら、すぐ flush する', async () => {
    server.state = toInitialState('hello\n');
    const other = new Y.Doc();
    Y.applyUpdate(other, server.state);
    const before = Y.encodeStateVector(other);
    const paragraph = new Y.XmlElement('paragraph');
    paragraph.insert(0, [new Y.XmlText('left over')]);
    other.getXmlFragment('default').push([paragraph]);
    server.updates.push(Y.encodeStateAsUpdate(other, before));
    server.seq = 1;
    const { session } = open();
    await session.start();
    await connectLast();
    expect(server.routes('flush')).toHaveLength(1);
    expect(server.body).toBe('hello\n\nleft over\n');
  });

  it('通信が失敗したら送信待ちを残し、間隔を空けて送り直す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [null, null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    expect(session.snapshot.saveState).toBe('unsaved');
    expect(session.hasUnsaved()).toBe(true);
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('updates')).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.routes('updates')).toHaveLength(3);
    expect(server.updates).toHaveLength(1);
    expect(session.snapshot.status).toBe('synced');
  });

  it.each(['updates', 'flush', 'get'] as const)(
    '%s の 5xx は通信の失敗と同じく送り直し、gone にしない',
    async (route) => {
      const { session } = open();
      if (route === 'get') server.overrides.set('get', [503]);
      await session.start();
      if (route === 'get') {
        expect(session.snapshot.status).toBe('connecting');
        await vi.advanceTimersByTimeAsync(1000);
      }
      await connectLast();
      if (route !== 'get') server.overrides.set(route, [503]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).not.toBe('gone');
      await vi.advanceTimersByTimeAsync(5000);
      expect(session.snapshot.status).toBe('synced');
      expect(server.body).toContain('x');
    },
  );

  it('画面を離れるときの送信は送信待ちを消さず、後の再送と重なっても文字は 1 回だけ入る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    session.leave();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.updates).toHaveLength(1);
    expect(session.hasUnsaved()).toBe(true);
    await vi.advanceTimersByTimeAsync(5000);
    // 再送は同じ要求 ID なので、サーバーは預かり直さない
    expect(server.routes('updates')).toHaveLength(3);
    expect(server.updates).toHaveLength(1);
    expect(server.body).toBe('hello\n\nx\n');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('画面を離れるときは、送信中の範囲と後の範囲を別の要求で、通常の送信と同じ ID で送る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const release = server.hold('updates');
    type(session, 'A');
    await vi.advanceTimersByTimeAsync(0);
    type(session, 'B');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('updates')).toHaveLength(1);
    session.leave();
    await vi.advanceTimersByTimeAsync(0);
    const sent = () =>
      server
        .routes('updates')
        .map((call) => call.body as { request_id: string; client_id: string });
    expect(sent()).toHaveLength(3);
    expect(sent()[1]!.request_id).toBe(sent()[0]!.request_id);
    expect(sent()[2]!.request_id).not.toBe(sent()[0]!.request_id);
    expect(sent()[0]!.client_id).toEqual(expect.stringMatching(/./));
    expect(new Set(sent().map((body) => body.client_id)).size).toBe(1);
    expect(server.updates).toHaveLength(2);
    expect(session.hasUnsaved()).toBe(true);
    // ページが残った: pump が A の応答を受け取り、B を離脱時と同じ ID で送る
    release();
    await vi.advanceTimersByTimeAsync(5000);
    expect(sent()).toHaveLength(4);
    expect(sent()[3]!.request_id).toBe(sent()[2]!.request_id);
    expect(server.updates).toHaveLength(2);
    expect(server.body).toBe('hello\n\nA\n\nB\n');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('画面を離れるときの keepalive の枠は、同時に送る要求の全部で分け合う', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.hold('updates');
    type(session, 'a'.repeat(30 * 1024));
    await vi.advanceTimersByTimeAsync(0);
    type(session, 'b'.repeat(30 * 1024));
    const keepalive: boolean[] = [];
    vi.stubGlobal('fetch', (request: Request) => {
      keepalive.push(request.keepalive);
      return server.fetch(request);
    });
    session.leave();
    await vi.advanceTimersByTimeAsync(0);
    // どちらも単独なら 60 KiB に収まるが、合わせると超える
    expect(keepalive).toEqual([true, false]);
  });

  it.each([
    ['409', 409],
    ['通信の失敗', null],
  ] as const)(
    '遅れて %s になった離脱送信は、新しい世代の送信に古い更新を混ぜない',
    async (_label, status) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set('updates', [null]);
      type(session, 'old');
      await vi.advanceTimersByTimeAsync(0);
      server.latency.set('updates', 3000);
      session.leave();
      await vi.advanceTimersByTimeAsync(0);
      server.latency.delete('updates');
      server.externalUpdate('external\n');
      await vi.advanceTimersByTimeAsync(0);
      expect(paragraphText(session)).toBe('external\n');
      // 遅れた離脱送信が、新しい世代のサーバーに届いて失敗する（409 は epoch の食い違い）
      if (status === null) server.overrides.set('updates', [null]);
      await vi.advanceTimersByTimeAsync(3000);
      expect(server.routes('updates').length).toBeGreaterThanOrEqual(2);

      const typed: Uint8Array[] = [];
      session.snapshot.doc.on('update', (update: Uint8Array) => typed.push(update));
      type(session, 'new');
      await vi.advanceTimersByTimeAsync(0);
      const sent = server.routes('updates').at(-1)!.body as { epoch: string; update: string };
      expect(sent.epoch).toBe(server.epoch);
      expect(sent.update).toBe(toBase64(typed[0]!));
      await vi.advanceTimersByTimeAsync(5000);
      expect(server.body).toBe('external\n\nnew\n');
    },
  );

  it('離脱送信が遅れて失敗しても、予約していた再送が送信待ちを送る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [null]);
    type(session, 'x');
    // 送信が失敗し、1 秒後の再送を予約する
    await vi.advanceTimersByTimeAsync(0);
    server.latency.set('updates', 3000);
    server.overrides.set('updates', [null]);
    session.leave();
    await vi.advanceTimersByTimeAsync(0);
    server.latency.delete('updates');
    // 入力も SSE の open も起こさずに待つ
    await vi.advanceTimersByTimeAsync(20_000);
    expect(server.body).toBe('hello\n\nx\n');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('応答を待つ間に世代が変わっても、新しい世代の入力はすぐ送る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.latency.set('updates', 3000);
    type(session, 'old');
    await vi.advanceTimersByTimeAsync(0);
    server.latency.delete('updates');
    server.externalUpdate('external\n');
    await vi.advanceTimersByTimeAsync(0);
    type(session, 'new');
    // 古い世代の応答（409）が届いた後は、入力しない
    await vi.advanceTimersByTimeAsync(10_000);
    expect(server.body).toBe('external\n\nnew\n');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('更新と flush が続けて失敗しても、更新の再送の予約は消えない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.latency.set('flush', 500);
    server.overrides.set('flush', [null]);
    type(session, 'first');
    // flush を送って応答を待つ間に入力し、その更新の送信も失敗させる
    await vi.advanceTimersByTimeAsync(2000);
    server.overrides.set('updates', [null]);
    type(session, 'second');
    await vi.advanceTimersByTimeAsync(0);
    // 更新の再送（1 秒後）より先に flush が失敗する。以後は入力も open も起こさない
    await vi.advanceTimersByTimeAsync(30_000);
    expect(server.body).toBe('hello\n\nfirst\n\nsecond\n');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('bfcache から戻ったら SSE を開き直し、送信待ちを送る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    // bfcache に入った間に、error を出さずに閉じられた
    server.sources[0]!.close();
    session.reconnect();
    expect(server.sources).toHaveLength(1);
    // 再送の予約（1 秒後）より先に、つなぎ直しの resync が送る
    await connectLast();
    expect(server.updates).toHaveLength(1);
  });

  it('keepalive は 64 KiB に収まる本文にだけ付ける', () => {
    expect(fitsKeepalive({ update: 'a'.repeat(1024) })).toBe(true);
    expect(fitsKeepalive({ update: 'a'.repeat(64 * 1024) })).toBe(false);
    // 文字数ではなく UTF-8 のバイト数で見る
    expect(fitsKeepalive({ markdown: 'あ'.repeat(30 * 1024) })).toBe(false);
    // 残りの枠を渡せば、それに収まるかを見る
    expect(fitsKeepalive({ update: 'a'.repeat(1024) }, 2000)).toBe(true);
    expect(fitsKeepalive({ update: 'a'.repeat(1024) }, 1000)).toBe(false);
  });

  it('reset を受けたら文書を捨てて作り直し、送信待ちも捨てる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const generation = session.snapshot.generation;
    server.overrides.set('updates', [null]);
    type(session, 'lost');
    await vi.advanceTimersByTimeAsync(0);
    server.externalUpdate('external\n');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.generation).toBe(generation + 1);
    expect(session.snapshot.reset).toBe(true);
    expect(paragraphText(session)).toBe('external\n');
    await vi.advanceTimersByTimeAsync(5000);
    expect(server.updates).toHaveLength(0);
    expect(server.body).toBe('external\n');
  });

  it('reset の後に届いた古い世代の更新は当てず、新しい世代の seq を取りこぼさない', async () => {
    const a = open().session;
    await a.start();
    await connectLast();
    const oldEpoch = server.epoch;
    server.externalUpdate('external\n');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.epoch).not.toBe(oldEpoch);

    const stale = new Y.Doc();
    const paragraph = new Y.XmlElement('paragraph');
    paragraph.insert(0, [new Y.XmlText('stale')]);
    stale.getXmlFragment('default').push([paragraph]);
    server.sources[0]!.emit('update', {
      epoch: oldEpoch,
      seq: 1,
      data: toBase64(Y.encodeStateAsUpdate(stale)),
    });
    await vi.advanceTimersByTimeAsync(0);

    const b = open({ id: 'user-b' }).session;
    await b.start();
    await connectLast();
    type(b, 'fresh');
    await vi.advanceTimersByTimeAsync(0);
    expect(paragraphText(a)).toContain('fresh');
    expect(paragraphText(a)).not.toContain('stale');
  });

  it('409 で行の版が自分より高ければ outdated にして送るのをやめる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.schema = SCHEMA_VERSION + 1;
    server.overrides.set('updates', [409]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('outdated');
    type(session, 'y');
    await vi.advanceTimersByTimeAsync(5000);
    expect(server.routes('updates')).toHaveLength(1);
  });

  it.each([
    [403, 'forbidden'],
    [404, 'gone'],
    [413, 'too-large'],
  ] as const)('開いた後の %i は %s にして送るのをやめる', async (status, expected) => {
    const { session } = open();
    await session.start();
    await connectLast();
    // 403 は /me が通った後に送り直しても 403 のとき
    server.overrides.set('updates', [status, status]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe(expected);
    expect(server.sources).toHaveLength(0);
    // もう送らないので「保存中…」を出さず、/signin への移動も止めない
    expect(session.snapshot.saveState).toBe('unsaved');
    expect(session.hasUnsaved()).toBe(true);
    expect(session.awaitingSave()).toBe(false);
  });

  describe('401（セッション切れ）', () => {
    const UNAUTHORIZED = { status: 401, message: 'unauthorized' };
    let assignSpy: ReturnType<typeof vi.spyOn>;
    let release: (() => void) | undefined;

    beforeEach(() => {
      sessionRestored();
      assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    });

    afterEach(() => {
      release?.();
      release = undefined;
      sessionRestored();
      assignSpy.mockRestore();
    });

    /** DocumentDetail と同じく、保存できる未保存がある間は /signin への移動を止める */
    function hold(session: CollabSession) {
      release = holdSessionRedirect(() => session.awaitingSave());
    }

    it.each(['updates', 'flush', 'get'] as const)(
      '%s の 401 は signed-out にして送信待ちを残し、次に通ったら送る',
      async (route) => {
        const { session } = open();
        hold(session);
        await session.start();
        await connectLast();
        server.overrides.set(route, [UNAUTHORIZED]);
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
        if (route === 'get') {
          // 更新は受理済みで、flush の前の状態の取り直し（SSE のつなぎ直し）が 401 になる
          server.sources[0]!.drop();
          server.sources[0]!.open();
          await vi.advanceTimersByTimeAsync(0);
        }

        expect(session.snapshot.status).toBe('signed-out');
        expect(session.snapshot.saveState).toBe('unsaved');
        expect(session.hasUnsaved()).toBe(true);
        expect(session.awaitingSave()).toBe(true);
        expect(server.sources).toHaveLength(1);
        expect(sessionExpired.value).toBe(true);
        expect(sessionRedirectOnHold.value).toBe(true);
        expect(server.body).not.toContain('x');

        // 別のタブでサインインし直した後の送り直しが通る
        await vi.advanceTimersByTimeAsync(10_000);
        expect(session.snapshot.status).toBe('synced');
        expect(session.snapshot.saveState).toBe('saved');
        expect(server.body).toContain('x');
        expect(sessionExpired.value).toBe(false);
        expect(sessionRedirectOnHold.value).toBe(false);
        await vi.advanceTimersByTimeAsync(10_000);
        expect(assignSpy).not.toHaveBeenCalled();
      },
    );

    // 別のタブでパスワードまで入れると、2FA のコードを入れるまで Cookie は半認証で、どの API も 403 を返す
    it.each(['updates', 'flush'] as const)(
      '2FA の途中の %s の 403（/me も 403）では止まらず、2FA が済んだら送る',
      async (route) => {
        const { session } = open();
        hold(session);
        await session.start();
        await connectLast();
        server.overrides.set(route, [UNAUTHORIZED, 403, 403]);
        server.overrides.set('me', [403, 403]);
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
        expect(session.snapshot.status).toBe('signed-out');

        await vi.advanceTimersByTimeAsync(3000);
        expect(session.snapshot.status).toBe('signed-out');
        expect(session.awaitingSave()).toBe(true);
        expect(sessionExpired.value).toBe(true);
        expect(server.body).not.toContain('x');

        await vi.advanceTimersByTimeAsync(30_000);
        expect(server.routes('me')).toHaveLength(2);
        expect(session.snapshot.status).toBe('synced');
        expect(session.snapshot.saveState).toBe('saved');
        expect(server.body).toContain('x');
        expect(sessionExpired.value).toBe(false);
        expect(assignSpy).not.toHaveBeenCalled();
      },
    );

    // 半認証の 403 を受けてから /me を引くまでの間に、別のタブで 2FA が済む
    it.each(['updates', 'flush', 'get'] as const)(
      '%s の 403 の後に /me が通ったら、すぐ送り直して、その応答で決める',
      async (route) => {
        const { session } = open();
        hold(session);
        await session.start();
        await connectLast();
        server.overrides.set(route, [403]);
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
        if (route === 'get') {
          server.sources[0]!.drop();
          server.sources[0]!.open();
          await vi.advanceTimersByTimeAsync(0);
        }
        expect(server.routes('me')).toHaveLength(1);
        expect(session.snapshot.status).toBe('synced');
        await vi.advanceTimersByTimeAsync(5000);
        expect(session.snapshot.status).toBe('synced');
        expect(session.snapshot.saveState).toBe('saved');
        expect(server.body).toContain('x');
      },
    );

    it.each(['updates', 'flush', 'get'] as const)(
      '%s の 403 の後の /me が応答しなくても、打ち切って送り直す',
      async (route) => {
        const { session } = open();
        hold(session);
        await session.start();
        await connectLast();
        server.overrides.set(route, [403]);
        server.hold('me');
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
        if (route === 'get') {
          server.sources[0]!.drop();
          server.sources[0]!.open();
          await vi.advanceTimersByTimeAsync(0);
        }
        expect(server.routes('me')).toHaveLength(1);
        expect(server.body).not.toContain('x');
        await vi.advanceTimersByTimeAsync(40_000);
        expect(session.snapshot.status).toBe('synced');
        expect(session.snapshot.saveState).toBe('saved');
        expect(server.body).toContain('x');
      },
    );

    it.each(['dispose', 'reset'] as const)(
      '更新の 403 の後の /me を待つ間に %s されたら、/me が通っても古い更新を送り直さない',
      async (change) => {
        const { session } = open();
        hold(session);
        await session.start();
        await connectLast();
        server.overrides.set('updates', [403]);
        const releaseMe = server.hold('me');
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(0);
        expect(server.routes('me')).toHaveLength(1);
        if (change === 'dispose') session.dispose();
        else server.externalUpdate('external\n');
        await vi.advanceTimersByTimeAsync(0);
        // dispose の離脱送信と、reset の後の取り直しでの送信は数えない（古い世代の送り直しだけを見る）
        const before = server.routes('updates').length;
        releaseMe();
        await vi.advanceTimersByTimeAsync(0);
        const resent = server
          .routes('updates')
          .slice(before)
          .filter((call) => (call.body as { epoch: string }).epoch === 'epoch-1');
        expect(resent).toHaveLength(0);
      },
    );

    it('401 が続く間は、間隔を空けて送り直し続け、/signin へ移動しない', async () => {
      const { session } = open();
      hold(session);
      await session.start();
      await connectLast();
      server.overrides.set('updates', [UNAUTHORIZED, UNAUTHORIZED, UNAUTHORIZED]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      expect(server.routes('updates')).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(1000);
      expect(server.routes('updates')).toHaveLength(2);
      expect(session.snapshot.status).toBe('signed-out');
      await vi.advanceTimersByTimeAsync(2000);
      expect(server.routes('updates')).toHaveLength(3);
      expect(session.snapshot.status).toBe('signed-out');
      expect(session.awaitingSave()).toBe(true);
      expect(assignSpy).not.toHaveBeenCalled();

      await vi.advanceTimersByTimeAsync(4000);
      expect(server.routes('updates')).toHaveLength(4);
      await vi.advanceTimersByTimeAsync(5000);
      expect(session.snapshot.status).toBe('synced');
      expect(server.body).toContain('x');
      expect(assignSpy).not.toHaveBeenCalled();
    });

    it('通信の失敗に替わったら offline に戻し、401 に戻れば signed-out にする', async () => {
      const { session } = open();
      hold(session);
      await session.start();
      await connectLast();
      server.overrides.set('updates', [UNAUTHORIZED, 503, UNAUTHORIZED]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('signed-out');
      // 5xx はセッションの有無を示さないので、表示は変えない
      await vi.advanceTimersByTimeAsync(1000);
      expect(session.snapshot.status).toBe('signed-out');
      await vi.advanceTimersByTimeAsync(2000);
      expect(session.snapshot.status).toBe('signed-out');
      await vi.advanceTimersByTimeAsync(10_000);
      expect(session.snapshot.status).toBe('synced');
    });

    // /me などの別の API が先に 401 を受け、共同編集の次の通信の前にサインインが済んだ場合
    it('共同編集が 401 を見ていなくても、通った応答で共通のセッション切れを戻す', async () => {
      const { session } = open();
      hold(session);
      await session.start();
      await connectLast();
      type(session, 'x');
      redirectToSignIn(() => '/signin', 2000);
      expect(sessionExpired.value).toBe(true);
      expect(sessionRedirectOnHold.value).toBe(true);

      await vi.advanceTimersByTimeAsync(0);
      expect(sessionExpired.value).toBe(false);
      // 未保存が無くなった後も、有効なセッションのまま /signin へ移らない
      await vi.advanceTimersByTimeAsync(10_000);
      expect(session.hasUnsaved()).toBe(false);
      expect(assignSpy).not.toHaveBeenCalled();
    });

    it('最初の取得の 401 は未保存が無いので、/signin への移動を止めない', async () => {
      server.overrides.set('get', [UNAUTHORIZED, UNAUTHORIZED, UNAUTHORIZED]);
      const { session } = open();
      hold(session);
      void session.start();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('connecting');
      expect(session.awaitingSave()).toBe(false);
      await vi.advanceTimersByTimeAsync(2000);
      expect(assignSpy).toHaveBeenCalledExactlyOnceWith('/signin');
    });
  });

  describe('別のアカウントでサインインし直した', () => {
    let assignSpy: ReturnType<typeof vi.spyOn>;

    beforeEach(() => {
      sessionRestored();
      assignSpy = vi.spyOn(window.location, 'assign').mockImplementation(() => {});
    });

    afterEach(() => {
      sessionRestored();
      assignSpy.mockRestore();
    });

    function expectWaiting(session: CollabSession) {
      expect(session.snapshot.status).toBe('other-account');
      expect(session.snapshot.saveState).toBe('unsaved');
      expect(session.hasUnsaved()).toBe(true);
      expect(session.awaitingSave()).toBe(true);
      expect(server.body).not.toContain('x');
    }

    it.each(['updates', 'flush', 'get'] as const)(
      '401 の後に別のアカウントになると、%s を送らず other-account で待ち、元のアカウントに戻ると送る',
      async (route) => {
        const { session } = open();
        const release = holdSessionRedirect(() => session.awaitingSave());
        await session.start();
        await connectLast();
        server.overrides.set(route, [{ status: 401, message: 'unauthorized' }]);
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
        if (route === 'get') {
          server.sources[0]!.drop();
          server.sources[0]!.open();
          await vi.advanceTimersByTimeAsync(0);
        }
        expect(session.snapshot.status).toBe('signed-out');
        expect(sessionExpired.value).toBe(true);
        const accepted = server.seq;

        // 別のタブで、別のアカウントでサインインした
        server.cookie = 'user-b';
        await vi.advanceTimersByTimeAsync(5000);
        expectWaiting(session);
        expect(server.seq).toBe(accepted);
        expect(server.flushedSeq).toBe(0);
        // 認証は通っているので、セッション切れの帯と /signin への移動の予約は取り消す
        expect(sessionExpired.value).toBe(false);
        expect(sessionRedirectOnHold.value).toBe(false);

        server.cookie = 'user-a';
        await vi.advanceTimersByTimeAsync(30_000);
        expect(session.snapshot.status).toBe('synced');
        expect(session.snapshot.saveState).toBe('saved');
        expect(server.body).toContain('x');
        expect(assignSpy).not.toHaveBeenCalled();
        release();
      },
    );

    // /me が古いまま開くと、最初の GET から断られる。知らせないと画面が /me を取り直せない
    it('最初の取得で断られても other-account にする', async () => {
      server.cookie = 'user-b';
      const { session } = open();
      void session.start();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('other-account');
      expect(session.hasUnsaved()).toBe(false);
    });

    // 別のタブでログアウトして別のアカウントでログインすると、このタブは 401 を 1 回も見ない
    it('401 を挟まずにアカウントが替わっても、送信待ちを送らない', async () => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.cookie = 'user-b';
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(5000);
      expectWaiting(session);
      expect(server.routes('updates').length).toBeGreaterThan(1);
      expect(server.updates).toHaveLength(0);

      server.cookie = 'user-a';
      await vi.advanceTimersByTimeAsync(30_000);
      expect(session.snapshot.status).toBe('synced');
      expect(server.body).toContain('x');
    });

    it('別のアカウントの間に離れても、送信待ちは受理されない', async () => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.cookie = 'user-b';
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      const sent = server.routes('updates').length;
      session.leave();
      await vi.advanceTimersByTimeAsync(0);
      // 離脱時の送信にも、セッションを作った利用者が付く
      expect(server.routes('updates')).toHaveLength(sent + 1);
      expect(server.routes('updates').at(-1)!.user).toBe('user-a');
      expect(server.updates).toHaveLength(0);
      expect(server.seq).toBe(0);
      expectWaiting(session);
    });

    it('替わった先のアカウントが文書を書けなくても、終わりの状態にならない', async () => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.cookie = 'user-b';
      server.forbidden.add('user-b');
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(5000);
      expectWaiting(session);

      server.cookie = 'user-a';
      await vi.advanceTimersByTimeAsync(30_000);
      expect(session.snapshot.status).toBe('synced');
      expect(server.body).toContain('x');
    });

    // 対照: 利用者が合っている 403 は、今までどおり権限の喪失
    it('同じアカウントが文書を書けなくなったら forbidden で止まる', async () => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.cookie = 'user-a';
      server.forbidden.add('user-a');
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('forbidden');
      expect(session.awaitingSave()).toBe(false);
    });
  });

  it('flush の 413 は保存容量の超過として出し、編集は続けられる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [413]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('quota');
    expect(session.snapshot.status).toBe('synced');
  });

  it('flush の 413 content-too-large は保存容量の超過として出す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'content-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('quota');
  });

  it('flush の 413 document-too-large は本文に保存できない大きさとして出し、編集は続けられる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('body-too-large');
    expect(session.snapshot.status).toBe('synced');

    // 入力しても表示は「保存中」に戻らず、更新は送る
    const sent = server.routes('updates').length;
    type(session, 'y');
    expect(session.snapshot.saveState).toBe('body-too-large');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('updates').length).toBeGreaterThan(sent);
    expect(session.snapshot.saveState).toBe('body-too-large');

    // 次の flush が通れば保存済みに戻る
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it.each([
    ['document-too-large', 'body-too-large'],
    ['content-too-large', 'quota'],
  ] as const)(
    'flush の 413 %s の後に外部の本文更新で作り直したら、保存済みに戻る',
    async (message, state) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set('flush', [{ status: 413, message }]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(2000);
      expect(session.snapshot.saveState).toBe(state);
      server.externalUpdate('short\n');
      await vi.advanceTimersByTimeAsync(0);
      expect(paragraphText(session)).toBe('short\n');
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  it('flush の 413 の後に他の人が本文を保存していたら、つなぎ直して保存済みに戻る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('body-too-large');
    server.flushedSeq = server.seq;
    session.reconnect();
    await connectLast();
    expect(session.snapshot.saveState).toBe('saved');
    expect(session.hasUnsaved()).toBe(false);
    expect(server.routes('flush')).toHaveLength(1);
  });

  it('flush の 413 の後に他の人の更新が届いたら、入力しなくても flush し直す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('body-too-large');
    typeAsOther('from B');
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.routes('flush')).toHaveLength(2);
    expect(server.body).toContain('from B');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it.each([
    ['document-too-large', 'body-too-large'],
    ['content-too-large', 'quota'],
  ] as const)(
    'flush の間に他の人の更新が届いたら、古い flush が通っても保存済みにせず、次の 413 %s を出す',
    async (message, state) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set('flush', [{ status: 413, message }]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(2000);
      expect(session.snapshot.saveState).toBe(state);

      server.latency.set('flush', 3000);
      typeAsOther('shrink');
      // 2 秒で flush が始まり、応答を待つ間に次の更新が届く。そのタイマーは応答より先に発火する
      await vi.advanceTimersByTimeAsync(2500);
      typeAsOther('grow');
      await vi.advanceTimersByTimeAsync(2600);
      expect(server.flushedSeq).toBe(2);
      expect(session.snapshot.saveState).toBe('saving');

      server.overrides.set('flush', [{ status: 413, message }]);
      await vi.advanceTimersByTimeAsync(7000);
      expect(server.routes('flush').at(-1)!.body).toMatchObject({ seq: 3 });
      expect(session.snapshot.saveState).toBe(state);
    },
  );

  it('flush の間に他の人が新しい本文を書いていたら、送った Markdown を書かれた本文として渡さない', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    server.latency.set('flush', 1000);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2500);
    typeAsOther('from B');
    server.flushedSeq = server.seq;
    await vi.advanceTimersByTimeAsync(10_000);
    expect(flushed).toEqual([null]);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush の 413 の後に処理済みの更新が遅れて届いても、同じ本文を送り直さない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    server.sources[0]!.emit('update', {
      epoch: server.epoch,
      seq: server.seq,
      data: toBase64(server.updates.at(-1)!),
    });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('body-too-large');
  });

  it.each(['document-too-large', 'content-too-large'])(
    'flush の 413 %s が遅れても、応答を待つ間に受理された入力を flush する',
    async (message) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.latency.set('flush', 5000);
      server.overrides.set('flush', [{ status: 413, message }]);
      type(session, 'first');
      await vi.advanceTimersByTimeAsync(2000);
      type(session, 'second');
      // 413 が届き（7 秒）、予約し直した flush が終わる（14 秒）まで、何も入力しない
      await vi.advanceTimersByTimeAsync(12_000);
      expect(server.routes('flush')).toHaveLength(2);
      expect(server.body).toContain('second');
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  it('更新を送れていない間に flush の 413 が届いても、未保存の表示を保つ', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.latency.set('flush', 500);
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'first');
    await vi.advanceTimersByTimeAsync(2000);
    server.overrides.set('updates', [null]);
    type(session, 'second');
    await vi.advanceTimersByTimeAsync(600);
    expect(session.snapshot.saveState).toBe('unsaved');
    await vi.advanceTimersByTimeAsync(5000);
    expect(server.body).toContain('second');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush の 413 の後に新しい更新が無ければ、同じ本文を送り直さない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [{ status: 413, message: 'document-too-large' }]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(60_000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('body-too-large');
  });

  it.each([
    ['document-too-large', 'body-too-large'],
    ['content-too-large', 'quota'],
  ] as const)(
    'flush が通った後に他の人の更新が届いたら、入力しなくても flush し、413 %s を出す',
    async (message, state) => {
      const { session } = open();
      await session.start();
      await connectLast();
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(2000);
      expect(session.snapshot.saveState).toBe('saved');
      server.overrides.set('flush', [{ status: 413, message }]);
      typeAsOther('grow');
      expect(session.snapshot.saveState).toBe('saving');
      await vi.advanceTimersByTimeAsync(3000);
      expect(server.routes('flush')).toHaveLength(2);
      expect(session.snapshot.saveState).toBe(state);
    },
  );

  it('何も入力していない人も、他の人の更新を受け取ったら flush して保存済みに戻る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    typeAsOther('from B');
    expect(session.snapshot.saveState).toBe('saving');
    // 自分の入力ではないので、離脱は確認しない
    expect(session.hasUnsaved()).toBe(false);
    await vi.advanceTimersByTimeAsync(3000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(server.body).toContain('from B');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('書いた人が先に flush し、受け取っただけの人は互いにずらして送る', async () => {
    const random = vi.spyOn(Math, 'random');
    const people = [];
    for (const value of [0.9, 0, 0.5]) {
      random.mockReturnValueOnce(value);
      const { session } = open({ id: `user-${value}`, followSpread: 3000 });
      await session.start();
      await connectLast();
      people.push(session);
    }
    random.mockRestore();
    type(people[0]!, 'x');
    const counts = [];
    // 書いた人は 2 秒後、ほかは 3 秒後と 4.5 秒後
    for (const wait of [2000, 900, 100, 1400, 100]) {
      await vi.advanceTimersByTimeAsync(wait);
      counts.push(server.routes('flush').length);
    }
    expect(counts).toEqual([1, 1, 2, 2, 3]);
    expect(people.map((session) => session.snapshot.saveState)).toEqual(Array(3).fill('saved'));
  });

  it('他の人の入力が続いても、間隔を空けて flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    for (let i = 0; i < 24; i += 1) {
      typeAsOther(`t${i}`);
      await vi.advanceTimersByTimeAsync(1000);
    }
    // 10 秒 + 1 秒ごと
    expect(server.routes('flush')).toHaveLength(2);
  });

  it('413 で断られた seq は、つなぎ直しても送り直さず、⌘S では送る', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const tooLarge = { status: 413, message: 'document-too-large' };
    server.overrides.set('flush', [tooLarge]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    session.reconnect();
    await connectLast();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('body-too-large');

    server.overrides.set('flush', [tooLarge]);
    session.flushNow();
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('flush')).toHaveLength(2);
    expect(session.snapshot.saveState).toBe('body-too-large');
  });

  it('flush の再送を待つ間に他の人の保存を知ったら、保存済みに戻して送り直さない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('unsaved');
    server.flushedSeq = server.seq;
    session.reconnect();
    await connectLast();
    expect(session.snapshot.saveState).toBe('saved');
    await vi.advanceTimersByTimeAsync(30_000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush の再送を待つ間に別の経路で保存済みになったら、次の更新は再送を待たずに flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', Array(1000).fill(null));
    type(session, 'x');
    // 6 回目の失敗（33 秒）の後、次の再送は 30 秒先
    await vi.advanceTimersByTimeAsync(34_000);
    server.overrides.delete('flush');
    server.flushedSeq = server.seq;
    session.reconnect();
    await connectLast();
    expect(session.snapshot.saveState).toBe('saved');
    const sent = server.routes('flush').length;
    typeAsOther('from B');
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(3000);
    expect(server.routes('flush')).toHaveLength(sent + 1);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('状態の取り直しが別の経路で済んだら、次の更新は再送を待たずに flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('get', Array(6).fill(null));
    server.sources[0]!.emit('reset');
    // 6 回目の失敗（31 秒）の後、次の再送は 30 秒先
    await vi.advanceTimersByTimeAsync(32_000);
    expect(session.snapshot.status).toBe('offline');
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    typeAsOther('from B');
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(3000);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush を予約した後に状態の取り直しが失敗したら、取り直せるまで flush しない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    typeAsOther('from B');
    server.overrides.set('get', [null, null]);
    server.sources[0]!.emit('reset');
    // 取り直しの再送は 1 秒後（失敗）と 3 秒後
    await vi.advanceTimersByTimeAsync(2900);
    server.latency.set('get', 1000);
    await vi.advanceTimersByTimeAsync(200);
    expect(server.routes('flush')).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('flush')).toHaveLength(1);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it.each([
    ['document-too-large', 'body-too-large'],
    ['content-too-large', 'quota'],
  ] as const)(
    'flush の一時障害の後に 413 %s が返ったら、編集を再開し、次の入力を保存できる',
    async (message, state) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set('flush', [503, { status: 413, message }]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(2000);
      expect(session.snapshot.status).toBe('offline');
      await vi.advanceTimersByTimeAsync(1100);
      expect(session.snapshot.saveState).toBe(state);
      expect(session.snapshot.status).toBe('synced');
      type(session, 'y');
      await vi.advanceTimersByTimeAsync(2000);
      expect(server.body).toContain('y');
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  it.each([200, 413])(
    '更新の再送か SSE の再接続を待つ間に flush の %i が届いても、編集を再開しない',
    async (status) => {
      for (const cause of ['updates', 'sse']) {
        server = new FakeServer();
        vi.stubGlobal('fetch', server.fetch);
        const { session } = open();
        await session.start();
        await connectLast();
        type(session, 'x');
        await vi.advanceTimersByTimeAsync(0);
        const release = server.hold('flush');
        server.overrides.set('flush', [status]);
        await vi.advanceTimersByTimeAsync(2000);
        if (cause === 'updates') {
          server.overrides.set('updates', [null]);
          type(session, 'y');
        } else {
          server.sources[0]!.readyState = 0;
          server.sources[0]!.emit('error');
        }
        await vi.advanceTimersByTimeAsync(0);
        release();
        await vi.advanceTimersByTimeAsync(0);
        expect(session.snapshot.status, cause).toBe('offline');
        // 原因が解消したら再開する
        if (cause === 'sse') server.sources[0]!.open();
        await vi.advanceTimersByTimeAsync(1000);
        expect(session.snapshot.status, cause).toBe('synced');
      }
    },
  );

  it.each([
    ['updates', 200],
    ['flush', 200],
    ['flush', 413],
  ] as const)(
    'SSE を開き直した後の取り直しが済む前に %s の %i が届いても、編集を再開しない',
    async (route, status) => {
      const { session } = open();
      await session.start();
      await connectLast();
      const release = server.hold(route);
      server.overrides.set(route, [status]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
      const get = server.hold('get');
      server.sources[0]!.readyState = 0;
      server.sources[0]!.emit('error');
      server.sources[0]!.open();
      await vi.advanceTimersByTimeAsync(0);
      release();
      await vi.advanceTimersByTimeAsync(0);
      // SSE はつながっているので、切れているとは出さない
      expect(session.snapshot.status).toBe('connecting');
      get();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
    },
  );

  it('取り直しを待つ間に SSE が切れたら、つなぎ直すまで編集を再開しない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const get = server.hold('get');
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    server.sources[0]!.readyState = 0;
    server.sources[0]!.emit('error');
    get();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
  });

  it('取り直しが済んでも、未送信の更新が受理されるまで編集を再開しない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    const updates = server.hold('updates');
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    updates();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
  });

  it.each([false, true])(
    '取り直しの再送の応答が遅い間は flush しない（flush の再送も待っている: %s）',
    async (both) => {
      const { session } = open();
      await session.start();
      await connectLast();
      if (both) server.overrides.set('flush', [null]);
      typeAsOther('from B');
      await vi.advanceTimersByTimeAsync(both ? 3000 : 0);
      const sent = server.routes('flush').length;
      server.overrides.set('get', [null]);
      server.sources[0]!.emit('reset');
      await vi.advanceTimersByTimeAsync(0);
      const get = server.hold('get');
      await vi.advanceTimersByTimeAsync(20_000);
      expect(server.routes('flush')).toHaveLength(sent);
      get();
      await vi.advanceTimersByTimeAsync(0);
      expect(server.routes('flush')).toHaveLength(sent + 1);
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  it('flush の応答を待つ間に保存済みと分かったら、その flush が失敗しても編集を続けられる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    type(session, 'x');
    const flush = server.hold('flush');
    server.overrides.set('flush', [null]);
    await vi.advanceTimersByTimeAsync(2000);
    server.flushedSeq = server.seq;
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it.each([
    ['flush', 503],
    ['flush', 403],
    ['get', 503],
    ['get', 200],
  ] as const)(
    '更新の 413 で止まった後に %s の %i が届いても、止まったまま',
    async (route, late) => {
      const { session } = open();
      await session.start();
      await connectLast();
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(0);
      const release = server.hold(route);
      server.overrides.set(route, [late]);
      if (route === 'get') server.sources[0]!.emit('reset');
      await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
      server.overrides.set('updates', [413]);
      type(session, 'big');
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('too-large');
      release();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(session.snapshot.status).toBe('too-large');
    },
  );

  it('flush で止まった後に更新の一時障害が届いても、止まったまま', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    const flush = server.hold('flush');
    server.overrides.set('flush', [403, 403]);
    await vi.advanceTimersByTimeAsync(2000);
    const updates = server.hold('updates');
    server.overrides.set('updates', [503]);
    type(session, 'y');
    await vi.advanceTimersByTimeAsync(0);
    flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('forbidden');
    const sent = server.routes('updates').length;
    updates();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(session.snapshot.status).toBe('forbidden');
    expect(server.routes('updates')).toHaveLength(sent);
  });

  it('413 の表示中に間が空いた後の更新も、待ちの時間を置いて flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [413]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(60_000);
    typeAsOther('from B');
    await vi.advanceTimersByTimeAsync(1900);
    expect(server.routes('flush')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1100);
    expect(server.routes('flush')).toHaveLength(2);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush の失敗が続く間は、再送の間隔を空ける', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', Array(1000).fill(null));
    type(session, 'x');
    // 2 秒で 1 回目、その後は 1・2・4・8・16・30 秒の間隔で送り直す
    await vi.advanceTimersByTimeAsync(64_000);
    expect(server.routes('flush')).toHaveLength(7);
    expect(session.snapshot.saveState).toBe('unsaved');
    server.overrides.delete('flush');
    await vi.advanceTimersByTimeAsync(30_000);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('flush の応答を待つ間に更新が届き続けても、次の flush まで間隔を空ける', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.latency.set('flush', 1500);
    for (let i = 0; i < 60; i += 1) {
      type(session, `t${i}`);
      await vi.advanceTimersByTimeAsync(1000);
    }
    // 10 秒の間隔と 1.5 秒の応答待ちなので、60 秒で 5 回
    expect(server.routes('flush')).toHaveLength(5);
  });

  /** 3 つの出来事の届く順序を全部並べる */
  const ORDERS = [
    ['flush', 'other', 'own'],
    ['flush', 'own', 'other'],
    ['other', 'flush', 'own'],
    ['other', 'own', 'flush'],
    ['own', 'flush', 'other'],
    ['own', 'other', 'flush'],
  ] as const;
  it.each(
    ORDERS.flatMap((order) =>
      ([200, 413] as const).flatMap((first) =>
        ([200, 413] as const).flatMap((last) =>
          // 続けて届く場合と、間の flush が終わってから届く場合
          [0, 3000].map((gap) => ({ name: order.join(' → '), order, first, last, gap })),
        ),
      ),
    ),
  )(
    '$name の順に $gap ms おきに届いても（flush は $first、以後は $last）、表示は最後の結果に落ち着く',
    async ({ order, first, last, gap }) => {
      const { session } = open();
      await session.start();
      await connectLast();
      type(session, 'first');
      await vi.advanceTimersByTimeAsync(0);
      const flush = server.hold('flush');
      await vi.advanceTimersByTimeAsync(2000);
      expect(server.routes('flush')).toHaveLength(1);
      const own = server.hold('updates');
      type(session, 'second');
      await vi.advanceTimersByTimeAsync(0);

      const tooLarge = { status: 413, message: 'document-too-large' };
      server.overrides.set('flush', [
        first === 413 ? tooLarge : 200,
        ...(last === 413 ? Array(20).fill(tooLarge) : []),
      ]);
      const events = { flush, own, other: () => typeAsOther('from B') };
      for (const event of order) {
        events[event]();
        await vi.advanceTimersByTimeAsync(gap);
      }
      await vi.advanceTimersByTimeAsync(30_000);
      expect(server.seq).toBe(3);
      expect(server.routes('flush').at(-1)!.body).toMatchObject({ seq: 3 });
      expect(server.flushedSeq === server.seq).toBe(last === 200);
      expect(session.snapshot.saveState).toBe(last === 200 ? 'saved' : 'body-too-large');
    },
  );

  it('取り直しを待つ間につなぎ直し、その前に本文が復元されていたら、取り直してから編集を再開する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const reply = server.holdReply('get');
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    const gets = server.routes('get').length;
    server.sources[0]!.drop();
    server.externalUpdate('restored\n', false);
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    const next = server.hold('get');
    reply();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('get')).toHaveLength(gets + 1);
    expect(session.snapshot.status).toBe('connecting');
    next();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    expect(paragraphText(session)).toBe('restored\n');
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.body).toBe('restored\n\nx\n');
  });

  it.each(['reset', 'update'] as const)(
    '取り直しを待つ間に本文の復元を %s で知ったら、もう 1 回取り直す',
    async (notice) => {
      const { session } = open();
      await session.start();
      await connectLast();
      const reply = server.holdReply('get');
      server.sources[0]!.emit('reset');
      await vi.advanceTimersByTimeAsync(0);
      const gets = server.routes('get').length;
      server.externalUpdate('restored\n', false);
      server.sources[0]!.emit(notice, { epoch: server.epoch, seq: 1, data: '' });
      reply();
      await vi.advanceTimersByTimeAsync(0);
      expect(server.routes('get')).toHaveLength(gets + 1);
      expect(session.snapshot.status).toBe('synced');
      expect(paragraphText(session)).toBe('restored\n');
    },
  );

  it.each(['タブの再表示', 'bfcache'] as const)(
    '%s で SSE を開き直したら、つながった後の取り直しが済むまで編集を再開しない',
    async (entry) => {
      const visibility = new FakeVisibility();
      const { session } = open({ visibility });
      await session.start();
      await connectLast();
      if (entry === 'bfcache') {
        server.externalUpdate('restored\n', false);
        session.reconnect();
      } else {
        visibility.set('hidden');
        await vi.advanceTimersByTimeAsync(60_000);
        server.externalUpdate('restored\n', false);
        visibility.set('visible');
      }
      expect(session.snapshot.status).toBe('connecting');
      const get = server.hold('get');
      await connectLast();
      expect(session.snapshot.status).toBe('connecting');
      get();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
      expect(paragraphText(session)).toBe('restored\n');
    },
  );

  it('取り直しを待つ間につなぎ直したら、切れている間の他の人の更新も入ってから flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    type(session, 'mine');
    await vi.advanceTimersByTimeAsync(0);
    const reply = server.holdReply('get');
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    server.sources[0]!.drop();
    typeAsOther('from B', false);
    server.sources[0]!.open();
    const next = server.hold('get');
    reply();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(server.routes('flush')).toHaveLength(0);
    next();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    expect(paragraphText(session)).toContain('from B');
    expect(server.body).toContain('from B');
  });

  it.each(['reset', 'updates', 'flush'] as const)(
    '%s で手元が古いと分かったら、取り直すまで編集を止める',
    async (cause) => {
      const { session } = open();
      await session.start();
      await connectLast();
      const get = server.hold('get');
      if (cause === 'reset') {
        server.sources[0]!.emit('reset');
      } else {
        server.overrides.set(cause, [409]);
        type(session, 'x');
      }
      await vi.advanceTimersByTimeAsync(cause === 'flush' ? 2000 : 0);
      expect(session.snapshot.status).toBe('connecting');
      get();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
    },
  );

  it('更新と flush の 200 で状態が変わらなければ、onChange を呼ばない', async () => {
    const onChange = vi.fn();
    const { session } = open({ onChange });
    await session.start();
    await connectLast();
    await vi.advanceTimersByTimeAsync(1000);
    type(session, 'x');
    onChange.mockClear();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.updates).toHaveLength(1);
    expect(onChange).not.toHaveBeenCalled();

    const flush = server.hold('flush');
    await vi.advanceTimersByTimeAsync(2000);
    // flush の後に受理された更新があるので、flush の 200 の後も保存中のまま
    type(session, 'y');
    await vi.advanceTimersByTimeAsync(0);
    onChange.mockClear();
    flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.flushedSeq).toBe(1);
    expect(session.snapshot.saveState).toBe('saving');
    expect(onChange).not.toHaveBeenCalled();
  });

  /** 復元の後に reset が流れ、切断の後につながる、という決まりの中で、届く順序を全部並べる */
  type Step = 'reply' | 'drop' | 'open' | 'restore' | 'reset';
  const permute = (steps: Step[]): Step[][] =>
    steps.length === 0
      ? [[]]
      : steps.flatMap((step) =>
          permute(steps.filter((other) => other !== step)).map((rest) => [step, ...rest]),
        );
  const RESYNC_ORDERS = permute(['reply', 'drop', 'open', 'restore', 'reset']).filter(
    (order) =>
      order.indexOf('drop') < order.indexOf('open') &&
      order.indexOf('restore') < order.indexOf('reset'),
  );
  it.each(RESYNC_ORDERS.map((order) => ({ name: order.join(' → '), order })))(
    '取り直しの最中に $name の順に届いても、サーバーの文書に追い付いて編集を再開する',
    async ({ order }) => {
      const { session } = open();
      await session.start();
      await connectLast();
      const source = server.sources[0]!;
      const reply = server.holdReply('get');
      source.emit('reset');
      await vi.advanceTimersByTimeAsync(0);
      const steps: Record<Step, () => void> = {
        reply,
        drop: () => source.drop(),
        open: () => source.open(),
        restore: () => server.externalUpdate('restored\n', false),
        // 切れている間の reset は届かない
        reset: () => {
          if (source.readyState === 1) source.emit('reset');
        },
      };
      for (const step of order) {
        steps[step]();
        await vi.advanceTimersByTimeAsync(0);
      }
      await vi.advanceTimersByTimeAsync(30_000);
      expect(session.snapshot.status).toBe('synced');
      expect(paragraphText(session)).toBe('restored\n');
    },
  );

  it.each(['get', 'content', 'init'] as const)(
    '取り直しの %s の応答が来なければ、30 秒で失敗として送り直し、遅れて来た応答は捨てる',
    async (route) => {
      const { session } = open();
      await session.start();
      await connectLast();
      const reply = server.holdReply(route);
      if (route === 'get') {
        server.sources[0]!.emit('reset');
        await vi.advanceTimersByTimeAsync(0);
        server.externalUpdate('restored\n', false);
      } else {
        server.externalUpdate('restored\n');
      }
      await vi.advanceTimersByTimeAsync(29_900);
      expect(session.snapshot.status).toBe('connecting');
      await vi.advanceTimersByTimeAsync(100);
      expect(session.snapshot.status).toBe('offline');
      await vi.advanceTimersByTimeAsync(1000);
      expect(session.snapshot.status).toBe('synced');
      expect(paragraphText(session)).toBe('restored\n');
      const { generation } = session.snapshot;
      reply();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
      expect(session.snapshot.generation).toBe(generation);
      expect(paragraphText(session)).toBe('restored\n');
    },
  );

  it('flush の応答が来なければ、30 秒で失敗として送り直す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    server.hold('flush');
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('flush')).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(29_900);
    expect(session.snapshot.status).toBe('offline');
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(100);
    expect(session.snapshot.saveState).toBe('unsaved');
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.routes('flush')).toHaveLength(3);
    expect(session.snapshot.status).toBe('synced');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('更新の応答が来なければ、30 秒で失敗として送り直す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.hold('updates');
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(29_900);
    expect(session.snapshot.status).toBe('synced');
    expect(session.snapshot.saveState).toBe('saving');
    await vi.advanceTimersByTimeAsync(100);
    expect(session.snapshot.status).toBe('offline');
    expect(session.snapshot.saveState).toBe('unsaved');
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('updates')).toHaveLength(2);
    expect(server.updates).toHaveLength(1);
    expect(session.snapshot.status).toBe('synced');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('403 の後のすぐの送り直しの応答が時間切れになっても、同じ要求 ID のまま送り直し、seq は 1 つだけ', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('updates', [403]);
    const releaseMe = server.hold('me');
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('me')).toHaveLength(1);

    // /me が通ってすぐの送り直しは、サーバーが受理する（seq を 1 つ振る）が、応答だけが届かない
    const releaseReply = server.holdReply('updates');
    releaseMe();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('updates')).toHaveLength(2);
    expect(server.updates).toHaveLength(1);
    expect(server.requests.size).toBe(1);

    // 30 秒で打ち切って、同じ要求 ID のまま遅れて送り直す
    await vi.advanceTimersByTimeAsync(31_000);
    const sent = server
      .routes('updates')
      .map((call) => call.body as { update: string; request_id: string; client_id: string });
    expect(sent).toHaveLength(3);
    expect(sent[1]).toEqual(sent[0]);
    expect(sent[2]).toEqual(sent[0]);
    expect(server.updates).toHaveLength(1);
    expect(server.requests.size).toBe(1);
    expect(session.snapshot.status).toBe('synced');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('saved');
    expect(server.body).toContain('x');
    releaseReply();
  });

  it('受理済みの更新の再送は、状態の上限に近くても 413 にならない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.holdReply('updates');
    type(session, 'x'.repeat(200));
    await vi.advanceTimersByTimeAsync(0);
    expect(server.updates).toHaveLength(1);
    // もう一度預かれば上限を超える
    server.maxStateBytes = server.bytes() + 10;
    await vi.advanceTimersByTimeAsync(31_000);
    const sent = server.routes('updates').map((call) => call.body);
    expect(sent).toHaveLength(2);
    expect(sent[1]).toEqual(sent[0]);
    expect(session.snapshot.status).toBe('synced');
    expect(server.updates).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('応答待ちの間に溜まった更新は、送信中の更新と結合しない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.holdReply('updates');
    type(session, 'a'.repeat(200));
    await vi.advanceTimersByTimeAsync(0);
    type(session, 'b'.repeat(200));
    // それぞれは通り、結合すると超える
    server.maxUpdateBytes = 350;
    await vi.advanceTimersByTimeAsync(31_000);
    const sent = server
      .routes('updates')
      .map((call) => call.body as { update: string; request_id: string });
    expect(sent).toHaveLength(3);
    expect(sent[1]).toEqual(sent[0]);
    expect(sent[2]!.request_id).not.toBe(sent[0]!.request_id);
    expect(session.snapshot.status).toBe('synced');
    expect(server.updates).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.body).toBe(`hello\n\n${'a'.repeat(200)}\n\n${'b'.repeat(200)}\n`);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('切断中の flush の再送の応答が来なくても、つないだ後に保存済みと分かれば編集を再開する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    server.sources[0]!.drop();
    server.hold('flush');
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('flush')).toHaveLength(2);
    // 他の人が同じ seq を flush し、その後の更新はまだ書かれていない
    server.flushedSeq = server.seq;
    typeAsOther('from B', false);
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    type(session, 'y');
    // 応答の無い flush が時間切れになっても編集は止まらず、残りが書かれる
    await vi.advanceTimersByTimeAsync(29_000);
    expect(server.routes('flush')).toHaveLength(2);
    for (let i = 0; i < 40; i += 1) {
      await vi.advanceTimersByTimeAsync(100);
      expect(session.snapshot.status).toBe('synced');
    }
    expect(server.body).toContain('from B');
    expect(server.body).toContain('y');
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('切断中の flush の再送の応答を待つ間に同じ seq が書かれたら、つないだ後に保存済みで編集できる', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    server.sources[0]!.drop();
    server.hold('flush');
    await vi.advanceTimersByTimeAsync(1000);
    server.flushedSeq = server.seq;
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.saveState).toBe('saved');
    expect(session.snapshot.status).toBe('synced');
  });

  it('flush が書かれて応答だけ来なければ、取り直しで分かった時点で本文と版の取り直しを 1 回知らせる', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    type(session, 'x');
    server.holdReply('flush');
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.body).toContain('x');
    expect(flushed).toEqual([]);
    server.sources[0]!.drop();
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    expect(flushed).toEqual([null]);
    // 時間切れになっても、もう一度は知らせず、送り直さない
    await vi.advanceTimersByTimeAsync(35_000);
    expect(flushed).toEqual([null]);
    expect(server.routes('flush')).toHaveLength(1);
  });

  it('flush の失敗の後、送り直す前に取り直しで保存済みと分かったときも知らせる', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', [null]);
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(2000);
    // サーバーは書いていて、応答だけが届かなかった
    server.flushedSeq = server.seq;
    server.sources[0]!.drop();
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(5000);
    expect(flushed).toEqual([null]);
    expect(server.routes('flush')).toHaveLength(1);
  });

  it('取り直しで保存済みと知らせた後に flush の応答が遅れて来ても、もう一度は知らせない', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    type(session, 'x');
    const reply = server.holdReply('flush');
    await vi.advanceTimersByTimeAsync(2000);
    server.sources[0]!.drop();
    typeAsOther('from B', false);
    server.flushedSeq = server.seq;
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([null]);
    reply();
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([null]);
    expect(session.snapshot.saveState).toBe('saved');
  });

  it('切れている間に他の人が本文を書いていたら、待っている flush が無くても 1 回知らせる', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    server.sources[0]!.drop();
    typeAsOther('from B', false);
    server.flushedSeq = server.seq;
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.saveState).toBe('saved');
    expect(flushed).toEqual([null]);
    // 保存済みの番号が変わらない取り直しでは知らせない
    server.sources[0]!.drop();
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([null]);
  });

  it('取り直しで実行中の flush より前の保存だけが分かったときも知らせる', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    typeAsOther('from B');
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    const release = server.hold('flush');
    await vi.advanceTimersByTimeAsync(3000);
    expect(server.routes('flush')).toHaveLength(1);
    server.flushedSeq = server.seq - 1;
    server.sources[0]!.drop();
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([null]);
    release();
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([null, expect.stringContaining('x')]);
  });

  it('外部の更新で本文が替わったら知らせる。開いたときは知らせない', async () => {
    const { session, flushed } = open();
    await session.start();
    await connectLast();
    expect(flushed).toEqual([]);
    // 作り直しの途中で失敗しても、済んだときに知らせる
    server.overrides.set('init', [null]);
    server.externalUpdate('external\n');
    await vi.advanceTimersByTimeAsync(0);
    expect(flushed).toEqual([]);
    await vi.advanceTimersByTimeAsync(1000);
    expect(paragraphText(session)).toBe('external\n');
    expect(flushed).toEqual([null]);
  });

  it('欠番の取り直しを待つ間は、編集を止めない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    typeAsOther('missed', false);
    typeAsOther('from B');
    const get = server.hold('get');
    await vi.advanceTimersByTimeAsync(5000);
    expect(session.snapshot.status).toBe('synced');
    expect(server.routes('flush')).toHaveLength(0);
    get();
    await vi.advanceTimersByTimeAsync(0);
    expect(paragraphText(session)).toContain('missed');
  });

  it.each(['updates', 'flush'] as const)(
    '%s の再送の応答を待つ間は、編集を再開しない',
    async (route) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set(route, [null]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(route === 'flush' ? 2000 : 0);
      expect(session.snapshot.status).toBe('offline');
      const retry = server.hold(route);
      await vi.advanceTimersByTimeAsync(1000);
      expect(server.routes(route)).toHaveLength(2);
      expect(session.snapshot.status).toBe('offline');
      retry();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
    },
  );

  it.each(['error', 'bfcache'] as const)(
    'SSE がつながる前（%s）に古い取り直しの応答が届いたら、手元の分を flush し、つないだ後に残りを書く',
    async (cause) => {
      const { session } = open();
      await session.start();
      await connectLast();
      type(session, 'mine');
      await vi.advanceTimersByTimeAsync(0);
      const reply = server.holdReply('get');
      server.sources[0]!.emit('reset');
      await vi.advanceTimersByTimeAsync(0);
      if (cause === 'error') server.sources[0]!.drop();
      else session.reconnect();
      typeAsOther('from B', false);
      reply();
      await vi.advanceTimersByTimeAsync(0);
      expect(server.body).toContain('mine');
      expect(server.flushedSeq).toBe(1);
      expect(session.snapshot.status).not.toBe('synced');
      await connectLast();
      expect(server.routes('flush')).toHaveLength(2);
      expect(server.body).toContain('from B');
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  // 書かないと本文の ETag が変わらず、古い本文に基づく外部の PUT が If-Match を通って入力を消す
  it('SSE だけが切れている間も、受理済みの入力を flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    type(session, 'mine');
    await vi.advanceTimersByTimeAsync(0);
    server.sources[0]!.drop();
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.body).toContain('mine');
    expect(session.snapshot.status).toBe('offline');
  });

  it('隠れたタブの SSE を閉じる直前に受け取った他の人の更新も flush する', async () => {
    const visibility = new FakeVisibility();
    const { session } = open({ visibility });
    await session.start();
    await connectLast();
    visibility.set('hidden');
    await vi.advanceTimersByTimeAsync(59_000);
    typeAsOther('from B');
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.sources).toHaveLength(0);
    expect(server.routes('flush')).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(2000);
    expect(server.body).toContain('from B');
  });

  it.each(['get', 'init'] as const)(
    '最初の %s の応答を待つ間に届いた他の人の更新も、文書に入る',
    async (route) => {
      if (route === 'get') server.state = toInitialState('hello\n');
      const { session } = open();
      await session.start();
      const reply = server.holdReply(route);
      await connectLast();
      typeAsOther('from B');
      reply();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
      expect(paragraphText(session)).toContain('from B');
    },
  );

  it.each(['欠番', '送信待ち', '取り直し待ち'] as const)(
    'flush の再送の時刻に%sで送れなくても、保存できるまで編集を再開しない',
    async (cause) => {
      const { session } = open();
      await session.start();
      await connectLast();
      server.overrides.set('flush', [null]);
      type(session, 'x');
      await vi.advanceTimersByTimeAsync(2900);
      expect(session.snapshot.status).toBe('offline');
      const release = server.hold(cause === '送信待ち' ? 'updates' : 'get');
      if (cause === '欠番') {
        typeAsOther('missed', false);
        typeAsOther('from B');
      } else if (cause === '送信待ち') {
        type(session, 'y');
      } else {
        server.sources[0]!.drop();
        server.sources[0]!.open();
      }
      await vi.advanceTimersByTimeAsync(1500);
      expect(server.routes('flush')).toHaveLength(1);
      expect(session.snapshot.status).toBe('offline');
      const flush = server.hold('flush');
      release();
      await vi.advanceTimersByTimeAsync(0);
      expect(server.routes('flush')).toHaveLength(2);
      expect(session.snapshot.status).toBe('offline');
      flush();
      await vi.advanceTimersByTimeAsync(0);
      expect(session.snapshot.status).toBe('synced');
      expect(session.snapshot.saveState).toBe('saved');
    },
  );

  it('切れている間に取り直しが失敗しても、つながった後の取り直しを待つ間は切れていると出さない', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const first = server.hold('get');
    server.overrides.set('get', [null, null]);
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    server.sources[0]!.drop();
    first();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    const second = server.hold('get');
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('connecting');
    // つながった後の取り直しも失敗したら、切れていると出して送り直す
    second();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('offline');
    await vi.advanceTimersByTimeAsync(2000);
    expect(session.snapshot.status).toBe('synced');
  });

  it('編集を止めた取り直しが済めば、欠番の取り直しが続いていても編集を再開する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const reply = server.holdReply('get');
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    typeAsOther('missed', false);
    typeAsOther('from B');
    await vi.advanceTimersByTimeAsync(1000);
    const next = server.hold('get');
    reply();
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.status).toBe('synced');
    expect(paragraphText(session)).not.toContain('missed');
    next();
    await vi.advanceTimersByTimeAsync(0);
    expect(paragraphText(session)).toContain('missed');
  });

  it('flush の再送を待つ間に状態を取り直したら、再送を待たずに flush する', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    server.overrides.set('flush', Array(6).fill(null));
    type(session, 'x');
    // 6 回目の失敗（33 秒）の後、次の再送は 30 秒先
    await vi.advanceTimersByTimeAsync(34_000);
    expect(session.snapshot.status).toBe('offline');
    server.sources[0]!.emit('reset');
    await vi.advanceTimersByTimeAsync(0);
    expect(session.snapshot.saveState).toBe('saved');
    expect(session.snapshot.status).toBe('synced');
  });

  it('seq の欠番が埋まらなければ状態を取り直す', async () => {
    const { session } = open();
    await session.start();
    await connectLast();
    const gets = server.routes('get').length;
    server.sources[0]!.emit('update', {
      epoch: server.epoch,
      seq: 3,
      data: toBase64(new Uint8Array([0, 0])),
    });
    await vi.advanceTimersByTimeAsync(1000);
    expect(server.routes('get').length).toBe(gets + 1);
  });

  it('タブが隠れて 60 秒で SSE を閉じ、見えたらつなぎ直す（送信待ちがある間は閉じない）', async () => {
    const visibility = new FakeVisibility();
    const { session } = open({ visibility });
    await session.start();
    await connectLast();
    server.overrides.set('updates', Array(20).fill(null));
    type(session, 'x');
    await vi.advanceTimersByTimeAsync(0);
    visibility.set('hidden');
    await vi.advanceTimersByTimeAsync(60_000);
    // 送れていない間は閉じない
    expect(server.sources).toHaveLength(1);
    server.overrides.delete('updates');
    await vi.advanceTimersByTimeAsync(90_000);
    expect(server.sources).toHaveLength(0);
    visibility.set('visible');
    expect(server.sources).toHaveLength(1);
    const gets = server.routes('get').length;
    server.sources[0]!.open();
    await vi.advanceTimersByTimeAsync(0);
    expect(server.routes('get').length).toBe(gets + 1);
  });

  it('2 つのセッションの同時の入力が同じ文書に収束し、カーソルの相手が見える', async () => {
    const a = open({ id: 'user-a' }).session;
    await a.start();
    await connectLast();
    const b = open({ id: 'user-b' }).session;
    await b.start();
    await connectLast();
    type(a, 'from A');
    type(b, 'from B');
    await vi.advanceTimersByTimeAsync(3000);
    expect(paragraphText(a)).toBe(paragraphText(b));
    expect(paragraphText(a)).toContain('from A');
    expect(paragraphText(a)).toContain('from B');
    await vi.advanceTimersByTimeAsync(200);
    expect(a.snapshot.participants.map((p) => p.name).sort()).toEqual(['user-a', 'user-b']);
  });
});

describe('useDocumentCollab', () => {
  async function mountCollab() {
    vi.stubGlobal(
      'EventSource',
      class extends FakeEventSource {
        constructor(url: string) {
          super(url, server);
        }
      },
    );
    const user = ref({ id: 'user-a', name: 'A' });
    let collab!: ReturnType<typeof useDocumentCollab>;
    const wrapper = mount(
      defineComponent({
        setup() {
          collab = useDocumentCollab({
            tenantId: 'tenant-1',
            fileId: 'file-1',
            enabled: true,
            user,
            schemaVersion: SCHEMA_VERSION,
            loadCodec: async () => codec,
          });
          return () => null;
        },
      }),
    );
    await vi.advanceTimersByTimeAsync(0);
    await connectLast();
    expect(collab.state.value!.status).toBe('synced');
    return { user, collab, wrapper };
  }

  it('利用者が替わったとき、未保存が無ければ新しい利用者で開き直す', async () => {
    const { user, collab, wrapper } = await mountCollab();
    const before = collab.state.value!.doc;
    const generation = collab.state.value!.generation;
    server.cookie = 'user-b';
    user.value = { id: 'user-b', name: 'B' };
    await vi.advanceTimersByTimeAsync(0);
    await connectLast();
    expect(collab.state.value!.doc).not.toBe(before);
    // エディタは generation を key に作り直す。同じ値だと破棄済みの文書を掴んだまま残る
    expect(collab.state.value!.generation).not.toBe(generation);
    expect(collab.state.value!.status).toBe('synced');
    expect(server.routes('get').at(-1)!.user).toBe('user-b');
    wrapper.unmount();
  });

  it('利用者が替わったとき、未保存があれば元の利用者のまま待つ', async () => {
    const { user, collab, wrapper } = await mountCollab();
    const doc = collab.state.value!.doc;
    server.cookie = 'user-b';
    const paragraph = new Y.XmlElement('paragraph');
    paragraph.insert(0, [new Y.XmlText('x')]);
    doc.getXmlFragment('default').push([paragraph]);
    await vi.advanceTimersByTimeAsync(0);
    expect(collab.state.value!.status).toBe('other-account');

    user.value = { id: 'user-b', name: 'B' };
    await vi.advanceTimersByTimeAsync(5000);
    expect(collab.state.value!.doc).toBe(doc);
    expect(collab.state.value!.status).toBe('other-account');
    expect(collab.hasUnsaved()).toBe(true);
    expect(server.calls.every((call) => call.user !== 'user-b')).toBe(true);
    expect(server.updates).toHaveLength(0);

    // 元の利用者に戻れば送り切る
    server.cookie = 'user-a';
    user.value = { id: 'user-a', name: 'A' };
    await vi.advanceTimersByTimeAsync(30_000);
    expect(collab.state.value!.doc).toBe(doc);
    expect(collab.state.value!.status).toBe('synced');
    expect(server.body).toContain('x');
    wrapper.unmount();
  });

  // レイアウトは computed で hold を見て、メール未確認の案内への差し替えを止める
  it('別のアカウントを待つ間に送り直せない状態に入ったら、awaitingSave を読む computed が偽に替わる', async () => {
    const { collab, wrapper } = await mountCollab();
    const awaiting = computed(() => collab.awaitingSave());
    server.cookie = 'user-b';
    const paragraph = new Y.XmlElement('paragraph');
    paragraph.insert(0, [new Y.XmlText('x')]);
    collab.state.value!.doc.getXmlFragment('default').push([paragraph]);
    await vi.advanceTimersByTimeAsync(0);
    expect(collab.state.value!.status).toBe('other-account');
    expect(awaiting.value).toBe(true);

    server.overrides.set('updates', [404]);
    await vi.advanceTimersByTimeAsync(5000);
    expect(collab.state.value!.status).toBe('gone');
    expect(awaiting.value).toBe(false);
    wrapper.unmount();
  });
});
